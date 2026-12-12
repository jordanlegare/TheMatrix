package org.thematrix.app

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.test.runTest

import org.junit.Assert.assertEquals
import org.junit.Test
import org.thematrix.engine.LocalPhase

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
        val requests = mutableListOf<Inspection>()
        var response: suspend () -> Inventory = { Inventory.Unavailable }
        override suspend fun inspect(request: Inspection): Inventory {
            requests += request
            return response()
        }

        val routing = mutableListOf<Boolean>()
        var starts = 0
        var stops = 0
        val ready = CompletableDeferred<Status.Running>()
        val exited = CompletableDeferred<Unit>()
        val closed = CompletableDeferred<Unit>()

        override suspend fun start(relayOnly: Boolean): Status.Running {
            routing += relayOnly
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

    @Test
    fun stopCancelsSinglePendingReadBeforeShutdown() = runTest {
        val worker = ControlledWorker()
        worker.ready.complete(Status.Running("12345678", false))
        worker.closed.complete(Unit)
        var stopsAtCancellation: Int? = null
        worker.response = {
            try {
                kotlinx.coroutines.awaitCancellation()
            } finally {
                stopsAtCancellation = worker.stops
            }
        }
        val session = Session(this, worker)
        session.start()
        testScheduler.advanceUntilIdle()
        session.inspect(Inspection.Page(refresh = true))
        testScheduler.advanceUntilIdle()
        assertEquals(listOf(Inspection.Page()), worker.requests)
        session.stop()
        testScheduler.advanceUntilIdle()
        assertEquals(0, stopsAtCancellation)
        assertEquals(1, worker.stops)
        assertEquals(Status.Idle, session.status.value)
    }

    @Test
    fun staleSelectionIsRedactedAndReloadRecovers() = runTest {
        val worker = ControlledWorker()
        worker.ready.complete(Status.Running("12345678", false))
        worker.closed.complete(Unit)
        val page = Inventory.Page(2uL, 65uL, 0u, List(64) { "transfer-$it" }, false)
        worker.response = { page }
        val session = Session(this, worker)
        session.start()
        testScheduler.advanceUntilIdle()
        assertEquals(page, session.inventory.value)
        assertEquals(64u, page.next)
        assertEquals(0u, page.previous)
        val last = page.copy(offset = 64u, ids = listOf("last"))
        assertEquals(null, last.next)
        assertEquals(0u, last.previous)
        worker.response = { error("private transfer details") }
        session.inspect(Inspection.Detail(page.ids.first(), 0u))
        testScheduler.advanceUntilIdle()
        assertEquals(Inventory.Unavailable, session.inventory.value)
        worker.response = { last }
        session.inspect(Inspection.Page(64u))
        testScheduler.advanceUntilIdle()
        assertEquals(last, session.inventory.value)
        session.stop()
        testScheduler.advanceUntilIdle()
        assertEquals(Inventory.Loading, session.inventory.value)
    }

    @Test
    fun byteCountAloneCannotConfirmCompletion() {
        val row = LocalItem("id", LocalPhase.TRANSFERRING, 8uL, 8uL, false)
        assertEquals("Downloading · 8 of 8 bytes", row.label())
        assertEquals("Complete · 8 of 8 bytes", row.copy(phase = LocalPhase.COMPLETE).label())
        assertEquals("Cancelled · 8 of 8 bytes", row.copy(phase = LocalPhase.CANCELLED).label())
        assertEquals(false, row.canDownload)
        assertEquals(true, row.copy(phase = LocalPhase.AVAILABLE).canDownload)
        assertEquals(false, row.copy(phase = LocalPhase.AVAILABLE, seeding = true).canDownload)
    }

    @Test
    fun localControlsRequireCurrentPageAndApplicableAction() = runTest {
        val worker = ControlledWorker()
        worker.ready.complete(Status.Running("12345678", false))
        worker.closed.complete(Unit)
        val page = Inspection.Local()
        val seed = LocalItem("seed", null, 0uL, 0uL, true)
        val done = LocalItem("done", LocalPhase.COMPLETE, 8uL, 8uL, false)
        val rows = List(62) { seed.copy(id = "a$it") } + listOf(done, seed)
        val local = Inventory.Local(page, rows)
        assertEquals(Inspection.Local("seed"), local.next)
        assertEquals(null, local.copy(items = listOf(seed)).next)
        val session = Session(this, worker)
        session.start()
        testScheduler.advanceUntilIdle()
        worker.response = { local }
        session.inspect(page)
        testScheduler.advanceUntilIdle()
        val stop = Inspection.Control(page, seed, LocalOperation.STOP_SEEDING)
        session.inspect(stop.copy(page = Inspection.Local("older")))
        session.inspect(stop.copy(item = seed.copy(id = "withdrawn")))
        session.inspect(Inspection.Control(page, done, LocalOperation.CANCEL))
        session.inspect(stop)
        session.inspect(stop)
        testScheduler.advanceUntilIdle()
        session.stop()
        testScheduler.advanceUntilIdle()
        session.inspect(stop)
        testScheduler.advanceUntilIdle()
        assertEquals(listOf(Inspection.Page(), page, stop), worker.requests)
    }

    @Test
    fun relayModeIsFixedForEachRun() = runTest {
        val worker = ControlledWorker()
        worker.ready.complete(Status.Running("12345678", false))
        worker.closed.complete(Unit)
        val session = Session(this, worker)
        session.start(true)
        session.start(false)
        testScheduler.advanceUntilIdle()
        session.stop()
        testScheduler.advanceUntilIdle()
        session.start()
        testScheduler.advanceUntilIdle()
        assertEquals(listOf(true, false), worker.routing)
        session.stop()
        testScheduler.advanceUntilIdle()
    }

    @Test
    fun staleDigestAndWithdrawnProviderRejectDownload() {
        val action = Inspection.Action(Inspection.Detail("id", 0u), "digest", Operation.DOWNLOAD, "peer")
        action.validate("digest", listOf("peer"))
        org.junit.Assert.assertTrue(runCatching { action.validate("new", listOf("peer")) }.isFailure)
        org.junit.Assert.assertTrue(runCatching { action.validate("digest", listOf("other")) }.isFailure)
    }

    @Test
    fun duplicateAndStaleActionsNeverReachWorker() = runTest {
        val worker = ControlledWorker()
        worker.ready.complete(Status.Running("12345678", false))
        worker.closed.complete(Unit)
        val selected = Inspection.Detail("id", 0u)
        worker.response = {
            Inventory.Detail(selected, 100uL, 1,
                LocalItem("id", LocalPhase.TRANSFERRING, 0uL, 100uL, false), "digest",
                listOf(Provider("peer", "Direct", false)), 1)
        }
        val session = Session(this, worker)
        session.start()
        testScheduler.advanceUntilIdle()
        val action = Inspection.Action(selected, "digest", Operation.CANCEL)
        session.inspect(action.copy(digest = "old"))
        session.inspect(Inspection.SetBlocked("other", true))
        session.inspect(action)
        session.inspect(action)
        testScheduler.advanceUntilIdle()
        assertEquals(listOf(Inspection.Page(), action), worker.requests)
        worker.response = { Inventory.Blocks(0u, listOf("peer")) }
        session.inspect(Inspection.SetBlocked("peer", true))
        testScheduler.advanceUntilIdle()
        session.inspect(Inspection.SetBlocked("other", false))
        session.inspect(Inspection.SetBlocked("peer", false))
        testScheduler.advanceUntilIdle()
        assertEquals(Inspection.SetBlocked("peer", false), worker.requests.last())
        assertEquals(4, worker.requests.size)
        session.stop()
        testScheduler.advanceUntilIdle()
    }
}
