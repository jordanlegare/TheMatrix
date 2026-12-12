package org.thematrix.app

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.test.runTest

import org.junit.Assert.assertEquals
import org.junit.Test

@OptIn(kotlinx.coroutines.ExperimentalCoroutinesApi::class)
class SessionTest {
    @Test
    fun workerDeathClearsRunningStatus() = runTest {
        val worker = ControlledWorker()
        worker.ready.complete(Status.Running("12345678", false))
        worker.closed.complete(Unit)
        val session = Session(this, worker)
        session.start()
        testScheduler.advanceUntilIdle()
        worker.exited.complete(Unit)
        testScheduler.advanceUntilIdle()
        assertEquals(Status.Failed, session.status.value)
        assertEquals(1, worker.stops)
    }

    private class ControlledWorker : Worker {
        var starts = 0
        var stops = 0
        val ready = CompletableDeferred<Status.Running>()
        val exited = CompletableDeferred<Unit>()
        val closed = CompletableDeferred<Unit>()

        override suspend fun start(): Status.Running {
            starts++
            return ready.await()
        }

        override suspend fun awaitExit() = exited.await()

        override suspend fun shutdown() {
            stops++
            closed.await()
        }
    }

    @Test
    fun stopDuringStartWaitsForCleanupBeforeReuse() = runTest {
        val worker = ControlledWorker()
        val session = Session(this, worker)
        session.start()
        session.start()
        testScheduler.advanceUntilIdle()
        session.stop()
        session.stop()
        worker.ready.complete(Status.Running("12345678", false))
        testScheduler.advanceUntilIdle()
        session.start()
        assertEquals(Status.Stopping, session.status.value)
        assertEquals(1, worker.starts)
        assertEquals(1, worker.stops)
        worker.closed.complete(Unit)
        testScheduler.advanceUntilIdle()
        assertEquals(Status.Idle, session.status.value)
        session.start()
        testScheduler.advanceUntilIdle()
        assertEquals(Status.Running("12345678", false), session.status.value)
        session.stop()
        testScheduler.advanceUntilIdle()
        assertEquals(2, worker.stops)
    }

    @Test
    fun startupFailureClosesHandleAndRedactsCause() = runTest {
        val worker = ControlledWorker()
        worker.ready.completeExceptionally(IllegalStateException("private path"))
        worker.closed.complete(Unit)
        val session = Session(this, worker)
        session.start()
        testScheduler.advanceUntilIdle()
        assertEquals(Status.Failed, session.status.value)
        assertEquals(1, worker.stops)
    }

    @Test
    fun uncertainShutdownBlocksAnotherStart() = runTest {
        val worker = ControlledWorker()
        worker.ready.complete(Status.Running("12345678", false))
        worker.closed.completeExceptionally(IllegalStateException())
        val session = Session(this, worker)
        session.start()
        testScheduler.advanceUntilIdle()
        session.stop()
        testScheduler.advanceUntilIdle()
        session.start()
        assertEquals(Status.ShutdownFailed, session.status.value)
        assertEquals(1, worker.starts)
    }
}
