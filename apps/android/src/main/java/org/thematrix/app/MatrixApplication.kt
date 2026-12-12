package org.thematrix.app

import android.app.Application
import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext
import org.thematrix.engine.Engine
import org.thematrix.engine.LocalTransfer
import org.thematrix.sdk.unlockAndroidIdentity
import org.thematrix.engine.EnginePhase
import org.thematrix.engine.engineApiVersion
import org.thematrix.engine.networkApiVersion

class MatrixApplication : Application() {
    // Survives Activity replacement so no second worker can race cleanup.
    val session by lazy { Session(MainScope(), NativeWorker(this)) }
}

private class NativeWorker(private val app: Application) : Worker {
    private var engine: Engine? = null

    override suspend fun start(relayOnly: Boolean) = withContext(Dispatchers.IO) {
        check(engineApiVersion() == 2u && networkApiVersion() == 1u)
        val root = app.noBackupFilesDir
        val data = File(root, "data")
        val handle = Engine(
            data.absolutePath,
            File(root, "downloads").absolutePath,
            4001u.toUShort()
        )
        engine = handle
        handle.unlockAndroidIdentity(app, data)
        handle.configureRelayOnly(relayOnly)
        val snapshot = handle.resume()
        check(snapshot.peerId.isNotBlank())
        Status.Running(snapshot.peerId.takeLast(8), snapshot.relayServerEnabled)
    }

    override suspend fun inspect(request: Inspection): Inventory = withContext(Dispatchers.IO) {
        checkNotNull(engine).network().use { network ->
            when (request) {
                is Inspection.Local -> Inventory.Local(request, network.localTransfers(request.after).map { it.item() })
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
                    Inventory.Local(request.page, network.localTransfers(request.page.after).map { it.item() }, notice)
                }
                is Inspection.Page -> {
                    if (request.refresh) network.refresh()
                    val state = network.snapshot()
                    Inventory.Page(
                        state.connections, state.inventoryEntries, request.offset,
                        network.transferIds(request.offset), request.refresh
                    )
                }
                is Inspection.Blocks -> Inventory.Blocks(request.offset, network.blockedPeers(request.offset))
                is Inspection.SetBlocked -> {
                    network.setBlocked(request.peer, request.blocked)
                    Inventory.Blocks(0u, network.blockedPeers(0u))
                }
                is Inspection.Detail -> network.detail(request)
                is Inspection.Action -> {
                    val id = request.selection.id
                    val current = network.seed(id)
                    request.validate(current.sha256, current.providers)
                    val notice = when (request.operation) {
                        Operation.DISCOVER -> {
                            network.discover(id, request.digest)
                            "Discovery requested. Update status to see replies."
                        }
                        Operation.DOWNLOAD -> {
                            network.download(id, request.digest, checkNotNull(request.provider))
                            "Download requested. Update status to check progress."
                        }
                        Operation.CANCEL -> if (network.cancel(id)) "Cancelled." else "No active download to cancel."
                        Operation.STOP_SEEDING -> if (network.stopSeeding(id)) "Local seed removed." else "No local seed found."
                    }
                    // A completed command can remove the last inventory entry.
                    try {
                        network.detail(request.selection, notice)
                    } catch (_: org.thematrix.engine.NetworkException.UnknownSeed) {
                        Inventory.Changed(notice)
                    }
                }
            }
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
        val routes = seed.providers.take(8).map { peer ->
            val state = peerState(peer)
            val route = when {
                state.blocked -> "Blocked"
                !state.connected -> "Disconnected"
                state.relayed -> "Via relay"
                else -> "Direct"
            }
            Provider(peer, route, state.blocked)
        }
        return Inventory.Detail(
            selection, seed.size, seed.providers.size, local, seed.sha256, routes, providers(id).size, notice
        )
    }

    override suspend fun awaitExit() {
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
