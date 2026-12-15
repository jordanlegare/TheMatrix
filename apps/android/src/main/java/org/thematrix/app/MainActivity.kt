package org.thematrix.app

import android.os.Bundle
import androidx.fragment.app.FragmentActivity
import androidx.biometric.BiometricPrompt
import android.view.WindowManager
import kotlinx.coroutines.flow.first
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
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

class MainActivity : FragmentActivity() {
    private val app get() = application as MatrixApplication
    private val session get() = app.session
    internal val access get() = app.access
    private lateinit var prompt: BiometricPrompt

    internal fun changeLock(enabled: Boolean) {
        access.request(prompt, if (enabled) Challenge.ENABLE else Challenge.DISABLE)
    }

    override fun onStop() {
        // Rotation/multi-window configuration replacement is not a user
        // leaving the task. The application-owned session survives recreation.
        super.onStop()
        if (!isChangingConfigurations) {
            // Keep the activity-result handlers alive during a bounded SAF handoff.
            if (!session.inPicker) access.leave(prompt)
            session.background { access.leave(prompt) }
        }
    }

    override fun onResume() {
        super.onResume()
        session.finishPicker()
        access.enter(prompt)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        prompt = access.bind(this)
        setContent {
            MaterialTheme(colorScheme = matrixColors) {
                Surface(Modifier.fillMaxSize(), color = matrixColors.background) {
                    if (!access.open) {
                        LockedScreen(access) { access.request(prompt, Challenge.UNLOCK) }
                    } else key(access.visit) {
                        val ready by produceState(false) {
                            session.status.first { it != Status.Stopping }
                            val saved = kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) {
                                applicationContext.getSharedPreferences("matrix-ui", MODE_PRIVATE).all
                                app.connections.read()
                            }
                            if (access.consumeRestore() && saved != null) {
                                val prefs = getSharedPreferences("matrix-ui", MODE_PRIVATE)
                                val edit = prefs.edit().putBoolean("relay", saved.relayOnly)
                                saved.server?.let { edit.putString("server", it) }
                                edit.apply()
                                session.restore(saved)
                            }
                            value = true
                        }
                        if (ready) {
                            Dashboard(session)
                            FirstSharePermissions()
                        } else MatrixSplash()
                    }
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
    val prefs = preferences()
    val serverField = remember { mutableStateOf(prefs.getString("server", null) ?: "https://matrix.org") }
    val usernameField = remember { mutableStateOf(prefs.getString("username", null).orEmpty()) }
    var relayOnly by remember { mutableStateOf(prefs.getBoolean("relay", false)) }
    fun setRelay(value: Boolean) {
        relayOnly = value
        prefs.edit().putBoolean("relay", value).apply()
    }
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
    val active = status as? Status.Running
    if (active != null) {
        RoomScreen(session, active, matrix, matrixBusy, inventory, link, relayOnly, ::setRelay, matrixError, offlineNotice)
        return
    }
    if (status == Status.Starting) {
        MatrixSplash(session::stop)
        return
    }
    val scroll = rememberScrollState()
    LaunchedEffect(status) { scroll.scrollTo(0) }
    Column(Modifier.fillMaxSize().safeDrawingPadding().imePadding().verticalScroll(scroll).padding(20.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Text("TheMatrix", Modifier.semantics { heading() }, style = MaterialTheme.typography.headlineLarge)
        val label = when (status) {
            Status.Idle -> "Stopped"
            Status.Failed -> "Connection stopped"
            Status.RoomPicker -> "Choose an encrypted room"
            Status.ShutdownFailed -> "Shutdown unconfirmed. Force stop TheMatrix in Android settings, reopen it and restore your saved session. Keep app data."
            Status.Stopping -> "Stopping…"
            else -> "Connecting…"
        }
        Text(label, Modifier.semantics { liveRegion = LiveRegionMode.Polite }, color = matrixColors.primary)
        matrixError?.let { Text(it, color = MaterialTheme.colorScheme.error) }
        if (status == Status.Idle && matrixError == null && offlineNotice.isNotBlank()) {
            Text(offlineNotice, Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        }
        if (status == Status.Idle || status == Status.Failed) {
            if (session.canResumeRoom) {
                Button(session::resumeInterruptedRoom, Modifier.fillMaxWidth()) {
                    Text("Resume interrupted room")
                }
            }
            Text("Sign in for encrypted chat and P2P file sharing.")
            MatrixLogin(session, relayOnly, serverField, usernameField)
            HorizontalDivider()
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Relay only", Modifier.weight(1f))
                Switch(relayOnly, ::setRelay, Modifier.semantics { contentDescription = "Relay only" })
            }
            Text(if (relayOnly) "Peer traffic uses relay routes." else "Try direct routes first, then available relays.")
            ListenPortSetting()
            OutlinedButton({ session.start(relayOnly) }, Modifier.fillMaxWidth()) { Text("Start offline P2P") }
            Text("Offline uses cached room access. Starting protects device keys with Android Keystore. Older builds cannot open upgraded profiles.",
                style = MaterialTheme.typography.bodySmall)
            HorizontalDivider()
            LaunchSettings()
        }
        if (status == Status.RoomPicker) matrix?.let { MatrixRoomPicker(session, it, matrixBusy) }
        if (status == Status.RoomPicker) {
            OutlinedButton(session::stop) { Text("Disconnect") }
        }
    }
}

@Composable
private fun MatrixLogin(
    session: Session, relayOnly: Boolean,
    serverField: MutableState<String>, usernameField: MutableState<String>
) {
    val prefs = preferences()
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
        if (safeServer(homeserver.trim())) {
            val edit = prefs.edit().putString("server", homeserver.trim())
            if (!restore) edit.putString("username", username.trim())
            edit.apply()
        }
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
    val prefs = preferences()
    val recent = remember(view.userId, view.rooms) {
        val hint = prefs.getString("room", null)
        if (hint == null) null else view.rooms.firstOrNull { !it.invited && roomHint(view.userId, it.roomId) == hint }
    }
    view.rooms.sortedByDescending { it == recent }.drop(page * 40).take(40).forEach { room ->
        OutlinedButton({ session.selectRoom(MatrixAction.JoinRoom(room.roomId)) },
            enabled = !busy, modifier = Modifier.fillMaxWidth()) {
            Text("${if (room.invited) "Accept invitation" else if (room == recent) "Last room" else "Open room"} · ${room.roomId}")
        }
    }
    if (view.roomsTotal > view.rooms.size.toULong()) Text("Showing first ${view.rooms.size} of ${view.roomsTotal} rooms. Enter a room ID to open another.")
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun MatrixMembers(session: Session, view: MatrixView, busy: Boolean) {
    var userId by remember(view.roomId) { mutableStateOf("") }
    var search by remember(view.roomId) { mutableStateOf("") }
    val prefs = preferences()
    var sort by remember { mutableStateOf(prefs.getString("sort", null) ?: "Name") }
    var invite by remember(view.roomId) { mutableStateOf<String?>(null) }
    Text("Room members · ${view.membersTotal}", style = MaterialTheme.typography.titleLarge)
    OutlinedButton({ session.matrixCommand(MatrixAction.Snapshot) }, enabled = !busy) { Text("Refresh members") }
    if (!view.snapshotAvailable) Text("Membership snapshot not confirmed.")
    MatrixInput("Search members", search, { search = it }, action = ImeAction.Search)
    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        listOf("Name", "Presence", "Trust", "Status").forEach { choice ->
            FilterChip(selected = sort == choice, onClick = { sort = choice; prefs.edit().putString("sort", choice).apply() }, label = { Text(choice) })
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
    if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
}

@Composable
internal fun InventoryPanel(session: Session, state: Inventory, metered: Boolean) {
    val prefs = preferences()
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
            Button({ session.inspect(Inspection.Local(filter = prefs.transferFilter())) }, Modifier.fillMaxWidth()) { Text("Local transfers") }
            TextButton({ session.inspect(Inspection.Blocks()) }) { Text("Blocked peers") }
            Text("Connections: ${state.connections} · Inventory entries: ${state.entries}", color = matrixColors.secondary)
            Text("Published discovery routes: ${state.publishedRoutes?.toString() ?: "Not confirmed"}")
            Text("Publication history, not a reachability guarantee.", style = MaterialTheme.typography.bodySmall)
            val peerOffset = state.peerOffset
            OutlinedButton({ session.inspect(Inspection.Page(state.offset, peerOffset = if (peerOffset == null) 0u else null)) }) {
                Text(if (peerOffset == null) "Live connected peers" else "Hide connected peers")
            }
            if (peerOffset != null) {
                Text("Observed links · current worker", style = MaterialTheme.typography.titleMedium)
                if (state.peers.isEmpty()) Text("No connected peers on this page.")
                state.peers.forEach { peer ->
                    key(peer.id) {
                        OutlinedCard {
                            Column(Modifier.fillMaxWidth().padding(12.dp)) {
                                Text(peer.id, fontFamily = FontFamily.Monospace)
                                Text(peer.route, color = matrixColors.secondary)
                                BlockControl(session, peer.id, !peer.blocked)
                            }
                        }
                    }
                }
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    if (peerOffset > 0u) TextButton({
                        session.inspect(Inspection.Page(state.offset, peerOffset = peerOffset - 64u))
                    }) { Text("Previous peers") }
                    if (state.peers.size == 64 && peerOffset <= UInt.MAX_VALUE - 64u) TextButton({
                        session.inspect(Inspection.Page(state.offset, peerOffset = peerOffset + 64u))
                    }) { Text("Next peers") }
                }
            }
            DiagnosticExport(session, state)
            if (state.requestedRefresh) Text("Refresh requested. Reload to see later replies.")
            OutlinedButton(onClick = { session.inspect(Inspection.Page(state.offset, refresh = true, peerOffset = state.peerOffset)) }) {
                Text("Request peer refresh")
            }
            Button(onClick = { session.inspect(Inspection.Page(state.offset, peerOffset = state.peerOffset)) }) { Text("Reload inventory") }
            if (state.offset > 0u) {
                TextButton(onClick = { session.inspect(Inspection.Page(state.previous, peerOffset = state.peerOffset)) }) { Text("Previous page") }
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
                TextButton(onClick = { session.inspect(Inspection.Page(offset, peerOffset = state.peerOffset)) }) { Text("Next page") }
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
    val prefs = preferences()
    var pending by remember(state.page) { mutableStateOf<Inspection.Control?>(null) }
    TextButton(onClick = back) { Text("Back to inventory") }
    Text("Local transfers", Modifier.semantics { heading() }, style = MaterialTheme.typography.titleLarge)
    Text("Recent download updates and files shared from this device. Retry from a current peer offer.")
    state.notice?.let { Text(it, Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
    Button({ session.inspect(state.page) }) { Text("Refresh transfers") }
    if (state.page.after.isNotEmpty()) {
        TextButton({ session.inspect(state.page.copy(after = "")) }) { Text("First page") }
    }
    val recipientOffset = state.page.recipientOffset
    OutlinedButton({
        session.inspect(state.page.copy(recipientOffset = if (recipientOffset == null) 0u else null))
    }) { Text(if (recipientOffset == null) "Remote recipient progress" else "Hide recipient reports") }
    if (recipientOffset != null) {
        Text("Recipient-reported progress", Modifier.semantics { heading() }, style = MaterialTheme.typography.titleMedium)
        Text("Reports are not local verified download receipts. They may be delayed or expire.")
        if (state.recipients.isEmpty()) Text("No recipient reports on this page.")
        state.recipients.forEach { report ->
            key(report.transferId, report.recipientPeerId) {
                OutlinedCard {
                    Column(Modifier.fillMaxWidth().padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(report.filename, style = MaterialTheme.typography.titleSmall)
                        Text("Recipient · ${report.recipientPeerId}", fontFamily = FontFamily.Monospace)
                        Text(if (report.complete) "Reported complete" else "Receiving")
                        Text("${report.completedBytes} of ${report.totalBytes} bytes")
                        if (report.totalBytes > 0uL) LinearProgressIndicator(
                            progress = { (report.completedBytes.toDouble() / report.totalBytes.toDouble()).toFloat().coerceIn(0f, 1f) },
                            modifier = Modifier.fillMaxWidth()
                        )
                    }
                }
            }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (recipientOffset > 0u) TextButton({
                session.inspect(state.page.copy(recipientOffset = recipientOffset - 64u))
            }) { Text("Previous reports") }
            if (state.recipients.size == 64 && recipientOffset <= UInt.MAX_VALUE - 64u) TextButton({
                session.inspect(state.page.copy(recipientOffset = recipientOffset + 64u))
            }) { Text("Next reports") }
        }
    }
    Text("Filter this page", Modifier.semantics { heading() })
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        TransferFilter.entries.forEach { filter ->
            val count = state.items.count(filter::matches)
            FilterChip(
                selected = filter == state.page.filter,
                onClick = { session.filterTransfers(filter); prefs.edit().putString("filter", filter.name).apply() },
                label = { Text("${filter.title} ($count)") }
            )
        }
    }
    val visible = state.visible
    if (state.items.isEmpty()) Text("No local transfers on this page.")
    else if (visible.isEmpty()) Text("No matches on this page. Change the filter or page.")
    visible.forEachIndexed { index, item ->
        key(item.id) {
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
    var pending by remember(state.selection, state.digest) { mutableStateOf<Inspection.Action?>(null) }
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
    if (state.canExport(state.local)) SaveDownload(session, state.local)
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
