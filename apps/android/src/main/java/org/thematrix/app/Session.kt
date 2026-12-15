package org.thematrix.app

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import org.thematrix.engine.EngineException
import org.thematrix.engine.MatrixAction
import org.thematrix.engine.MatrixView
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

// Only fixed, user-facing messages cross this boundary. Never display a raw
// native exception, provider response, file path or submitted credentials.
// Raised only before the native room selection commits. Never catch a
// post-selection P2P startup or snapshot failure as a recoverable choice.
internal class RoomRestoreRejected : Exception()

internal class StartupFailure(val guidance: String) : Exception()

internal fun startupGuidance(error: Exception, online: Boolean, choosingRoom: Boolean): String = when (error) {
    is StartupFailure -> error.guidance
    is EngineException.MatrixRestoreRequired -> "A protected session already exists. Choose Restore saved Matrix session."
    is EngineException.MatrixNoSession -> "No saved Matrix session. Enter your username and password and choose Connect to Matrix."
    is EngineException.MatrixSessionUnavailable -> "Check the original homeserver URL and available storage. Keep the protected profile for recovery."
    is EngineException.MatrixClientFailed -> "Matrix client setup failed. Check the homeserver URL and device storage."
    is EngineException.MatrixLoginRejected -> "The homeserver rejected sign-in. Check the account, password and password-login support."
    is EngineException.MatrixTransportFailed -> "Could not reach the homeserver securely. Check the HTTPS address, connection, certificate and device clock."
    is EngineException.MatrixSyncFailed -> "The session was saved but could not be verified or synced. Check connectivity and choose Restore saved Matrix session."
    is EngineException.StorageUnavailable -> "Private app storage is unavailable. Check free space and keep app data for recovery."
    is EngineException.Busy -> "The profile is busy. Wait for the previous connection to close and retry."
    is EngineException.StartFailed -> "The P2P worker could not start. Check the network and selected P2P port."
    else -> when {
        choosingRoom -> "Could not open the encrypted room. Restore your session and check the room ID and membership."
        online -> "Matrix sign-in failed. Check the HTTPS address or restore an existing session."
        else -> "Offline P2P failed to start. Check storage and network availability."
    }
}

data class ExportStatus(val id: String, val busy: Boolean, val message: String)

sealed interface Status {
    data object Idle : Status
    data object Starting : Status
    data object RoomPicker : Status
    data class Running(
        val peerSuffix: String,
        val servingRelay: Boolean,
        val listenPort: Int = DEFAULT_LISTEN_PORT
    ) : Status
    data object Stopping : Status
    data object Failed : Status
    data object ShutdownFailed : Status
}

interface Worker {
    suspend fun start(relayOnly: Boolean): Status.Running
    suspend fun connections(): ULong = 0uL
    suspend fun verifiedDownload(id: String): String? = null
    suspend fun inspect(request: Inspection): Inventory
    suspend fun connectMatrix(relayOnly: Boolean, login: MatrixAction.Connect): MatrixView = error("Matrix unavailable")
    suspend fun selectMatrixRoom(action: MatrixAction): Pair<Status.Running, MatrixView> = error("Matrix unavailable")
    suspend fun matrixCommand(action: MatrixAction): MatrixView = error("Matrix unavailable")
    suspend fun awaitMatrixExit(): Unit = kotlinx.coroutines.awaitCancellation()
    suspend fun awaitExit()
    suspend fun shutdown()
}

// Main-thread confined. One pending stop covers every tap and onStop during startup.
class Session internal constructor(
    private val scope: CoroutineScope,
    private val worker: Worker,
    private val saveConnection: (LastConnection?) -> Unit = {}
) {
    private var connectedWith: LastConnection? = null
    private var interrupted: LastConnection? = null
    internal val canResumeRoom get() = interrupted != null

    internal fun resumeInterruptedRoom() {
        val saved = interrupted ?: return
        if (current.value == Status.Idle || current.value == Status.Failed) restore(saved)
    }
    private fun rememberConnection(value: LastConnection?) {
        connectedWith = value
        saveConnection(value)
    }

    private val current = MutableStateFlow<Status>(Status.Idle)
    val status = current.asStateFlow()
    private var quitRoomId: String? = null
    private var stopSignal: CompletableDeferred<Unit>? = null

    private val view = MutableStateFlow<Inventory>(Inventory.Loading)
    val inventory = view.asStateFlow()
    private var runningScope: CoroutineScope? = null
    private var read: Job? = null
    private var matrixRead: Job? = null
    private var roomChoice: CompletableDeferred<MatrixAction>? = null
    private val matrix = MutableStateFlow<MatrixView?>(null)
    val matrixView = matrix.asStateFlow()
    private val working = MutableStateFlow(false)
    val matrixBusy = working.asStateFlow()
    private val networkNotice = MutableStateFlow("")
    val offlineNotice = networkNotice.asStateFlow()
    private val failure = MutableStateFlow<String?>(null)
    val matrixError = failure.asStateFlow()

    private var pickerTimeout: Job? = null
    private var picking = false
    internal val inPicker get() = picking

    fun beginPicker() { picking = true }

    fun finishPicker() {
        picking = false
        pickerTimeout?.cancel()
        pickerTimeout = null
    }

    fun background(onPickerTimeout: () -> Unit = {}) {
        if (!picking) {
            if (current.value is Status.Running && matrix.value?.roomId != null && quitRoomId == null) {
                interrupted = connectedWith?.takeIf { it.server != null && it.valid() }
            }
            return stop()
        }
        pickerTimeout?.cancel()
        pickerTimeout = scope.launch {
            kotlinx.coroutines.delay(120_000)
            onPickerTimeout()
            stop()
        }
    }

    fun selectRoom(action: MatrixAction) {
        if (current.value != Status.RoomPicker || working.value) return
        if (action !is MatrixAction.CreateRoom && action !is MatrixAction.JoinRoom) return
        // Known joined rooms must not send another join or enable encryption.
        // Invitations, aliases and new rooms still require explicit user action.
        val view = matrix.value ?: return
        val joined = if (action is MatrixAction.JoinRoom) {
            view.rooms.firstOrNull { !it.invited && it.roomId == action.roomId.trim() }
        } else null
        roomChoice?.complete(if (joined != null) {
            MatrixAction.RestoreRoom(roomHint(view.userId, joined.roomId))
        } else action)
    }

    fun matrixCommand(action: MatrixAction, onSuccess: () -> Unit = {}) {
        if (action == MatrixAction.RefreshTimeline || action is MatrixAction.QuitRoom || action is MatrixAction.RestoreRoom) return
        submit(action, onSuccess) { worker.matrixCommand(action) }
    }

    fun share(document: SelectedDocument, context: android.content.Context) {
        if (document.room != matrix.value?.roomId || current.value !is Status.Running) return
        submit(null, { inspect(Inspection.Local()) }) {
            document.publish(context.applicationContext, worker)
        }
    }

    private fun submit(action: MatrixAction?, onSuccess: () -> Unit, execute: suspend () -> MatrixView) {
        val owner = runningScope ?: return
        if (working.value || matrixRead?.isCompleted == false) return
        if (matrix.value == null && action !is MatrixAction.Bootstrap && action !is MatrixAction.RelayOnly
            && action !is MatrixAction.RelayServer) return
        if (current.value == Status.RoomPicker && action != MatrixAction.Snapshot) return
        if (current.value !is Status.Running && current.value != Status.RoomPicker) return
        if (action is MatrixAction.Connect || action is MatrixAction.CreateRoom || action is MatrixAction.JoinRoom) return
        working.value = true
        failure.value = null
        matrixRead = owner.launch {
            try {
                val next = execute()
                if (current.value is Status.Running || current.value == Status.RoomPicker) {
                    if (action is MatrixAction.RelayOnly) {
                        connectedWith?.let { rememberConnection(it.copy(relayOnly = action.enabled)) }
                    }
                    if (action == MatrixAction.GoOffline) {
                        connectedWith?.let { rememberConnection(LastConnection(it.relayOnly, null, null)) }
                    }
                    if (action is MatrixAction.RelayServer) {
                        val running = current.value as? Status.Running ?: return@launch
                        current.value = running.copy(servingRelay = action.enabled)
                    }
                    val previous = matrix.value
                    if (action == MatrixAction.GoOffline || previous == null) {
                        matrix.value = null
                        networkNotice.value = next.notice
                        onSuccess()
                        return@launch
                    }
                    matrix.value = if (!next.snapshotAvailable && next.roomId != null && previous.roomId == next.roomId) {
                        next.copy(members = previous.members, membersTotal = previous.membersTotal, timeline = previous.timeline)
                    } else next
                    onSuccess()
                }
            } catch (error: CancellationException) {
                throw error
            } catch (_: Exception) {
                if (action == MatrixAction.GoOffline) {
                    failure.value = "Matrix shutdown unconfirmed. Stopping the network."
                    stop()
                    return@launch
                }
                failure.value = if (action is MatrixAction.RelayServer)
                    "Relay change not confirmed. Check relay capacity or restart networking."
                else if (action == null)
                    "Share not confirmed. Check storage, room membership and recipients’ signed peer keys. Refresh before retrying."
                else "Matrix action not confirmed. Refresh before retrying."
            } catch (_: LinkageError) {
                failure.value = "Matrix SDK incompatible. Rebuild the bindings and native libraries."
            } finally {
                working.value = false
            }
        }
    }

    // Called only by the foreground room. Never let a late read replace a
    // command result, a different session or a user's pending send.
    suspend fun refreshChat() {
        val owner = runningScope ?: return
        val previous = matrix.value ?: return
        if (current.value !is Status.Running || working.value) return
        val next = try {
            worker.matrixCommand(MatrixAction.RefreshTimeline)
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            previous.copy(snapshotAvailable = false)
        }
        if (owner !== runningScope || current.value !is Status.Running ||
            working.value || previous !== matrix.value || next.roomId != previous.roomId ||
            previous.userId != next.userId) return
        matrix.value = if (next.snapshotAvailable) previous.copy(timeline = next.timeline, snapshotAvailable = true)
            else previous.copy(snapshotAvailable = false)
    }

    // Poll the current read-only page without a loading screen or replaying
    // an action. A new selection, command or filter invalidates the reply.
    suspend fun refreshTransfers() {
        val owner = runningScope ?: return
        val before = view.value
        if (current.value !is Status.Running || read?.isCompleted == false) return
        val request = when (before) {
            is Inventory.Page -> Inspection.Page(before.offset, peerOffset = before.peerOffset)
            is Inventory.Detail -> before.selection
            is Inventory.Local -> before.page
            else -> return
        }
        val next = try {
            worker.inspect(request)
        } catch (e: CancellationException) { throw e }
        catch (_: Exception) { return }
        if (owner !== runningScope || before !== view.value || current.value !is Status.Running) return
        view.value = when {
            next is Inventory.Local && before is Inventory.Local -> next.copy(notice = before.notice)
            next is Inventory.Detail && before is Inventory.Detail -> next.copy(notice = before.notice)
            next is Inventory.Page && before is Inventory.Page -> next
            else -> return
        }
    }

    suspend fun connections(): ULong? {
        val owner = runningScope ?: return null
        return try {
            worker.connections().takeIf { owner === runningScope && current.value is Status.Running }
        } catch (e: CancellationException) { throw e }
        catch (_: Exception) { null }
    }

    suspend fun verifiedDownload(item: LocalItem): String? {
        val owner = runningScope ?: return null
        if (current.value !is Status.Running || !inventory.value.canExport(item)) return null
        val name = worker.verifiedDownload(item.id)
        return name.takeIf { owner === runningScope && current.value is Status.Running &&
            inventory.value.canExport(item) }
    }

    private var exportJob: Job? = null
    private val exportState = MutableStateFlow<ExportStatus?>(null)
    val export = exportState.asStateFlow()

    fun exportDownload(context: android.content.Context, item: LocalItem, destination: android.net.Uri?) {
        val owner = runningScope ?: return
        if (current.value !is Status.Running || exportState.value?.busy == true ||
            !inventory.value.canExport(item)) return
        val app = context.applicationContext
        exportState.value = ExportStatus(item.id, true, "Verifying and saving…")
        exportJob = owner.launch {
            val message = try {
                val name = checkNotNull(verifiedDownload(item))
                writeVerifiedCopy(app, name, item.total, destination)
                if (destination == null) "Saved to Downloads/TheMatrix." else "Verified copy saved."
            } catch (e: CancellationException) { throw e }
            catch (_: Exception) {
                if (destination == null) "Could not verify or save. Refresh and check available space."
                else "Could not verify or save. Discard any partial copy."
            }
            if (owner === runningScope) exportState.value = ExportStatus(item.id, false, message)
        }
    }

    fun filterTransfers(filter: TransferFilter) {
        val local = view.value as? Inventory.Local ?: return
        view.value = local.copy(page = local.page.copy(filter = filter))
    }

    fun inspect(request: Inspection) {
        val owner = runningScope ?: return
        if (current.value !is Status.Running || read?.isCompleted == false) return
        if (request is Inspection.Control) {
            val state = view.value as? Inventory.Local ?: return
            if (request.page != state.page || request.item !in state.visible ||
                !request.item.allows(request.operation)) return
        }
        if (request is Inspection.SetBlocked) {
            val state = view.value
            val allowed = if (request.blocked) {
                (state is Inventory.Detail && state.providers.any { it.id == request.peer && !it.blocked }) ||
                    (state is Inventory.Page && state.peers.any { it.id == request.peer && !it.blocked })
            } else {
                (state is Inventory.Blocks && request.peer in state.peers) ||
                    (state is Inventory.Page && state.peers.any { it.id == request.peer && it.blocked })
            }
            if (!allowed) return
        }
        if (request is Inspection.Action) {
            val detail = view.value as? Inventory.Detail ?: return
            if (!detail.allows(request)) return
        }
        view.value = Inventory.Loading
        read = owner.launch {
            val result = try {
                worker.inspect(request)
            } catch (error: CancellationException) {
                throw error
            } catch (_: Exception) {
                Inventory.Unavailable
            } catch (_: LinkageError) {
                Inventory.Unavailable
            }
            if (current.value is Status.Running) view.value = result
        }
    }

    fun start(relayOnly: Boolean = false) = begin(relayOnly, null)

    fun startOnline(relayOnly: Boolean, login: MatrixAction.Connect) = begin(relayOnly, login)

    private suspend fun chooseRoom(signal: CompletableDeferred<Unit>): MatrixAction? = coroutineScope {
        val choice = CompletableDeferred<MatrixAction>()
        roomChoice = choice
        runningScope = this
        current.value = Status.RoomPicker
        val exit = async { worker.awaitMatrixExit() }
        try {
            select<MatrixAction?> {
                signal.onAwait { null }
                choice.onAwait { it }
                exit.onAwait { error("Matrix synchronization stopped") }
            }
        } finally {
            exit.cancel()
            runningScope = null
            roomChoice = null
            matrixRead?.cancelAndJoin()
            matrixRead = null
        }
    }

    private suspend fun openRoom(signal: CompletableDeferred<Unit>, hint: String?): Status.Running? {
        // Attempt a saved hint once. After rejection only an explicit choice
        // can retry, so a stale membership cannot create a reconnect loop.
        var pending = hint?.let { MatrixAction.RestoreRoom(it) }
        while (!signal.isCompleted) {
            val selected = pending ?: chooseRoom(signal) ?: return null
            pending = null
            if (signal.isCompleted) return null
            current.value = Status.Starting
            failure.value = null
            try {
                val (running, room) = worker.selectMatrixRoom(selected)
                if (!signal.isCompleted) matrix.value = room
                return running
            } catch (_: RoomRestoreRejected) {
                if (signal.isCompleted) return null
                interrupted = null
                failure.value = "Could not verify the encrypted room. Check your connection, refresh rooms and try again. Keep your app data."
            }
        }
        return null
    }

    internal fun restore(connection: LastConnection) {
        if (connection.valid()) begin(connection.relayOnly, connection.login(), connection.hint)
    }

    private fun begin(relayOnly: Boolean, login: MatrixAction.Connect?, hint: String? = null) {
        if (current.value != Status.Idle && current.value != Status.Failed) return
        if (hint == null) interrupted = null
        val signal = CompletableDeferred<Unit>()
        stopSignal = signal
        current.value = Status.Starting
        networkNotice.value = ""
        matrix.value = null
        failure.value = null
        val server = login?.homeserver
        val online = login != null
        var credentials = login
        scope.launch {
            var result: Status = Status.Idle
            try {
                val snapshot = if (!online) worker.start(relayOnly) else coroutineScope {
                    val connected = try {
                        worker.connectMatrix(relayOnly, checkNotNull(credentials))
                    } finally {
                        credentials = null
                    }
                    if (signal.isCompleted) return@coroutineScope null
                    matrix.value = connected
                    openRoom(signal, hint)
                }
                if (!signal.isCompleted && snapshot != null) {
                    val room = matrix.value
                    val savedHint = room?.roomId?.let { roomHint(room.userId, it) }
                    interrupted = null
                    rememberConnection(LastConnection(relayOnly, server, savedHint))
                    current.value = snapshot
                }
                if (!signal.isCompleted && snapshot != null) coroutineScope {
                    runningScope = this
                    inspect(Inspection.Page())
                    val exit = async { worker.awaitExit() }
                    try {
                        select<Unit> {
                            signal.onAwait { }
                            exit.onAwait { result = Status.Failed }
                        }
                    } finally {
                        runningScope = null
                        exportState.value = null
                        exportJob?.cancel()
                        exportJob = null
                        read?.cancel()
                        read = null
                        matrixRead?.cancel()
                        matrixRead = null
                        exit.cancel()
                    }
                }
            } catch (error: CancellationException) {
                throw error
            } catch (error: Exception) {
                result = Status.Failed
                failure.value = startupGuidance(error, online, matrix.value != null)
            } catch (_: LinkageError) {
                result = Status.Failed
                failure.value = "Matrix SDK incompatible. Rebuild the bindings and native libraries."
            } finally {
                credentials = null
                finishPicker()
                current.value = Status.Stopping
                roomChoice = null
                val quitting = quitRoomId
                quitRoomId = null
                matrix.value = null
                working.value = false
                view.value = Inventory.Loading
                networkNotice.value = ""
                if (quitting != null) {
                    try {
                        networkNotice.value = worker.matrixCommand(MatrixAction.QuitRoom(quitting)).notice
                    } catch (_: Exception) {
                        failure.value = "Leave or cleanup unconfirmed. Restore your session to check membership."
                    } catch (_: LinkageError) {
                        failure.value = "Room quit unavailable. Rebuild the SDK and app together."
                    }
                }
                try {
                    worker.shutdown()
                } catch (error: CancellationException) {
                    throw error
                } catch (_: Exception) {
                    result = Status.ShutdownFailed
                } catch (_: LinkageError) {
                    result = Status.ShutdownFailed
                }
                stopSignal = null
                current.value = result
            }
        }
    }

    // Only the confirmed foreground action sets this. Background and
    // ordinary disconnect must never turn into a membership change.
    fun quitRoom(roomId: String) {
        if (current.value !is Status.Running || working.value || matrix.value?.roomId != roomId) return
        failure.value = null
        interrupted = null
        rememberConnection(null)
        quitRoomId = roomId
        stop()
    }

    fun stop() {
        finishPicker()
        val signal = stopSignal ?: return
        current.value = Status.Stopping
        signal.complete(Unit)
    }
}
