package org.thematrix.app

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.yield
import org.junit.Assert.assertEquals
import org.junit.Test

class SessionTest {
    private class ControlledWorker : Worker {
        var starts = 0
        var stops = 0
        val ready = CompletableDeferred<Status.Running>()
        val closed = CompletableDeferred<Unit>()

        override suspend fun start(): Status.Running {
            starts++
            return ready.await()
        }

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
        yield()
        session.stop()
        session.stop()
        worker.ready.complete(Status.Running("12345678", false))
        yield()
        session.start()
        assertEquals(Status.Stopping, session.status.value)
        assertEquals(1, worker.starts)
        assertEquals(1, worker.stops)
        worker.closed.complete(Unit)
        yield()
        assertEquals(Status.Idle, session.status.value)
        session.start()
        yield()
        assertEquals(Status.Running("12345678", false), session.status.value)
        session.stop()
        yield()
        assertEquals(2, worker.stops)
    }

    @Test
    fun startupFailureClosesHandleAndRedactsCause() = runTest {
        val worker = ControlledWorker()
        worker.ready.completeExceptionally(IllegalStateException("private path"))
        worker.closed.complete(Unit)
        val session = Session(this, worker)
        session.start()
        yield()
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
        yield()
        session.stop()
        yield()
        session.start()
        assertEquals(Status.ShutdownFailed, session.status.value)
        assertEquals(1, worker.starts)
    }
}
