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
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import org.thematrix.engine.MatrixAction
import org.thematrix.engine.MatrixView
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
        session.background()
        super.onStop()
    }

    override fun onResume() {
        super.onResume()
        session.finishPicker()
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
    val matrix by session.matrixView.collectAsState()
    val matrixBusy by session.matrixBusy.collectAsState()
    val matrixError by session.matrixError.collectAsState()
    val offlineNotice by session.offlineNotice.collectAsState()
    var confirmOffline by remember { mutableStateOf(false) }
    var roomTab by remember { mutableStateOf("Chat") }
    LaunchedEffect(matrix?.roomId) { roomTab = "Chat" }
    // Keep the endpoint and username across a failed startup. The password
    // remains confined to the login form and is cleared when submitted.
    val serverField = rememberSaveable { mutableStateOf("https://matrix.org") }
    val usernameField = remember { mutableStateOf("") }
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
    LaunchedEffect(status) {
        if (status == Status.Failed || status == Status.RoomPicker) scroll.scrollTo(0)
    }
    LaunchedEffect(inventory is Inventory.Detail, (inventory as? Inventory.Page)?.offset, (inventory as? Inventory.Local)?.page) {
        scroll.scrollTo(0)
    }
    Column(
        Modifier.safeDrawingPadding().imePadding().verticalScroll(scroll).padding(20.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp)
    ) {
        Text("TheMatrix", Modifier.semantics { heading() }, style = MaterialTheme.typography.headlineLarge)
        Text(if (running && matrix?.roomId != null) "MATRIX · E2EE ROOM" else if (matrix != null) "MATRIX · CONNECTED" else if (running) "OFFLINE P2P" else "MATRIX / P2P",
            color = matrixColors.primary, fontFamily = FontFamily.Monospace)
        Card(colors = CardDefaults.cardColors(containerColor = matrixColors.surfaceVariant)) {
            Column(Modifier.fillMaxWidth().padding(18.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                val label = when (val state = status) {
                    Status.Idle -> "Stopped"
                    Status.Starting -> "Connecting or starting…"
                    Status.RoomPicker -> "Matrix connected"
                    is Status.Running -> "Peer · ${state.peerSuffix}"
                    Status.Stopping -> "Stopping…"
                    Status.Failed -> "Connection stopped"
                    Status.ShutdownFailed -> "Shutdown unconfirmed. Restart the app process."
                }
                Text(label, Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                    style = MaterialTheme.typography.titleLarge)
                if (status == Status.Failed) {
                    Text(matrixError ?: "The network worker stopped. Check connectivity and retry.",
                        color = MaterialTheme.colorScheme.error,
                        modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
                }
                if (status == Status.Idle || status == Status.Failed) {
                    Text("Sign in to your Matrix homeserver, then create or join an encrypted room. Offline P2P is optional for previously trusted peers.")
                    Text("Starting protects this device’s peer keys with Android Keystore. Older builds cannot open the upgraded profile.")
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text("Relay only", Modifier.weight(1f))
                        Switch(relayOnly, { relayOnly = it }, Modifier.semantics { contentDescription = "Relay only" })
                    }
                    Text(if (relayOnly) "Room peers require a relay route. Relay servers still connect directly."
                        else "Try direct routes first, then available relays.")
                    MatrixLogin(session, relayOnly, serverField, usernameField)
                    HorizontalDivider()
                    Text("Cached room only; no Matrix synchronization or new membership authorization.")
                    OutlinedButton({ session.start(relayOnly) }, Modifier.fillMaxWidth()) { Text("Start offline P2P") }
                }
                (status as? Status.Running)?.let { state ->
                    Text(if (relayOnly) "Relay only" else "Direct first")
                    Text(if (state.servingRelay) "Relay server enabled" else "Relay server disabled")
                    link?.let {
                        Text(if (it.metered && it.label != "Offline") "${it.label} · Metered" else it.label)
                    }
                }
                if (status != Status.Failed) matrixError?.let { Text(it, color = MaterialTheme.colorScheme.error,
                    modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
                if (running || status == Status.Starting || status == Status.RoomPicker) {
                    OutlinedButton(session::stop, Modifier.fillMaxWidth()) {
                        Text(if (matrix != null) "Disconnect (keep room membership)" else "Stop networking")
                    }
                }
            }
        }
        val online = matrix
        if (status == Status.RoomPicker && online != null) {
            MatrixRoomPicker(session, online, matrixBusy)
        }
        if (running && online != null) {
            Text("Room · ${online.roomId.orEmpty()}", fontFamily = FontFamily.Monospace)
            Text("Signed in as ${online.userId}")
            TextButton({ confirmOffline = true }, enabled = !matrixBusy) { Text("Keep P2P and disconnect Matrix") }
            if (confirmOffline) AlertDialog(
                onDismissRequest = { confirmOffline = false },
                title = { Text("Switch to cached room access?") },
                text = { Text("Transfers and seeds stay active. Membership changes and new messages will not sync until you reconnect.") },
                confirmButton = { Button({
                    confirmOffline = false
                    session.matrixCommand(MatrixAction.GoOffline)
                }, enabled = !matrixBusy) { Text("Keep P2P") } },
                dismissButton = { TextButton({ confirmOffline = false }) { Text("Cancel") } }
            )
            if (online.notice.isNotEmpty()) Text(online.notice, Modifier.semantics { liveRegion = LiveRegionMode.Polite })
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                listOf("Chat", "Members", "Swarm").forEach { tab ->
                    FilterChip(selected = roomTab == tab, onClick = { roomTab = tab }, label = { Text(tab) })
                }
            }
            when (roomTab) {
                "Chat" -> MatrixChat(session, online, matrixBusy)
                "Members" -> MatrixMembers(session, online, matrixBusy)
                "Swarm" -> {
                    RoutingPanel(session, matrixBusy, relayOnly) { relayOnly = it }
                    InventoryPanel(session, inventory, link?.metered != false)
                }
            }
        } else if (running) {
            if (offlineNotice.isNotEmpty()) Text(offlineNotice)
            RoutingPanel(session, matrixBusy, relayOnly) { relayOnly = it }
            InventoryPanel(session, inventory, link?.metered != false)
        }
    }
}

@Composable
private fun MatrixLogin(
    session: Session, relayOnly: Boolean,
    serverField: MutableState<String>, usernameField: MutableState<String>
) {
    var homeserver by serverField
    var username by usernameField
    // Never save the password in Bundle, preferences, or diagnostics.
    var password by remember { mutableStateOf("") }
    val usernameFocus = remember { FocusRequester() }
    val passwordFocus = remember { FocusRequester() }
    val canConnect = homeserver.trim().startsWith("https://") && username.isNotBlank() && password.isNotEmpty()
    val context = LocalContext.current
    val consent = remember(context) {
        context.getSharedPreferences("matrix-onboarding", android.content.Context.MODE_PRIVATE)
    }
    // Only the requested operation is held while the user reviews consent.
    // Never put credentials or a pending login request in saved state.
    var pendingRestore by remember { mutableStateOf<Boolean?>(null) }
    fun begin(restore: Boolean) {
        if (!homeserver.trim().startsWith("https://") || (!restore && !canConnect)) return
        val login = if (restore) MatrixAction.Connect(homeserver.trim(), "", "", true)
            else MatrixAction.Connect(homeserver.trim(), username.trim(), password, false)
        password = ""
        session.startOnline(relayOnly, login)
    }
    fun requestAccess(restore: Boolean) {
        if (pendingRestore != null) return
        if (consent.getBoolean("keystore-consent-v1", false)) begin(restore)
        else pendingRestore = restore
    }
    fun connect() {
        if (canConnect) requestAccess(false)
    }
    pendingRestore?.let { restore ->
        AlertDialog(
            onDismissRequest = { pendingRestore = null },
            title = { Text("Use Android Keystore?") },
            text = { Text("Allow TheMatrix to use this device’s Keystore to protect your peer identity and saved Matrix session. Your Matrix password is not saved. You can cancel before connecting.") },
            confirmButton = {
                Button({
                    if (pendingRestore != null) {
                        pendingRestore = null
                        consent.edit().putBoolean("keystore-consent-v1", true).apply()
                        begin(restore)
                    }
                }) { Text(if (restore) "Allow and restore" else "Allow and connect") }
            },
            dismissButton = { TextButton({ pendingRestore = null }) { Text("Cancel") } }
        )
    }
    MatrixInput("Homeserver HTTPS URL", homeserver, { homeserver = it },
        type = KeyboardType.Uri, action = ImeAction.Next, next = usernameFocus)
    MatrixInput("Matrix username", username, { username = it },
        type = KeyboardType.Email, action = ImeAction.Next, requester = usernameFocus, next = passwordFocus)
    MatrixInput("Password", password, { password = it },
        type = KeyboardType.Password, action = ImeAction.Go, requester = passwordFocus, submit = ::connect)
    Button(onClick = ::connect, enabled = canConnect, modifier = Modifier.fillMaxWidth()) {
        Text("Connect to Matrix")
    }
    OutlinedButton(onClick = { requestAccess(true) },
        enabled = homeserver.trim().startsWith("https://"), modifier = Modifier.fillMaxWidth()) {
        Text("Restore saved Matrix session")
    }
    Text("Use an existing Matrix account. A saved session is bound to its homeserver and protected profile.")
}

@Composable
private fun MatrixRoomPicker(session: Session, view: MatrixView, busy: Boolean) {
    var roomId by remember { mutableStateOf("") }
    Text("Signed in as ${view.userId}", style = MaterialTheme.typography.titleMedium)
    Text("Create or join an end-to-end encrypted room before starting peer discovery.")
    Button({ session.selectRoom(MatrixAction.CreateRoom) }, Modifier.fillMaxWidth(), enabled = !busy) {
        Text("Create private encrypted room")
    }
    val canJoin = !busy && (roomId.trim().startsWith("!") || roomId.trim().startsWith("#"))
    fun join() {
        if (canJoin) session.selectRoom(MatrixAction.JoinRoom(roomId.trim()))
    }
    MatrixInput("Matrix room ID or alias (!room:server / #name:server)", roomId, { roomId = it },
        action = ImeAction.Go, submit = ::join)
    Button(::join, enabled = canJoin) { Text("Join encrypted room") }
    OutlinedButton({ session.matrixCommand(MatrixAction.Snapshot) }, enabled = !busy) { Text("Refresh rooms and invitations") }
    if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
    if (view.rooms.isEmpty()) Text("No known rooms yet. Refresh after Matrix synchronization.")
    var page by remember(view.rooms) { mutableIntStateOf(0) }
    PageNavigation(page, view.rooms.size) { page = it }
    view.rooms.drop(page * 40).take(40).forEach { room ->
        OutlinedButton({ session.selectRoom(MatrixAction.JoinRoom(room.roomId)) },
            enabled = !busy, modifier = Modifier.fillMaxWidth()) {
            Text("${if (room.invited) "Accept invitation" else "Open room"} · ${room.roomId}")
        }
    }
    if (view.roomsTotal > view.rooms.size.toULong()) Text("Showing first ${view.rooms.size} of ${view.roomsTotal} rooms. Enter a room ID to open another.")
}

@Composable
private fun MatrixChat(session: Session, view: MatrixView, busy: Boolean) {
    var draft by remember(view.roomId) { mutableStateOf("") }
    ShareDocument(session, view, busy)
    Text("Encrypted conversation", style = MaterialTheme.typography.titleLarge)
    OutlinedButton({ session.matrixCommand(MatrixAction.Snapshot) }, enabled = !busy) { Text("Refresh messages") }
    if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
    if (!view.snapshotAvailable) Text("Current history not confirmed. Refresh before retrying.")
    if (view.timeline.isEmpty() && view.snapshotAvailable) Text("No recent decrypted messages.")
    view.timeline.forEach { entry ->
        Card(colors = CardDefaults.cardColors(containerColor = matrixColors.surfaceVariant)) {
            Column(Modifier.fillMaxWidth().padding(12.dp)) {
                Text(entry.sender, color = matrixColors.secondary, style = MaterialTheme.typography.labelMedium)
                Text(if (entry.file) "File shared: ${entry.body}" else entry.body)
            }
        }
    }
    val canSend = !busy && draft.isNotBlank() && draft.toByteArray(Charsets.UTF_8).size <= 16 * 1024
    fun send() {
        if (!canSend) return
        val submitted = draft
        session.matrixCommand(MatrixAction.Send(submitted)) { if (draft == submitted) draft = "" }
    }
    MatrixInput("Encrypted message", draft, { draft = it },
        action = ImeAction.Send, lines = 5, submit = ::send)
    Button(onClick = ::send, enabled = canSend) {
        Text("Send encrypted message")
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun MatrixMembers(session: Session, view: MatrixView, busy: Boolean) {
    var userId by remember(view.roomId) { mutableStateOf("") }
    var search by remember(view.roomId) { mutableStateOf("") }
    var sort by remember(view.roomId) { mutableStateOf("Name") }
    var invite by remember(view.roomId) { mutableStateOf<String?>(null) }
    RosterDocuments(session, view, busy)
    Text("Room members · ${view.membersTotal}", style = MaterialTheme.typography.titleLarge)
    OutlinedButton({ session.matrixCommand(MatrixAction.Snapshot) }, enabled = !busy) { Text("Refresh members") }
    if (!view.snapshotAvailable) Text("Membership snapshot not confirmed.")
    MatrixInput("Search members", search, { search = it }, action = ImeAction.Search)
    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        listOf("Name", "Presence", "Trust", "Status").forEach { choice ->
            FilterChip(selected = sort == choice, onClick = { sort = choice }, label = { Text(choice) })
        }
    }
    val filtered = view.members.filter { it.userId.contains(search, true) || it.displayName.contains(search, true) }
    val sorted = when (sort) {
        "Presence" -> filtered.sortedBy { it.presence }
        "Status" -> filtered.sortedBy { it.membership }
        "Trust" -> filtered.sortedByDescending { it.trusted }
        else -> filtered.sortedBy { it.displayName.lowercase() }
    }
    var page by remember(search, sort, sorted.size) { mutableIntStateOf(0) }
    PageNavigation(page, sorted.size) { page = it }
    sorted.drop(page * 40).take(40).forEach { member ->
        TextButton({ userId = member.userId }) { Text("${member.displayName} · ${member.userId}") }
        Text("${member.membership} · ${member.presence} · ${if (member.trusted) "Locally authorized" else "Not locally authorized"}",
            color = matrixColors.secondary, style = MaterialTheme.typography.bodySmall)
    }
    if (view.membersTotal > view.members.size.toULong()) Text("Showing first ${view.members.size} members. Core authorization uses the full membership, not this display.")
    MatrixInput("Matrix user ID (@user:server)", userId, { userId = it }, type = KeyboardType.Email)
    Button({ invite = userId.trim() },
        enabled = !busy && userId.trim().startsWith("@")) { Text("Authorize and invite") }
    OutlinedButton({ session.matrixCommand(MatrixAction.Authorize(userId.trim())) },
        enabled = !busy && userId.trim().startsWith("@")) { Text("Authorize sender locally") }
    invite?.let { target ->
        AlertDialog(onDismissRequest = { invite = null }, title = { Text("Invite to this encrypted room?") },
            text = { Text(target) },
            confirmButton = { Button({ invite = null; session.matrixCommand(MatrixAction.Invite(target)) }, enabled = !busy) { Text("Confirm invite") } },
            dismissButton = { TextButton({ invite = null }) { Text("Cancel") } })
    }
    Text("Pending invitations do not authorize P2P connections. Room membership and signed peer announcements are checked by Rust.")
    Row(verticalAlignment = Alignment.CenterVertically) {
        Text("Auto-download", Modifier.weight(1f))
        Switch(view.autoDownload, { session.matrixCommand(MatrixAction.AutoDownload(it)) }, enabled = !busy,
            modifier = Modifier.semantics { contentDescription = "Auto-download" })
    }
    Text("Enable only if this room's transfers are appropriate for your network and storage.")
    if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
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
            DiagnosticExport(session, state)
            if (state.requestedRefresh) Text("Refresh requested. Reload to see later replies.")
            OutlinedButton(onClick = { session.inspect(Inspection.Page(refresh = true)) }) {
                Text("Request peer refresh")
            }
            Button(onClick = { session.inspect(Inspection.Page(state.offset)) }) { Text("Reload inventory") }
            if (state.offset > 0u) {
                TextButton(onClick = { session.inspect(Inspection.Page(state.previous)) }) { Text("Previous page") }
            }
            if (state.ids.isEmpty()) Text("No transfers on this page. A fresh profile has no trusted rooms.")
            var search by remember(state.offset) { mutableStateOf("") }
            if (state.ids.isNotEmpty()) MatrixInput("Search this page by filename or ID", search,
                { search = it }, action = ImeAction.Search)
            state.ids.forEachIndexed { index, id ->
                val label = state.labels[id].orEmpty()
                if (!label.contains(search, true) && !id.contains(search, true)) return@forEachIndexed
                OutlinedCard(onClick = { session.inspect(Inspection.Detail(id, state.offset)) }) {
                    Text("$label\nTransfer ${state.offset.toULong() + index.toULong() + 1uL} · ${suffix(id)}",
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
                if (item.phase == org.thematrix.engine.LocalPhase.COMPLETE) SaveDownload(session, item)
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
