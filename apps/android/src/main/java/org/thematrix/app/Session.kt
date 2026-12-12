package org.thematrix.app

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

sealed interface Status {
    data object Idle : Status
    data object Starting : Status
    data class Running(val peerSuffix: String, val servingRelay: Boolean) : Status
    data object Stopping : Status
    data object Failed : Status
    data object ShutdownFailed : Status
}

interface Worker {
    suspend fun start(relayOnly: Boolean): Status.Running
    suspend fun inspect(request: Inspection): Inventory
    suspend fun awaitExit()
    suspend fun shutdown()
}

// Main-thread confined. One pending stop covers every tap and onStop during startup.
class Session(private val scope: CoroutineScope, private val worker: Worker) {
    private val current = MutableStateFlow<Status>(Status.Idle)
    val status = current.asStateFlow()
    private var stopSignal: CompletableDeferred<Unit>? = null

    private val view = MutableStateFlow<Inventory>(Inventory.Loading)
    val inventory = view.asStateFlow()
    private var runningScope: CoroutineScope? = null
    private var read: Job? = null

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
                state is Inventory.Detail && state.providers.any { it.id == request.peer && !it.blocked }
            } else {
                state is Inventory.Blocks && request.peer in state.peers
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

    fun start(relayOnly: Boolean = false) {
        if (current.value != Status.Idle && current.value != Status.Failed) return
        val signal = CompletableDeferred<Unit>()
        stopSignal = signal
        current.value = Status.Starting
        scope.launch {
            var result: Status = Status.Idle
            try {
                val snapshot = worker.start(relayOnly)
                if (!signal.isCompleted) current.value = snapshot
                if (!signal.isCompleted) coroutineScope {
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
                        read?.cancel()
                        read = null
                        exit.cancel()
                    }
                }
            } catch (error: CancellationException) {
                throw error
            } catch (_: Exception) {
                result = Status.Failed
            } catch (_: LinkageError) {
                result = Status.Failed
            } finally {
                current.value = Status.Stopping
                view.value = Inventory.Loading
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

    fun stop() {
        val signal = stopSignal ?: return
        current.value = Status.Stopping
        signal.complete(Unit)
    }
}
