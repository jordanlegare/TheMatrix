package org.thematrix.app

import android.app.Application
import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext
import org.thematrix.engine.Engine
import org.thematrix.engine.EngineException
import org.thematrix.sdk.AndroidTls
import org.thematrix.sdk.ProfileProblem
import org.thematrix.sdk.ProfileStorageException
import kotlinx.coroutines.CancellationException
import org.thematrix.engine.LocalTransfer
import org.thematrix.sdk.unlockAndroidIdentity
import org.thematrix.engine.EnginePhase
import org.thematrix.engine.MatrixAction
import org.thematrix.engine.MatrixView
import org.thematrix.engine.engineApiVersion
import org.thematrix.engine.networkApiVersion

class MatrixApplication : Application() {
    // Survives Activity replacement so no second worker can race cleanup.
    internal val access by lazy { LaunchAccess(this) }
    internal val connections by lazy { ConnectionStore(this) }
    val session by lazy { Session(MainScope(), NativeWorker(this)) { connections.save(it) } }
}

private class NativeWorker(private val app: MatrixApplication) : Worker {
    private var engine: Engine? = null
    private var enginePort = DEFAULT_LISTEN_PORT

    private suspend fun prepare(relayOnly: Boolean): Engine {
        app.access.checkAccess()
        if (app.getSystemService(android.os.UserManager::class.java)?.isUserUnlocked != true) {
            throw StartupFailure("Unlock this Android user profile and try again.")
        }
        if (engineApiVersion() != 2u || networkApiVersion() != 1u) {
            throw StartupFailure("The SDK and native library versions differ. Rebuild the app.")
        }
        val root = app.noBackupFilesDir
        val data = File(root, "data")
        // Snapshot the preference once for this engine, including Matrix room selection.
        enginePort = app.getSharedPreferences("matrix-ui", android.content.Context.MODE_PRIVATE).listenPort()
        val handle = Engine(
            data.absolutePath,
            File(root, "downloads").absolutePath,
            enginePort.toUShort()
        )
        engine = handle
        // Engine construction holds the profile lease. Discard interrupted
        // plaintext imports only inside our dedicated staging directory.
        val staging = File(data, "outgoing")
        if (staging.exists()) {
            check(staging.canonicalFile == staging.absoluteFile && staging.isDirectory)
            checkNotNull(staging.listFiles()).forEach { check(it.isFile && it.delete()) }
        }
        try {
            app.access.checkAccess()
            handle.unlockAndroidIdentity(app, data)
            app.access.checkAccess()
        } catch (error: CancellationException) {
            throw error
        } catch (_: android.security.keystore.UserNotAuthenticatedException) {
            throw StartupFailure("Unlock your device and retry. Android Keystore requires authentication.")
        } catch (_: android.security.keystore.KeyPermanentlyInvalidatedException) {
            throw StartupFailure("Android invalidated the profile key. Keep app data for recovery.")
        } catch (_: EngineException.StorageUnavailable) {
            throw StartupFailure("The protected peer identity could not be opened. Check free space and keep app data for recovery.")
        } catch (error: ProfileStorageException) {
            val issue = when (error.problem) {
                ProfileProblem.MISSING_ENVELOPE -> "The encrypted profile key file is missing."
                ProfileProblem.MISSING_KEY -> "The original Android Keystore key is unavailable."
                ProfileProblem.INVALID_ENVELOPE -> "The encrypted profile key file is invalid."
            }
            throw StartupFailure("$issue Keep app data for recovery.")
        } catch (_: javax.crypto.AEADBadTagException) {
            throw StartupFailure("The profile key failed authentication. Keep app data for recovery.")
        } catch (error: android.system.ErrnoException) {
            throw StartupFailure("Android could not sync profile storage (errno ${error.errno}). Keep app data and retry.")
        } catch (error: java.io.IOException) {
            throw StartupFailure("Cannot read or save the profile (${error.javaClass.simpleName}). Check free space and keep app data.")
        } catch (error: Exception) {
            throw StartupFailure("Profile unlock failed (${error.javaClass.simpleName}). Keep app data for recovery.")
        }
        handle.configureRelayOnly(relayOnly)
        return handle
    }

    private suspend fun resume(handle: Engine): Status.Running {
        app.access.checkAccess()
        val snapshot = try {
            handle.resume()
        } catch (_: EngineException.StartFailed) {
            throw StartupFailure("Could not start P2P. Check the network and TCP/UDP port $enginePort. For Matrix, restore the saved session and check room authorization. Keep app data.")
        }
        check(snapshot.peerId.isNotBlank())
        return Status.Running(snapshot.peerId.takeLast(8), snapshot.relayServerEnabled, enginePort)
    }

    override suspend fun start(relayOnly: Boolean) = withContext(Dispatchers.IO) {
        resume(prepare(relayOnly))
    }

    override suspend fun connectMatrix(relayOnly: Boolean, login: MatrixAction.Connect): MatrixView = withContext(Dispatchers.IO) {
        val handle = prepare(relayOnly)
        try {
            AndroidTls.initialize(app)
        } catch (_: Exception) {
            throw StartupFailure("Android certificate verification could not start. Rebuild the APK with the matching SDK.")
        } catch (_: LinkageError) {
            throw StartupFailure("Android TLS support is missing. Rebuild both native libraries and the APK together.")
        }
        app.access.checkAccess()
        handle.matrixCommand(login)
    }

    override suspend fun selectMatrixRoom(action: MatrixAction): Pair<Status.Running, MatrixView> = withContext(Dispatchers.IO) {
        val handle = checkNotNull(engine)
        app.access.checkAccess()
        val selected = try {
            handle.matrixCommand(action)
        } catch (error: EngineException.MatrixRejected) {
            if (action is MatrixAction.RestoreRoom) throw RoomRestoreRejected()
            throw error
        }
        checkNotNull(selected.roomId)
        val running = resume(handle)
        running to handle.matrixCommand(MatrixAction.Snapshot)
    }

    override suspend fun matrixCommand(action: MatrixAction): MatrixView = withContext(Dispatchers.IO) {
        checkNotNull(engine).matrixCommand(action)
    }

    override suspend fun connections() = withContext(Dispatchers.IO) {
        checkNotNull(engine).network().use { it.snapshot().connections }
    }

    override suspend fun verifiedDownload(id: String) = withContext(Dispatchers.IO) {
        checkNotNull(engine).verifiedDownload(id)
    }

    override suspend fun inspect(request: Inspection): Inventory = withContext(Dispatchers.IO) {
        checkNotNull(engine).network().use { network ->
            when (request) {
                is Inspection.Local -> network.localPage(request)
                is Inspection.Control -> {
                    val id = request.item.id
                    val current = network.localTransfer(id)?.item()
                    val notice = if (current == null || current.total != request.item.total ||
                        current.phase != request.item.phase || !current.allows(request.operation)) {
                        "Transfer changed. Check its current status."
                    } else when (request.operation) {
                        LocalOperation.CANCEL -> if (network.cancel(id)) "Cancelled." else "No active download to cancel."
                        LocalOperation.STOP_SEEDING -> if (network.stopSeeding(id)) "Local seed removed." else "No local seed found."
                    }
                    network.localPage(request.page, notice)
                }
                is Inspection.Page -> {
                    if (request.refresh) network.refresh()
                    val state = network.snapshot()
                    val entries = network.catalogue(request.offset)
                    Inventory.Page(
                        state.connections, state.inventoryEntries, request.offset,
                        entries.map { it.transferId }, request.refresh,
                        entries.associate { it.transferId to "${documentName(it.filename)} · ${it.size} bytes" },
                        request.peerOffset,
                        request.peerOffset?.let { offset ->
                            network.connectedPeers(offset).map { peer ->
                                val route = network.peerState(peer)
                                Provider(peer, when {
                                    route.blocked -> "Blocked"
                                    !route.connected -> "Disconnected"
                                    route.relayed -> "Via relay"
                                    else -> "Direct"
                                }, route.blocked)
                            }
                        }.orEmpty(),
                        network.lastDiscoveryRouteCount()
                    )
                }
                is Inspection.Blocks -> Inventory.Blocks(request.offset, network.blockedPeers(request.offset))
                is Inspection.SetBlocked -> {
                    network.setBlocked(request.peer, request.blocked)
                    Inventory.Blocks(0u, network.blockedPeers(0u))
                }
                is Inspection.Detail -> network.offer(request)
                is Inspection.Action -> network.offer(request.selection, request)
            }
        }
    }

    private fun org.thematrix.engine.Network.localPage(page: Inspection.Local, notice: String? = null) =
        Inventory.Local(page, localTransfers(page.after).map { it.item() }, notice,
            page.recipientOffset?.let { remoteRecipients(it) }.orEmpty())

    private suspend fun org.thematrix.engine.Network.offer(
        selection: Inspection.Detail,
        request: Inspection.Action? = null
    ): Inventory {
        var notice: String? = null
        try {
            if (request != null) {
                val id = selection.id
                val current = seed(id)
                if (!request.matchesOffer(current.sha256, current.providers)) {
                    return detail(selection, "Offer changed. Review the current providers and digest.")
                }
                val row = localTransfer(id)?.item() ?: LocalItem(id, null, 0uL, 0uL, false)
                if (!row.allows(request.operation) ||
                    (request.operation == Operation.DOWNLOAD && peerState(checkNotNull(request.provider)).blocked)) {
                    return detail(selection, "Transfer changed. Review the current status.")
                }
                notice = when (request.operation) {
                    Operation.DISCOVER -> {
                        discover(id, request.digest)
                        "Discovery requested. Update status to see replies."
                    }
                    Operation.DOWNLOAD -> {
                        download(id, request.digest, checkNotNull(request.provider))
                        "Download requested. Update status to check progress."
                    }
                    Operation.CANCEL -> if (cancel(id)) "Cancelled." else "No active download to cancel."
                    Operation.STOP_SEEDING -> if (stopSeeding(id)) "Local seed removed." else "No local seed found."
                }
            }
            return detail(selection, notice)
        } catch (_: org.thematrix.engine.NetworkException.UnknownSeed) {
            val message = notice ?: "No unique current offer. Request a peer refresh from inventory and try again."
            return selection.localPage?.let { localPage(it, message) } ?: Inventory.Changed(message)
        }
    }

    private fun LocalTransfer.item() = LocalItem(transferId, phase, completed, total, seeding)

    private fun org.thematrix.engine.Network.detail(
        selection: Inspection.Detail,
        notice: String? = null
    ): Inventory.Detail {
        val id = selection.id
        val seed = seed(id)
        val local = localTransfer(id)?.item() ?: LocalItem(id, null, 0uL, 0uL, false)
        val page = selection.forProviderCount(seed.providers.size)
        val found = providers(id).toSet()
        val routes = seed.providers.asSequence().drop(page.providerOffset).take(PROVIDER_PAGE_SIZE).map { peer ->
            val state = peerState(peer)
            val route = when {
                state.blocked -> "Blocked"
                !state.connected -> "Disconnected"
                state.relayed -> "Via relay"
                else -> "Direct"
            }
            Provider(peer, route, state.blocked, peer in found)
        }.toList()
        return Inventory.Detail(
            page, seed.size, seed.providers.size, local, seed.sha256, routes, found.size, notice
        )
    }

    override suspend fun awaitMatrixExit() = withContext(Dispatchers.IO) {
        val handle = checkNotNull(engine)
        var status = handle.status()
        while (status.phase == EnginePhase.SUSPENDED) {
            status = handle.waitForChange(status.revision)
        }
    }

    override suspend fun awaitExit() = withContext(Dispatchers.IO) {
        val handle = checkNotNull(engine)
        var status = handle.status()
        while (status.phase == EnginePhase.RUNNING) {
            status = handle.waitForChange(status.revision)
        }
    }

    override suspend fun shutdown() = withContext(NonCancellable + Dispatchers.IO) {
        val handle = engine ?: return@withContext
        try {
            handle.shutdown()
        } finally {
            engine = null
            handle.close()
        }
    }
}
