package org.thematrix.app

import android.content.Context
import android.net.Uri
import android.os.Build
import android.provider.MediaStore
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import android.provider.OpenableColumns
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import java.io.File
import java.io.InputStream
import java.io.OutputStream
import kotlinx.coroutines.*
import org.thematrix.engine.MatrixAction
import org.thematrix.engine.MatrixView

internal fun documentName(value: String?): String {
    val name = value?.trim().orEmpty()
    return name.takeIf {
        it.isNotEmpty() && it != "." && it != ".." && it.toByteArray().size <= 240 &&
            it.none { c -> c in "/\\:" || c.isISOControl() || Character.getType(c) == Character.FORMAT.toInt() }
    } ?: "shared-file.bin"
}

internal suspend fun copyDocument(input: InputStream, output: OutputStream, limit: Long): Long {
    val buffer = ByteArray(64 * 1024)
    var count = 0L
    while (true) {
        currentCoroutineContext().ensureActive()
        val n = input.read(buffer)
        if (n < 0) return count
        require(n > 0 && n <= limit - count)
        output.write(buffer, 0, n)
        count += n
    }
}

data class SelectedDocument(val room: String, val uri: Uri, val name: String, val bytes: Long?) {
    suspend fun publish(context: Context, worker: Worker): MatrixView = withContext(Dispatchers.IO) {
        val dir = File(context.noBackupFilesDir, "data/outgoing")
        check(dir.isDirectory || dir.mkdir())
        val file = File(dir, documentName(name))
        val limit = minOf(96L shl 30, ((dir.usableSpace - (32L shl 20)) / 2).coerceAtLeast(0))
        require(bytes == null || bytes in 0..limit)
        check(file.createNewFile())
        try {
            val size = checkNotNull(context.contentResolver.openInputStream(uri)).use { input ->
                file.outputStream().use { copyDocument(input, it, minOf(bytes ?: limit, limit)) }
            }
            require(bytes == null || bytes == size)
            ensureActive()
            // The Rust actor can outlive a cancelled foreign future. Hold the private
            // source until it has finished building its immutable encrypted snapshot.
            withContext(NonCancellable) {
                worker.matrixCommand(MatrixAction.Share(room, file.name, size.toULong()))
            }
        } finally {
            check(file.delete() || !file.exists())
        }
    }
}

private fun Session.pick(onFailure: () -> Unit, launch: () -> Unit) {
    beginPicker()
    try {
        launch()
    } catch (_: android.content.ActivityNotFoundException) {
        finishPicker()
        onFailure()
    }
}

@Composable
internal fun ShareDocument(session: Session, view: MatrixView, busy: Boolean) {
    val room = view.roomId ?: return
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var selected by remember(room) { mutableStateOf<SelectedDocument?>(null) }
    var error by remember(room) { mutableStateOf<String?>(null) }
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        session.finishPicker()
        if (uri != null && uri.scheme == "content") scope.launch {
            try {
                selected = withContext(Dispatchers.IO) {
                    val columns = arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
                    context.contentResolver.query(uri, columns, null, null, null).use { cursor ->
                        val row = cursor?.takeIf { it.moveToFirst() }
                        val name = row?.let { c ->
                            c.getColumnIndex(columns[0]).takeIf { it >= 0 }?.let(c::getString)
                        }
                        val size = row?.let { c ->
                            c.getColumnIndex(columns[1]).takeIf { it >= 0 && !c.isNull(it) }
                                ?.let(c::getLong)?.takeIf { it >= 0 }
                        }
                        SelectedDocument(room, uri, documentName(name), size)
                    }
                }
            } catch (e: CancellationException) { throw e }
            catch (_: Exception) { error = "Cannot read this document. Choose another file." }
        }
    }
    IconButton({
        error = null
        session.pick({ error = "No document picker available." }) { picker.launch(arrayOf("*/*")) }
    }, enabled = !busy) { Icon(Icons.Default.Add, "Share a file via P2P") }
    error?.let { message ->
        AlertDialog(onDismissRequest = { error = null }, title = { Text("File unavailable") },
            text = { Text(message) }, confirmButton = { TextButton({ error = null }) { Text("OK") } })
    }
    selected?.let { file ->
        AlertDialog(onDismissRequest = { selected = null },
            title = { Text("Share encrypted file?") },
            text = {
                Text("${file.name} · ${file.bytes?.let { "$it bytes" } ?: "Size unknown"}\n\nTo $room\n\nKeep the app open while preparing the P2P offer. Mobile data may be used. The original stays on your device.")
            },
            confirmButton = { Button({
                selected = null
                session.share(file, context)
            }, enabled = !busy) { Text("Share via P2P") } },
            dismissButton = { TextButton({ selected = null }) { Text("Cancel") } })
    }
}

@Composable
internal fun RosterDocuments(session: Session, view: MatrixView, busy: Boolean) {
    val resolver = LocalContext.current.contentResolver
    val scope = rememberCoroutineScope()
    var preview by remember(view.roomId) { mutableStateOf<String?>(null) }
    var status by remember(view.roomId) { mutableStateOf("") }
    var export by remember(view.roomId) { mutableStateOf<String?>(null) }
    val save = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("text/plain")) { uri ->
        session.finishPicker()
        val text = export
        export = null
        if (uri != null && uri.scheme == "content" && text != null) scope.launch {
            status = try {
                withContext(Dispatchers.IO) {
                    checkNotNull(resolver.openOutputStream(uri, "wt")).use { it.write(text.toByteArray()) }
                }
                "Roster saved."
            } catch (e: CancellationException) { throw e }
            catch (_: Exception) { "Roster could not be saved." }
        }
    }
    val open = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        session.finishPicker()
        if (uri != null && uri.scheme == "content") scope.launch {
            try {
                preview = withContext(Dispatchers.IO) {
                    val out = java.io.ByteArrayOutputStream()
                    checkNotNull(resolver.openInputStream(uri)).use { copyDocument(it, out, 256L * 1024) }
                    out.toByteArray().decodeToString(throwOnInvalidSequence = true)
                        .removePrefix("\uFEFF").lineSequence().map { it.trim() }
                        .filter { it.isNotEmpty() && !it.startsWith("#") && it != view.userId }
                        .distinct().take(65).toList().also { users ->
                            require(users.size in 1..64 && users.all { user ->
                                user.startsWith("@") && user.length <= 255 && user.none { it.isISOControl() || Character.getType(it) == Character.FORMAT.toInt() }
                            })
                        }.joinToString("\n")
                }
            } catch (e: CancellationException) { throw e }
            catch (_: Exception) { status = "Choose a UTF-8 list of 1–64 other Matrix IDs, up to 256 KiB." }
        }
    }
    Text("Participant list · exported IDs and room ID are plain text.")
    OutlinedButton({
        status = ""
        session.matrixCommand(MatrixAction.ExportRoster) {
            export = session.matrixView.value?.roster
            if (export != null) session.pick({ status = "No document picker available." }) {
                save.launch("thematrix-room-participants.txt")
            }
        }
    }, enabled = !busy) { Text("Save participant list") }
    OutlinedButton({
        status = ""
        session.pick({ status = "No document picker available." }) { open.launch(arrayOf("text/*")) }
    }, enabled = !busy) { Text("Review invitations from file") }
    if (status.isNotBlank()) Text(status)
    preview?.let { ids ->
        AlertDialog(onDismissRequest = { preview = null },
            title = { Text("Authorize and invite to ${view.roomId}?") },
            text = { Text(ids, Modifier.verticalScroll(rememberScrollState())) },
            confirmButton = { Button({
                preview = null
                session.matrixCommand(MatrixAction.InviteRoster(ids))
            }, enabled = !busy) { Text("Invite listed accounts") } },
            dismissButton = { TextButton({ preview = null }) { Text("Cancel") } })
    }
}

@Composable
internal fun PageNavigation(page: Int, count: Int, change: (Int) -> Unit) {
    if (count <= 40) return
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        TextButton({ change(page - 1) }, enabled = page > 0) { Text("Previous") }
        TextButton({ change(page + 1) }, enabled = (page + 1) * 40 < count) { Text("Next") }
        Text("Page ${page + 1} of ${(count + 39) / 40}")
    }
}

@Composable
internal fun RoutingPanel(session: Session, busy: Boolean, relayOnly: Boolean, applied: (Boolean) -> Unit) {
    val prefs = preferences()
    var address by remember { mutableStateOf(prefs.getString("bootstrap", null).orEmpty()) }
    OutlinedButton({
        val next = !relayOnly
        session.matrixCommand(MatrixAction.RelayOnly(next)) { applied(next) }
    }, enabled = !busy) { Text(if (relayOnly) "Use direct first" else "Switch to relay only") }
    val canAdd = !busy && address.contains("/p2p/")
    fun addPeer() {
        if (!canAdd) return
        val submitted = address
        session.matrixCommand(MatrixAction.Bootstrap(submitted.trim())) {
            prefs.edit().putString("bootstrap", submitted.trim()).apply()
        }
    }
    MatrixInput("Bootstrap address ending in /p2p/peer-ID", address, { address = it.take(2048) },
        type = KeyboardType.Uri, action = ImeAction.Go, submit = ::addPeer)
    OutlinedButton(::addPeer, enabled = canAdd) { Text("Add bootstrap peer") }
    TextButton({
        address = ""
        prefs.edit().remove("bootstrap").apply()
    }, enabled = !busy) { Text("Forget saved address") }
}

internal suspend fun writeVerifiedCopy(context: Context, name: String, size: ULong, destination: Uri?) =
    withContext(Dispatchers.IO) {
        val downloads = File(context.noBackupFilesDir, "downloads")
        val source = File(downloads, name)
        check(source.name == name && !java.nio.file.Files.isSymbolicLink(source.toPath()))
        check(source.canonicalFile.parentFile == downloads.canonicalFile && source.isFile)
        check(source.length().toULong() == size)
        val resolver = context.contentResolver
        suspend fun copyTo(uri: Uri) {
            source.inputStream().use { input ->
                checkNotNull(resolver.openOutputStream(uri, "wt")).use { output ->
                    check(copyDocument(input, output, size.toLong()).toULong() == size)
                }
            }
            currentCoroutineContext().ensureActive()
        }
        if (destination != null) {
            require(destination.scheme == "content")
            copyTo(destination)
            return@withContext destination
        }
        check(Build.VERSION.SDK_INT >= 29)
        val values = android.content.ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, documentName(name))
            put(MediaStore.MediaColumns.MIME_TYPE,
                android.webkit.MimeTypeMap.getSingleton().getMimeTypeFromExtension(source.extension.lowercase())
                    ?: "application/octet-stream")
            put(MediaStore.MediaColumns.RELATIVE_PATH, android.os.Environment.DIRECTORY_DOWNLOADS + "/TheMatrix/")
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val uri = checkNotNull(resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values))
        var published = false
        try {
            copyTo(uri)
            values.clear()
            values.put(MediaStore.MediaColumns.IS_PENDING, 0)
            check(resolver.update(uri, values, null, null) == 1)
            published = true
            uri
        } finally {
            // Never delete a user-selected document or another download.
            if (!published) resolver.delete(uri, null, null)
        }
    }

@Composable
internal fun SaveDownload(session: Session, item: LocalItem) {
    val context = LocalContext.current
    val prefs = preferences()
    val ask = Build.VERSION.SDK_INT < 29 || prefs.getBoolean("ask", false)
    val export by session.export.collectAsState()
    val busy = export?.busy == true
    var error by remember(item.id) { mutableStateOf("") }
    val save = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri ->
        session.finishPicker()
        if (uri?.scheme == "content") session.exportDownload(context, item, uri)
    }
    fun choose() {
        error = ""
        session.pick({ error = "No document picker available." }) {
            save.launch("download-${item.id.takeLast(8).filter { it.isLetterOrDigit() }}.bin")
        }
    }
    Button({
        if (ask) choose() else session.exportDownload(context, item, null)
    }, enabled = !busy) { Text(if (ask) "Save verified copy as…" else "Save to Downloads") }
    if (!ask) TextButton(::choose, enabled = !busy) { Text("Save as…") }
    if (error.isNotEmpty()) Text(error)
    export?.takeIf { it.id == item.id }?.let { Text(it.message) }
}

@Composable
internal fun DiagnosticExport(session: Session, page: Inventory.Page) {
    val scope = rememberCoroutineScope()
    val resolver = LocalContext.current.contentResolver
    var message by remember { mutableStateOf("") }
    var report by remember { mutableStateOf("") }
    val save = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("text/plain")) { uri ->
        session.finishPicker()
        val snapshot = report
        report = ""
        if (uri != null && uri.scheme == "content" && snapshot.isNotEmpty()) scope.launch {
            message = try {
                withContext(Dispatchers.IO) {
                    checkNotNull(resolver.openOutputStream(uri, "wt")).use { it.write(snapshot.toByteArray()) }
                }
                "Diagnostics saved."
            } catch (e: CancellationException) { throw e }
            catch (_: Exception) { "Could not save diagnostics." }
        }
    }
    TextButton({
        val running = session.status.value as? Status.Running ?: return@TextButton
        report = buildString {
            appendLine("TheMatrix Android · SDK ${android.os.Build.VERSION.SDK_INT}")
            appendLine("Matrix connected = ${session.matrixView.value != null}")
            appendLine("Relay server = ${running.servingRelay}")
            appendLine("Connections = ${page.connections}")
            appendLine("Inventory entries = ${page.entries}")
            appendLine("Visible page size = ${page.ids.size}")
            appendLine("Refresh requested = ${page.requestedRefresh}")
        }
        session.pick({ message = "No document picker available." }) { save.launch("thematrix-diagnostics.txt") }
    }) { Text("Save diagnostics without identifiers") }
    if (message.isNotBlank()) Text(message)
}
