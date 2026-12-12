package org.thematrix.app

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest

private val matrixColors = darkColorScheme(
    primary = Color(0xFF65EAC3), onPrimary = Color(0xFF003829),
    secondary = Color(0xFFB2C7FF), background = Color(0xFF091312),
    surface = Color(0xFF101E1D), surfaceVariant = Color(0xFF1B302E),
    onSurface = Color(0xFFEAF6F2), onSurfaceVariant = Color(0xFFB7CAC5)
)

class MainActivity : ComponentActivity() {
    private val session get() = (application as MatrixApplication).session

    override fun onStop() {
        session.stop()
        super.onStop()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent {
            MaterialTheme(colorScheme = matrixColors) {
                Surface(Modifier.fillMaxSize(), color = matrixColors.background) {
                    Dashboard(session)
                }
            }
        }
    }
}

@Composable
private fun Dashboard(session: Session) {
    val status by session.status.collectAsState()
    val inventory by session.inventory.collectAsState()
    var relayOnly by rememberSaveable { mutableStateOf(false) }
    val running = status is Status.Running
    val context = LocalContext.current
    var link by remember { mutableStateOf<Link?>(null) }
    LaunchedEffect(running) {
        link = null
        if (running) {
            var seen = 0L
            context.defaultLinks().collectLatest { next ->
                link = next
                if (seen != 0L && next.generation != seen && !next.metered) {
                    delay(2000)
                    val page = session.inventory.value as? Inventory.Page
                    if (page != null) session.inspect(Inspection.Page(page.offset, refresh = true))
                }
                seen = next.generation
            }
        }
    }
    val scroll = rememberScrollState()
    LaunchedEffect(inventory is Inventory.Detail, (inventory as? Inventory.Page)?.offset, (inventory as? Inventory.Local)?.page) {
        scroll.scrollTo(0)
    }
    Column(
        Modifier.safeDrawingPadding().verticalScroll(scroll).padding(20.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp)
    ) {
        Text("TheMatrix", Modifier.semantics { heading() }, style = MaterialTheme.typography.headlineLarge)
        Text("OFFLINE P2P", color = matrixColors.primary, fontFamily = FontFamily.Monospace)
        Card(colors = CardDefaults.cardColors(containerColor = matrixColors.surfaceVariant)) {
            Column(Modifier.fillMaxWidth().padding(18.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                val label = when (val state = status) {
                    Status.Idle -> "Stopped"
                    Status.Starting -> "Starting…"
                    is Status.Running -> "Peer · ${state.peerSuffix}"
                    Status.Stopping -> "Stopping…"
                    Status.Failed -> "Could not start. Check device unlock, storage and SDK installation. Keep app data for recovery."
                    Status.ShutdownFailed -> "Shutdown unconfirmed. Restart the app process."
                }
                Text(label, Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                    style = MaterialTheme.typography.titleLarge)
                if (status == Status.Idle || status == Status.Failed) {
                    Text("Connect with trusted peers already on this device. Leaving the app stops networking.")
                    Text("Starting protects this device’s peer keys with Android Keystore. Older builds cannot open the upgraded profile.")
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text("Relay only", Modifier.weight(1f))
                        Switch(relayOnly, { relayOnly = it }, Modifier.semantics { contentDescription = "Relay only" })
                    }
                    Text(if (relayOnly) "Room peers require a relay route. Relay servers still connect directly."
                        else "Try direct routes first, then available relays.")
                    Button({ session.start(relayOnly) }, Modifier.fillMaxWidth()) { Text("Start offline P2P") }
                }
                (status as? Status.Running)?.let { state ->
                    Text(if (relayOnly) "Relay only" else "Direct first")
                    Text(if (state.servingRelay) "Relay server enabled" else "Relay server disabled")
                    link?.let {
                        Text(if (it.metered && it.label != "Offline") "${it.label} · Metered" else it.label)
                    }
                }
                if (running || status == Status.Starting) {
                    OutlinedButton(session::stop, Modifier.fillMaxWidth()) { Text("Stop networking") }
                }
            }
        }
        if (running) InventoryPanel(session, inventory, link?.metered != false)
    }
}

@Composable
private fun InventoryPanel(session: Session, state: Inventory, metered: Boolean) {
    Text("Swarm and transfers", Modifier.semantics { heading() }, style = MaterialTheme.typography.titleLarge)
    when (state) {
        Inventory.Loading -> LinearProgressIndicator(Modifier.fillMaxWidth())
        Inventory.Unavailable, is Inventory.Changed -> {
            Text((state as? Inventory.Changed)?.notice ?: "Selection or network unavailable. Check status before retrying.")
            Button(onClick = { session.inspect(Inspection.Page()) }) { Text("Reload inventory") }
        }
        is Inventory.Local -> LocalTransfers(state, session)
        is Inventory.Blocks -> {
            val back = { session.inspect(Inspection.Page()) }
            BackHandler(onBack = back)
            TextButton(onClick = back) { Text("Back to inventory") }
            Text("Blocked peers", style = MaterialTheme.typography.titleMedium)
            if (state.peers.isEmpty()) Text("No blocked peers on this page.")
            if (state.offset > 0u) {
                TextButton({ session.inspect(Inspection.Blocks(state.offset - 64u)) }) { Text("Previous page") }
            }
            state.peers.forEach { peer -> BlockControl(session, peer, false) }
            if (state.peers.size == 64 && state.offset <= UInt.MAX_VALUE - 64u) {
                TextButton({ session.inspect(Inspection.Blocks(state.offset + 64u)) }) { Text("Next page") }
            }
        }
        is Inventory.Page -> {
            Button({ session.inspect(Inspection.Local()) }, Modifier.fillMaxWidth()) { Text("Local transfers") }
            TextButton({ session.inspect(Inspection.Blocks()) }) { Text("Blocked peers") }
            Text("Connections: ${state.connections} · Inventory entries: ${state.entries}", color = matrixColors.secondary)
            if (state.requestedRefresh) Text("Refresh requested. Reload to see later replies.")
            OutlinedButton(onClick = { session.inspect(Inspection.Page(refresh = true)) }) {
                Text("Request peer refresh")
            }
            Button(onClick = { session.inspect(Inspection.Page(state.offset)) }) { Text("Reload inventory") }
            if (state.offset > 0u) {
                TextButton(onClick = { session.inspect(Inspection.Page(state.previous)) }) { Text("Previous page") }
            }
            if (state.ids.isEmpty()) Text("No transfers on this page. A fresh profile has no trusted rooms.")
            state.ids.forEachIndexed { index, id ->
                OutlinedCard(onClick = { session.inspect(Inspection.Detail(id, state.offset)) }) {
                    Text("Transfer ${state.offset.toULong() + index.toULong() + 1uL} · ${suffix(id)}",
                        Modifier.fillMaxWidth().padding(16.dp), fontFamily = FontFamily.Monospace)
                }
            }
            state.next?.let { offset ->
                TextButton(onClick = { session.inspect(Inspection.Page(offset)) }) { Text("Next page") }
            }
        }
        is Inventory.Detail -> TransferPanel(state, session, metered)
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun LocalTransfers(state: Inventory.Local, session: Session) {
    val back = { session.inspect(Inspection.Page()) }
    BackHandler(onBack = back)
    var pending by remember(state) { mutableStateOf<Inspection.Control?>(null) }
    TextButton(onClick = back) { Text("Back to inventory") }
    Text("Local transfers", Modifier.semantics { heading() }, style = MaterialTheme.typography.titleLarge)
    Text("Recent download updates and files shared from this device. Retry from a current peer offer.")
    state.notice?.let { Text(it, Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
    Button({ session.inspect(state.page) }) { Text("Refresh transfers") }
    if (state.page.after.isNotEmpty()) {
        TextButton({ session.inspect(state.page.copy(after = "")) }) { Text("First page") }
    }
    Text("Filter this page", Modifier.semantics { heading() })
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        TransferFilter.entries.forEach { filter ->
            val count = state.items.count(filter::matches)
            FilterChip(
                selected = filter == state.page.filter,
                onClick = { session.filterTransfers(filter) },
                label = { Text("${filter.title} ($count)") }
            )
        }
    }
    val visible = state.visible
    if (state.items.isEmpty()) Text("No local transfers on this page.")
    else if (visible.isEmpty()) Text("No matches on this page. Change the filter or page.")
    visible.forEachIndexed { index, item ->
        Card(colors = CardDefaults.cardColors(containerColor = matrixColors.surfaceVariant)) {
            Column(Modifier.fillMaxWidth().padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Transfer ${index + 1} · ${suffix(item.id)}", fontFamily = FontFamily.Monospace)
                Text(item.label())
                item.fraction?.let { value ->
                    LinearProgressIndicator(progress = { value }, modifier = Modifier.fillMaxWidth())
                }
                if (item.canDownload) {
                    OutlinedButton({
                        session.inspect(Inspection.Detail(item.id, 0u, state.page))
                    }) { Text(if (item.failed) "Check retry options" else "View current offer") }
                }
                if (item.active) {
                    OutlinedButton({ pending = Inspection.Control(state.page, item, LocalOperation.CANCEL) }) {
                        Text("Cancel download")
                    }
                }
                if (item.seeding) {
                    Text("Seeding locally", color = matrixColors.primary)
                    OutlinedButton({ pending = Inspection.Control(state.page, item, LocalOperation.STOP_SEEDING) }) {
                        Text("Stop seeding")
                    }
                }
            }
        }
    }
    state.next?.let { next ->
        TextButton({ session.inspect(next) }) { Text("Next page") }
    }
    pending?.let { request ->
        val cancel = request.operation == LocalOperation.CANCEL
        AlertDialog(
            onDismissRequest = { pending = null },
            title = { Text(if (cancel) "Cancel download?" else "Stop seeding?") },
            text = {
                Text("Transfer · ${suffix(request.item.id)}. " +
                    if (cancel) "Verified progress may be reused on retry." else "The local copy will remain.")
            },
            confirmButton = { Button({ pending = null; session.inspect(request) }) { Text("Confirm") } },
            dismissButton = { TextButton({ pending = null }) { Text("Go back") } }
        )
    }
}

@Composable
private fun TransferPanel(state: Inventory.Detail, session: Session, metered: Boolean) {
    val back = { session.inspect(state.selection.back()) }
    BackHandler(onBack = back)
    var pending by remember(state) { mutableStateOf<Inspection.Action?>(null) }
    fun action(operation: Operation, provider: String? = null) =
        Inspection.Action(state.selection, state.digest, operation, provider)

    TextButton(onClick = back) {
        Text(if (state.selection.localPage == null) "Back to inventory" else "Back to local transfers")
    }
    Text("Transfer · ${suffix(state.selection.id)}", style = MaterialTheme.typography.titleLarge)
    Text("${state.size} bytes · SHA-256 ${state.digest.take(12)}…", fontFamily = FontFamily.Monospace)
    state.local.fraction?.let { value ->
        LinearProgressIndicator(progress = { value }, modifier = Modifier.fillMaxWidth())
    }
    Text(state.local.label(), color = matrixColors.primary)
    state.notice?.let { Text(it, Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
    Button({ session.inspect(state.selection) }) { Text("Update status") }
    if (state.local.active) {
        OutlinedButton({ pending = action(Operation.CANCEL) }) { Text("Cancel download") }
    }
    if (state.local.seeding) {
        OutlinedButton({ pending = action(Operation.STOP_SEEDING) }) { Text("Stop seeding") }
    } else Text("Not seeding locally")
    HorizontalDivider()
    Text("Providers", Modifier.semantics { heading() }, style = MaterialTheme.typography.titleMedium)
    Text("${state.providerCount} advertised · ${state.discovered} discovered")
    if (state.local.canDownload) {
        OutlinedButton({ session.inspect(action(Operation.DISCOVER)) }) { Text("Find providers") }
    }
    if (state.providerCount == 0) Text("No advertised providers. Refresh the inventory before retrying.")
    if (state.providerCount > state.providers.size) {
        val start = state.selection.providerOffset
        Text("Providers ${start + 1}–${start + state.providers.size} of ${state.providerCount}")
    }
    state.previousProviders?.let { previous ->
        TextButton({ session.inspect(previous) }) { Text("Previous providers") }
    }
    state.providers.forEach { peer ->
        Card(colors = CardDefaults.cardColors(containerColor = matrixColors.surfaceVariant)) {
            Column(Modifier.fillMaxWidth().padding(16.dp)) {
                Text("Peer · ${suffix(peer.id)} · ${peer.route}")
                if (peer.discovered) Text("Found by provider discovery", color = matrixColors.secondary)
                if (!peer.blocked) BlockControl(session, peer.id, true)
                if (state.local.canDownload && !peer.blocked) {
                    Button({ pending = action(Operation.DOWNLOAD, peer.id) }) {
                        Text(if (state.local.failed) "Retry download" else "Download")
                    }
                }
            }
        }
    }
    state.nextProviders?.let { next ->
        TextButton({ session.inspect(next) }) { Text("More providers") }
    }
    pending?.let { request ->
        val prompt = when (request.operation) {
            Operation.DOWNLOAD -> "Download ${state.size} bytes from peer ${suffix(checkNotNull(request.provider))}? " +
                (if (metered) "Data charges may apply. " else "") + "Completed files may be seeded to authorized peers."
            Operation.CANCEL -> "Cancel this download? Verified progress may be reused on retry."
            Operation.STOP_SEEDING -> "Stop sharing this file? The local copy will remain."
            Operation.DISCOVER -> return@let
        }
        AlertDialog(onDismissRequest = { pending = null }, title = { Text("Confirm transfer") },
            text = { Text(prompt) },
            confirmButton = { Button({ pending = null; session.inspect(request) }) { Text("Confirm") } },
            dismissButton = { TextButton({ pending = null }) { Text("Go back") } })
    }
}

@Composable
private fun BlockControl(session: Session, peer: String, block: Boolean) {
    var confirm by remember(peer) { mutableStateOf(false) }
    val verb = if (block) "Block" else "Unblock"
    TextButton({ confirm = true }) { Text("$verb peer · ${suffix(peer)}") }
    if (confirm) {
        AlertDialog(onDismissRequest = { confirm = false },
            title = { Text("$verb this peer?") },
            text = { Text(if (block) "Disconnect peer ${suffix(peer)} and prevent reconnection on this device."
                else "Allow peer ${suffix(peer)} to reconnect if room policy permits.") },
            confirmButton = {
                Button({ confirm = false; session.inspect(Inspection.SetBlocked(peer, block)) }) { Text(verb) }
            },
            dismissButton = { TextButton({ confirm = false }) { Text("Go back") } })
    }
}

private fun suffix(id: String) = id.takeLast(8).filter { it.isLetterOrDigit() }.ifEmpty { "unknown" }
