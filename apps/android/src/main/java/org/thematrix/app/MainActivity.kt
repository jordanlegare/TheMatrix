package org.thematrix.app

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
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
                    }
                }
            }
        }
    }
}
