package org.thematrix.app

import android.app.Application
import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext
import org.thematrix.engine.Engine
import org.thematrix.engine.EnginePhase
import org.thematrix.engine.engineApiVersion
import org.thematrix.engine.networkApiVersion

class MatrixApplication : Application() {
    // Survives Activity replacement so no second worker can race cleanup.
    val session by lazy { Session(MainScope(), NativeWorker(this)) }
}

private class NativeWorker(private val app: Application) : Worker {
    private var engine: Engine? = null

    override suspend fun start() = withContext(Dispatchers.IO) {
        check(engineApiVersion() == 2u && networkApiVersion() == 1u)
        val root = app.noBackupFilesDir
        val handle = Engine(
            File(root, "data").absolutePath,
            File(root, "downloads").absolutePath,
            4001u.toUShort()
        )
        engine = handle
        val snapshot = handle.resume()
        check(snapshot.peerId.isNotBlank())
        Status.Running(snapshot.peerId.takeLast(8), snapshot.relayServerEnabled)
    }

    override suspend fun inspect(request: Inspection): Inventory = withContext(Dispatchers.IO) {
        checkNotNull(engine).network().use { network ->
            when (request) {
                is Inspection.Page -> {
                    if (request.refresh) network.refresh()
                    val state = network.snapshot()
                    Inventory.Page(
                        state.connections, state.inventoryEntries, request.offset,
                        network.transferIds(request.offset), request.refresh
                    )
                }
                is Inspection.Detail -> {
                    // Resolve on demand. Missing or ambiguous IDs must fail closed.
                    val seed = network.seed(request.id)
                    val progress = network.progress(request.id)
                    Inventory.Detail(
                        request, seed.size, seed.providers.size, network.seeding(request.id),
                        progress?.let { progressLabel(it.completed, it.total, it.complete, it.failed) }
                            ?: "No retained download status"
                    )
                }
            }
        }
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
