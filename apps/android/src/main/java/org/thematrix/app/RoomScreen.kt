package org.thematrix.app

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.thematrix.engine.MatrixAction
import org.thematrix.engine.MatrixView

private enum class Page(val title: String, val icon: ImageVector, val parent: Page? = null) {
    CHAT("Chat", Icons.Default.Email),
    FILES("Files", Icons.Default.List),
    PEOPLE("People", Icons.Default.Person),
    SETTINGS("Settings", Icons.Default.Settings),
    NETWORK("Network", Icons.Default.Settings, SETTINGS),
    STORAGE("Downloads", Icons.Default.Settings, SETTINGS),
    ACCOUNT("Session", Icons.Default.Person, SETTINGS),
    ROSTER("Participant lists", Icons.Default.List, PEOPLE)
}

@Composable
internal fun RoomScreen(
    session: Session, running: Status.Running, view: MatrixView?, busy: Boolean,
    inventory: Inventory, link: Link?, relayOnly: Boolean, setRelay: (Boolean) -> Unit,
    error: String?, offlineNotice: String
) {
    val online = view != null
    val home = if (online) Page.CHAT else Page.FILES
    // Save route names only (never messages, credentials or room identifiers).
    // Keep the root as the exit destination and bound repeated tab visits.
    var history by rememberSaveable(online) { mutableStateOf(arrayListOf(home.name)) }
    val route = history.takeIf { it.firstOrNull() == home.name }
        ?.mapNotNull { name -> Page.entries.firstOrNull { it.name == name } }
        ?.takeIf { online || it.none { item -> item == Page.CHAT || item == Page.PEOPLE || item == Page.ROSTER } }
        ?: listOf(home)
    val page = route.last()
    val previous = route.getOrNull(route.lastIndex - 1)
    var draft by remember(view?.roomId) { mutableStateOf("") }
    var connections by remember { mutableStateOf<ULong?>(null) }
    val focus = LocalFocusManager.current
    val prefs = preferences()
    var live by remember { mutableStateOf(prefs.getBoolean("live", true)) }
    var compact by remember { mutableStateOf(prefs.getBoolean("compact", false)) }
    val colors = MaterialTheme.colorScheme
    fun go(next: Page) {
        if (next == page) return
        focus.clearFocus()
        val nextRoute = if (next == home) listOf(home)
            else listOf(home) + (route.drop(1) + next).takeLast(31)
        history = ArrayList(nextRoute.map { it.name })
    }
    fun back() {
        if (previous == null) return
        focus.clearFocus()
        history = ArrayList(route.dropLast(1).map { it.name })
    }
    // At the root the callback is disabled: ComponentActivity/Android owns
    // system Back, including moving the launcher task to the background.
    BackHandler(enabled = previous != null, onBack = ::back)
    LaunchedEffect(view?.roomId) {
        if (view != null) view.roomId?.let {
            prefs.edit().putString("room", roomHint(view.userId, it)).apply()
        }
    }
    LaunchedEffect(page) {
        if (page == Page.FILES) {
            while (true) {
                session.refreshTransfers()
                delay(4000)
            }
        }
    }
    LaunchedEffect(session, running) {
        while (true) {
            connections = session.connections()
            delay(5000)
        }
    }
    LaunchedEffect(page, live, view?.roomId) {
        if (page == Page.CHAT && online && live) {
            while (true) {
                delay(8000)
                session.refreshChat()
            }
        }
    }
    val tabs = if (online) listOf(Page.CHAT, Page.FILES, Page.PEOPLE, Page.SETTINGS)
        else listOf(Page.FILES, Page.SETTINGS)
    Column(Modifier.fillMaxSize().safeDrawingPadding().imePadding()) {
        Surface(color = colors.surface) {
            Row(Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically) {
                previous?.let { destination ->
                    IconButton(::back) { Icon(Icons.Default.ArrowBack, "Back to ${destination.title}") }
                }
                Column(Modifier.weight(1f).padding(start = 4.dp)) {
                    Text(if (page == Page.CHAT) view?.roomId.orEmpty() else page.title,
                        Modifier.semantics { heading() }, style = MaterialTheme.typography.titleMedium,
                        maxLines = 1, overflow = TextOverflow.Ellipsis)
                    val count = connections?.let { "$it P2P connection${if (it == 1uL) "" else "s"}" } ?: "Checking P2P"
                    Text((if (online) "Encrypted room" else "Offline P2P") + " · " + count,
                        color = colors.primary, style = MaterialTheme.typography.labelMedium)
                }
                if (page == Page.CHAT) {
                    IconButton({ session.matrixCommand(MatrixAction.Snapshot) }, enabled = !busy) {
                        Icon(Icons.Default.Refresh, "Refresh messages")
                    }
                }
            }
        }
        if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
        val notice = error ?: (view?.notice ?: offlineNotice)
        if (notice.isNotBlank() && (page != Page.CHAT || error != null || notice !in
                listOf("Message sent.", "Encrypted room selected."))) {
            Text(notice, Modifier.padding(horizontal = 16.dp, vertical = 4.dp)
                .semantics { liveRegion = LiveRegionMode.Polite },
                style = MaterialTheme.typography.bodySmall,
                color = if (error != null) colors.error else colors.secondary,
                maxLines = 2, overflow = TextOverflow.Ellipsis)
        }
        if (page == Page.CHAT && view != null) {
            Conversation(view, compact, Modifier.weight(1f)) {
                session.inspect(Inspection.Page(refresh = true))
                go(Page.FILES)
            }
            Surface(color = colors.surface) {
                Row(Modifier.fillMaxWidth().padding(horizontal = 4.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically) {
                    key(view.roomId) {
                        ShareDocument(session, view, busy) { coordinates ->
                            draft = appendCoordinates(draft, coordinates)
                        }
                    }
                    val canSend = !busy && draft.isNotBlank() && draft.toByteArray().size <= 16384
                    fun send() {
                        if (!canSend) return
                        val submitted = draft
                        session.matrixCommand(MatrixAction.Send(submitted)) {
                            if (draft == submitted) draft = ""
                        }
                    }
                    Column(Modifier.weight(1f)) {
                        MatrixInput("Encrypted message", draft, { draft = it },
                            action = ImeAction.Send, lines = 3, submit = ::send)
                        if (draft.toByteArray().size > 16384) Text("Over 16 KiB", color = colors.error)
                    }
                    FilledIconButton(::send, enabled = canSend) {
                        Icon(Icons.Default.Send, "Send encrypted message")
                    }
                }
            }
        } else key(page) {
            val scroll = rememberScrollState()
            LaunchedEffect(inventory::class, (inventory as? Inventory.Page)?.offset,
                (inventory as? Inventory.Local)?.page?.after) {
                if (page == Page.FILES) scroll.scrollTo(0)
            }
            Column(Modifier.weight(1f).fillMaxWidth().verticalScroll(scroll).padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp)) {
                when (page) {
                    Page.FILES -> InventoryPanel(session, inventory, link?.metered != false)
                    Page.PEOPLE -> if (view != null) {
                        Destination(Page.ROSTER, "Export members or invite from a file") { go(Page.ROSTER) }
                        MatrixMembers(session, view, busy)
                    }
                    Page.ROSTER -> if (view != null) RosterDocuments(session, view, busy)
                    Page.SETTINGS -> {
                        Destination(Page.ACCOUNT, view?.userId ?: "Offline P2P") { go(Page.ACCOUNT) }
                        Destination(Page.NETWORK, if (relayOnly) "Relay only" else "Direct first") { go(Page.NETWORK) }
                        Destination(Page.STORAGE, "File saving and automatic downloads") { go(Page.STORAGE) }
                        HorizontalDivider()
                        LaunchSettings()
                        HorizontalDivider()
                        Toggle("Refresh chat every 8 seconds", live) {
                            live = it
                            prefs.edit().putBoolean("live", it).apply()
                        }
                        Toggle("Compact messages", compact) {
                            compact = it
                            prefs.edit().putBoolean("compact", it).apply()
                        }
                    }
                    Page.NETWORK -> {
                        Text("Peer · ${running.peerSuffix}")
                        ListenPortSetting(running.listenPort)
                        Toggle("Relay server", running.servingRelay, !busy) {
                            session.matrixCommand(MatrixAction.RelayServer(it))
                        }
                        Text(if (running.servingRelay) "Relay server enabled" else "Relay server disabled")
                        Text("Forward traffic for authorized peers until networking stops. This uses data and battery. Turning it off lets existing circuits finish.",
                            style = MaterialTheme.typography.bodySmall)
                        HorizontalDivider()
                        Text(if (relayOnly) "Relay only" else "Direct first")
                        link?.let { Text(it.label + if (it.metered) " · Metered" else "") }
                        RoutingPanel(session, busy, relayOnly, setRelay)
                    }
                    Page.STORAGE -> {
                        Text("Completed files stay private until you save a verified copy. Open Files → Local transfers to save one.")
                        if (android.os.Build.VERSION.SDK_INT >= 29) {
                            var ask by remember { mutableStateOf(prefs.getBoolean("ask", false)) }
                            Toggle("Choose location instead of Downloads", ask) {
                                ask = it
                                prefs.edit().putBoolean("ask", it).apply()
                            }
                        }
                        if (view != null) {
                            Toggle("Auto-download to private storage", view.autoDownload, !busy) {
                                session.matrixCommand(MatrixAction.AutoDownload(it))
                            }
                            Text("Automatic downloads can use mobile data and device storage.")
                        }
                    }
                    Page.ACCOUNT -> SessionPanel(session, view, busy)
                    Page.CHAT -> Unit
                }
            }
        }
        Surface(color = colors.surface) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                tabs.forEach { tab ->
                    val active = (page.parent ?: page) == tab
                    TextButton({ go(tab) }, Modifier.weight(1f).semantics { selected = active },
                        contentPadding = PaddingValues(vertical = 5.dp),
                        colors = ButtonDefaults.textButtonColors(
                            contentColor = if (active) colors.primary else colors.onSurfaceVariant)) {
                        Column(horizontalAlignment = Alignment.CenterHorizontally) {
                            Icon(tab.icon, null, Modifier.size(21.dp))
                            Text(tab.title, style = MaterialTheme.typography.labelMedium)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun Destination(page: Page, detail: String, open: () -> Unit) {
    OutlinedCard(onClick = open) {
        Row(Modifier.fillMaxWidth().padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text(page.title, style = MaterialTheme.typography.titleMedium)
                Text(detail, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            Icon(Icons.Default.KeyboardArrowRight, null)
        }
    }
}

@Composable
private fun Toggle(title: String, checked: Boolean, enabled: Boolean = true, change: (Boolean) -> Unit) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Text(title, Modifier.weight(1f))
        Switch(checked, change, Modifier.semantics { contentDescription = title }, enabled = enabled)
    }
}

@Composable
private fun Conversation(view: MatrixView, compact: Boolean, modifier: Modifier, files: () -> Unit) {
    val list = rememberLazyListState()
    val scope = rememberCoroutineScope()
    val colors = MaterialTheme.colorScheme
    val messages = view.timeline.asReversed()
    var last by remember { mutableStateOf(messages.firstOrNull()?.eventId) }
    LaunchedEffect(messages.firstOrNull()?.eventId) {
        val newest = messages.firstOrNull()
        if (newest != null && newest.eventId != last &&
            (newest.sender == view.userId || list.firstVisibleItemIndex == 0 && list.firstVisibleItemScrollOffset == 0)) {
            list.scrollToItem(0)
        }
        last = newest?.eventId
    }
    Box(modifier.fillMaxWidth()) {
        if (messages.isEmpty()) {
            Column(Modifier.align(Alignment.Center).padding(20.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                Icon(Icons.Default.Lock, null, tint = colors.primary)
                Text("Encrypted conversation", style = MaterialTheme.typography.titleMedium)
                Text("Send a message or tap + to share a file or location.", style = MaterialTheme.typography.bodySmall)
            }
        }
        LazyColumn(Modifier.fillMaxSize(), state = list, reverseLayout = true,
            contentPadding = PaddingValues(12.dp), verticalArrangement = Arrangement.spacedBy(if (compact) 3.dp else 9.dp, Alignment.Bottom)) {
            items(messages, key = { it.eventId }) { message ->
                val mine = message.sender == view.userId
                Row(Modifier.fillMaxWidth(), horizontalArrangement = if (mine) Arrangement.End else Arrangement.Start) {
                    Surface(shape = RoundedCornerShape(16.dp, 16.dp, if (mine) 3.dp else 16.dp, if (mine) 16.dp else 3.dp),
                        color = if (mine) colors.onPrimary else colors.surfaceVariant,
                        contentColor = colors.onSurface, modifier = Modifier.widthIn(max = 320.dp)) {
                        Column(Modifier.padding(horizontal = 13.dp, vertical = if (compact) 5.dp else 10.dp)) {
                            if (!mine) Text(message.sender, color = colors.secondary, style = MaterialTheme.typography.labelMedium)
                            if (message.file) Text(message.body) else LocationMessage(message.body)
                            if (message.file) TextButton(files) { Text("Browse P2P offers") }
                        }
                    }
                }
            }
        }
        if (!view.snapshotAvailable) Text("History unavailable. Refresh to retry.",
            Modifier.align(Alignment.TopCenter), color = colors.error)
        val away by remember { derivedStateOf { list.firstVisibleItemIndex > 0 || list.firstVisibleItemScrollOffset > 0 } }
        if (away) FilledIconButton({ scope.launch { list.animateScrollToItem(0) } },
            Modifier.align(Alignment.BottomEnd).padding(8.dp)) {
            Icon(Icons.Default.KeyboardArrowDown, "Latest messages")
        }
    }
}

@Composable
private fun SessionPanel(session: Session, view: MatrixView?, busy: Boolean) {
    var confirm by remember { mutableStateOf(false) }
    if (view != null) {
        Text(view.userId)
        Text(view.roomId.orEmpty())
        Text("Disconnect and restore your saved session to choose another room.")
        OutlinedButton({ confirm = true }, enabled = !busy) { Text("Keep P2P and disconnect Matrix") }
        if (confirm) AlertDialog(onDismissRequest = { confirm = false },
            title = { Text("Switch to cached room access?") },
            text = { Text("Transfers and seeds stay active. New messages and membership changes stop syncing.") },
            confirmButton = { Button({ confirm = false; session.matrixCommand(MatrixAction.GoOffline) },
                enabled = !busy) { Text("Keep P2P") } },
            dismissButton = { TextButton({ confirm = false }) { Text("Cancel") } })
    }
    view?.roomId?.let { roomId ->
        var quitting by remember(roomId) { mutableStateOf(false) }
        OutlinedButton({ quitting = true }, enabled = !busy) { Text("Quit and leave room") }
        if (quitting) AlertDialog(
            onDismissRequest = { quitting = false },
            title = { Text("Leave this encrypted room?") },
            text = { Text("You’ll leave the room. If you created it and you’re the last joined account, TheMatrix will also forget it for your account. This won’t delete messages or remove other members.") },
            confirmButton = { Button({
                quitting = false
                session.quitRoom(roomId)
            }, enabled = !busy) { Text("Quit and leave") } },
            dismissButton = { TextButton({ quitting = false }) { Text("Cancel") } }
        )
    }
    Button(session::stop) { Text(if (view == null) "Stop networking" else "Disconnect (keep room membership)") }
}
