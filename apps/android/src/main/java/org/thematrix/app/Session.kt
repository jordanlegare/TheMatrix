package org.thematrix.app

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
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
    suspend fun start(): Status.Running
    suspend fun awaitExit()
    suspend fun shutdown()
}

// Main-thread confined. One pending stop covers every tap and onStop during startup.
class Session(private val scope: CoroutineScope, private val worker: Worker) {
    private val current = MutableStateFlow<Status>(Status.Idle)
    val status = current.asStateFlow()
    private var stopSignal: CompletableDeferred<Unit>? = null

    fun start() {
        if (current.value != Status.Idle && current.value != Status.Failed) return
        val signal = CompletableDeferred<Unit>()
        stopSignal = signal
        current.value = Status.Starting
        scope.launch {
            var result: Status = Status.Idle
            try {
                val snapshot = worker.start()
                if (!signal.isCompleted) current.value = snapshot
                if (!signal.isCompleted) coroutineScope {
                    val exit = async { worker.awaitExit() }
                    try {
                        select<Unit> {
                            signal.onAwait { }
                            exit.onAwait { result = Status.Failed }
                        }
                    } finally {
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
