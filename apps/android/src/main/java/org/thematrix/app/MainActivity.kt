package org.thematrix.app

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.*
import androidx.compose.ui.unit.dp

class MainActivity : ComponentActivity() {
    private val session get() = (application as MatrixApplication).session

    override fun onStop() {
        session.stop()
        super.onStop()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent {
            val status by session.status.collectAsState()
            MaterialTheme {
                Surface(Modifier.fillMaxSize()) {
                    Column(
                        Modifier.safeDrawingPadding().verticalScroll(rememberScrollState()).padding(24.dp),
                        verticalArrangement = Arrangement.spacedBy(16.dp)
                    ) {
                        Text("TheMatrix", Modifier.semantics { heading() }, style = MaterialTheme.typography.headlineLarge)
                        Text("Offline P2P", style = MaterialTheme.typography.titleLarge)
                        Text("Start networking with cached peers without signing in to Matrix. Leaving this screen stops the worker.")
                        val label = when (val state = status) {
                            Status.Idle -> "Stopped"
                            Status.Starting -> "Starting…"
                            is Status.Running -> "Worker running · Peer ending in ${state.peerSuffix}"
                            Status.Stopping -> "Stopping…"
                            Status.Failed -> "Could not start. Check local storage and the engine installation."
                            Status.ShutdownFailed -> "Shutdown unconfirmed. Restart the app process before retrying."
                        }
                        Text(label, Modifier.semantics { liveRegion = LiveRegionMode.Polite })
                        (status as? Status.Running)?.let {
                            Text(if (it.servingRelay) "Relay server enabled" else "Relay server disabled")
                            Text("Worker status does not confirm network reachability.")
                        }
                        when (status) {
                            Status.Idle, Status.Failed -> Button(onClick = session::start) { Text("Start offline P2P") }
                            Status.Starting, is Status.Running -> Button(onClick = session::stop) { Text("Stop networking") }
                            else -> Unit
                        }
                        if (status is Status.Running) InventoryPanel(session)
                    }
                }
            }
        }
    }
}

@Composable
private fun InventoryPanel(session: Session) {
    val inventory by session.inventory.collectAsState()
    Text("Swarm and transfers", Modifier.semantics { heading() }, style = MaterialTheme.typography.titleLarge)
    when (val state = inventory) {
        Inventory.Loading -> Text("Reading network state…")
        Inventory.Unavailable -> {
            Text("Inventory unavailable or selection changed.")
            Button(onClick = { session.inspect(Inspection.Page()) }) { Text("Reload inventory") }
        }
        is Inventory.Page -> {
            Text("Connections: ${state.connections} · Inventory entries: ${state.entries}")
            if (state.requestedRefresh) Text("Refresh requested. Reload to see later replies.")
            OutlinedButton(onClick = { session.inspect(Inspection.Page(refresh = true)) }) {
                Text("Request peer refresh")
            }
            Button(onClick = { session.inspect(Inspection.Page(state.offset)) }) { Text("Reload inventory") }
            if (state.offset > 0u) {
                TextButton(onClick = { session.inspect(Inspection.Page(state.previous)) }) { Text("Previous page") }
            }
            if (state.ids.isEmpty()) Text("No transfers on this page.")
            state.ids.forEachIndexed { index, id ->
                TextButton(onClick = { session.inspect(Inspection.Detail(id, state.offset)) }) {
                    Text("Transfer ${state.offset.toULong() + index.toULong() + 1uL} · ${suffix(id)}")
                }
            }
            state.next?.let { offset ->
                TextButton(onClick = { session.inspect(Inspection.Page(offset)) }) { Text("Next page") }
            }
        }
        is Inventory.Detail -> {
            Text("Transfer · ${suffix(state.selection.id)}")
            Text("Size: ${state.size} bytes · Advertised providers: ${state.providerCount}")
            Text(if (state.seeding) "Seeding locally" else "Not seeding locally")
            Text(state.progress)
            Button(onClick = { session.inspect(state.selection) }) { Text("Update status") }
            TextButton(onClick = { session.inspect(Inspection.Page(state.selection.offset)) }) {
                Text("Back to inventory")
            }
        }
    }
}

private fun suffix(id: String) = id.takeLast(8).filter { it.isLetterOrDigit() }.ifEmpty { "unknown" }
