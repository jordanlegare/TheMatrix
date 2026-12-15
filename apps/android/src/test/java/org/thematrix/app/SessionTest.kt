package org.thematrix.app

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.test.runTest

import org.junit.Assert.assertEquals
import org.junit.Test
import org.thematrix.engine.LocalPhase
import org.thematrix.engine.MatrixAction
import org.thematrix.engine.MatrixRoom
import org.thematrix.engine.MatrixView

@OptIn(kotlinx.coroutines.ExperimentalCoroutinesApi::class)
class SessionTest {
    @Test
    fun listenPortRejectsInvalidValuesBeforeUnsignedConversion() {
        assertEquals(4001, DEFAULT_LISTEN_PORT)
        for (port in listOf(1024, 4001, 65535)) {
            assertEquals(port, parseListenPort(port.toString()))
        }
        for (input in listOf("", "0", "1023", "-1", "+4001", " 4001", "4.1", "abc", "65536", "4294967296")) {
            assertEquals(null, parseListenPort(input))
        }
    }

    @Test
    fun foregroundGrantCannotReconnectTwiceOrAfterLeaving() {
        val grant = ForegroundGrant()
        grant.enter()
        assertEquals(false, grant.authorized)
        assertEquals(false, grant.consumeRestore())
        grant.leave()
        assertEquals(false, grant.allow(true))
        grant.enter()
        assertEquals(true, grant.allow(true))
        assertEquals(true, grant.consumeRestore())
        grant.enter() // Activity recreated
        grant.allow(true)
        assertEquals(false, grant.consumeRestore())
        grant.leave()
        assertEquals(false, grant.authorized)
        grant.enter()
        grant.allow(false)
        assertEquals(false, grant.consumeRestore())
    }

    @Test
    fun restoreRequiresAValidAccountScopedHintAndUsesNoPassword() = runTest {
        val hint = roomHint("@alice:example.org", "!room:example.org")
        assertEquals("adda2e559320e9c930067f20d9eefbbfd3734cbf86ea5696bb7e1e30738b7e04", hint)
        val server = "https://matrix.example.org"
        val saved = LastConnection(true, server, hint)
        val worker = ControlledWorker()
        worker.closed.complete(Unit)
        val records = mutableListOf<LastConnection?>()
        val session = Session(this, worker) { records += it }
        session.restore(saved.copy(hint = null))
        session.restore(saved.copy(server = "http://example.org"))
        session.restore(saved.copy(server = null))
        assertEquals(Status.Idle, session.status.value)
        session.restore(saved)
        testScheduler.runCurrent()
        assertEquals(MatrixAction.Connect(server, "", "", true), worker.login)
        assertEquals(listOf(MatrixAction.RestoreRoom(hint)), worker.selected)
        assertEquals(Status.Running("12345678", false), session.status.value)
        assertEquals(listOf(saved), records)
        session.matrixCommand(MatrixAction.RelayOnly(false))
        testScheduler.runCurrent()
        assertEquals(saved.copy(relayOnly = false), records.last())
        session.quitRoom("!room:example.org")
        testScheduler.advanceUntilIdle()
        assertEquals(null, records.last())
    }

    @Test
    fun failedRestorePreservesSuccessfulRecordAndDoesNotFallBackToOffline() = runTest {
        val worker = ControlledWorker()
        worker.closed.complete(Unit)
        worker.rejectLogin = true
        val saved = LastConnection(true, "https://matrix.example.org", "a".repeat(64))
        var record: LastConnection? = saved
        val session = Session(this, worker) { record = it }
        session.restore(saved)
        testScheduler.advanceUntilIdle()
        assertEquals(Status.Failed, session.status.value)
        assertEquals(saved, record)
        assertEquals(0, worker.starts)
        assertEquals(emptyList<MatrixAction>(), worker.selected)
    }

    @Test
    fun offlineRestoreKeepsRoutingAndNeverEnablesRelayService() = runTest {
        val worker = ControlledWorker()
        worker.ready.complete(Status.Running("12345678", false))
        worker.closed.complete(Unit)
        val session = Session(this, worker)
        session.restore(LastConnection(true, null, null))
        testScheduler.runCurrent()
        assertEquals(listOf(true), worker.routing)
        assertEquals(null, worker.login)
        assertEquals(Status.Running("12345678", false), session.status.value)
        session.stop()
        testScheduler.advanceUntilIdle()
    }

    @Test
    fun interruptedRoomWaitsForShutdownAndResumesWithoutJoining() = runTest {
        val worker = ControlledWorker()
        val saved = LastConnection(true, "https://matrix.example.org",
            roomHint("@alice:example.org", "!room:example.org"))
        val session = Session(this, worker)
        session.restore(saved)
        testScheduler.runCurrent()
        session.background()
        testScheduler.runCurrent()
        assertEquals(Status.Stopping, session.status.value)
        session.resumeInterruptedRoom()
        assertEquals(1, worker.selected.size)
        worker.closed.complete(Unit)
        testScheduler.runCurrent()
        assertEquals(true, session.canResumeRoom)
        session.resumeInterruptedRoom()
        session.resumeInterruptedRoom()
        testScheduler.runCurrent()
        assertEquals(Status.Running("12345678", false), session.status.value)
        assertEquals(false, session.canResumeRoom)
        assertEquals(List(2) { MatrixAction.RestoreRoom(checkNotNull(saved.hint)) }, worker.selected)
        assertEquals(emptyList<MatrixAction>(), worker.commands)
        session.stop()
        testScheduler.advanceUntilIdle()
        assertEquals(false, session.canResumeRoom)
    }

    @Test
    fun rejectedRoomRestoreKeepsSessionForExplicitRetry() = runTest {
        val worker = ControlledWorker()
        worker.closed.complete(Unit)
        val id = "!room:example.org"
        val hint = roomHint("@alice:example.org", id)
        worker.connected = worker.connected.copy(rooms = listOf(MatrixRoom(id, false)), roomsTotal = 1uL)
        worker.rejectRestore = true
        val session = Session(this, worker)
        session.restore(LastConnection(false, "https://matrix.example.org", hint))
        testScheduler.advanceUntilIdle()
        assertEquals(Status.RoomPicker, session.status.value)
        assertEquals(0, worker.stops)
        assertEquals(listOf(MatrixAction.RestoreRoom(hint)), worker.selected)
        assertEquals(true, session.matrixError.value?.contains("verify"))
        worker.rejectRestore = false
        session.selectRoom(MatrixAction.JoinRoom(id))
        testScheduler.runCurrent()
        assertEquals(List(2) { MatrixAction.RestoreRoom(hint) }, worker.selected)
        assertEquals(Status.Running("12345678", false), session.status.value)
        assertEquals(null, session.matrixError.value)
        session.stop()
        testScheduler.advanceUntilIdle()
    }

    @Test
    fun existingInvitationStillRequiresExplicitJoinAfterFailedRestore() = runTest {
        val worker = ControlledWorker()
        worker.closed.complete(Unit)
        val id = "!room:example.org"
        worker.connected = worker.connected.copy(rooms = listOf(MatrixRoom(id, true)), roomsTotal = 1uL)
        worker.rejectRestore = true
        val session = Session(this, worker)
        session.restore(LastConnection(false, "https://matrix.example.org", "a".repeat(64)))
        testScheduler.advanceUntilIdle()
        assertEquals(Status.RoomPicker, session.status.value)
        assertEquals(1, worker.selected.size)
        session.selectRoom(MatrixAction.JoinRoom(id))
        testScheduler.runCurrent()
        assertEquals(MatrixAction.JoinRoom(id), worker.selected.last())
        session.stop()
        testScheduler.advanceUntilIdle()
    }

    @Test
    fun pickerReturnKeepsSessionButAbandonedPickerStopsWorker() = runTest {
        val worker = ControlledWorker()
        worker.ready.complete(Status.Running("12345678", false))
        worker.closed.complete(Unit)
        val session = Session(this, worker)
        session.start()
        testScheduler.runCurrent()
        session.beginPicker()
        session.background()
        testScheduler.advanceTimeBy(119_000)
        session.finishPicker()
        testScheduler.advanceTimeBy(2_000)
        assertEquals(Status.Running("12345678", false), session.status.value)
        session.beginPicker()
        session.background()
        testScheduler.advanceUntilIdle()
        assertEquals(Status.Idle, session.status.value)
        assertEquals(1, worker.stops)
    }

    @Test
    fun providerMetadataCannotEscapeStagingOrHideTheExtension() {
        for (name in listOf(null, "", ".", "..", "a/b", "a\\b", "a:b", "a\nb",
            "a\u202Etxt", "é".repeat(121))) {
            assertEquals("shared-file.bin", documentName(name))
        }
        assertEquals("résumé.pdf", documentName(" résumé.pdf "))
    }

    @Test
    fun documentCopyHandlesBoundariesWithoutWritingBeyondLimit() = runTest {
        for (size in listOf(0, 1, 65536, 65537, 1572864)) {
            val data = ByteArray(size) { it.toByte() }
            val out = java.io.ByteArrayOutputStream()
            assertEquals(size.toLong(), copyDocument(data.inputStream(), out, size.toLong()))
            org.junit.Assert.assertArrayEquals(data, out.toByteArray())
        }
        val out = java.io.ByteArrayOutputStream()
        try {
            copyDocument(ByteArray(65537).inputStream(), out, 65536)
            org.junit.Assert.fail("Oversize input accepted")
        } catch (_: IllegalArgumentException) {
            assertEquals(65536, out.size())
        }
    }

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

    @Test
    fun onlineRequiresExplicitRoomAndNeverStartsOffline() = runTest {
        val worker = ControlledWorker()
        worker.closed.complete(Unit)
        val session = Session(this, worker)
        session.startOnline(false, MatrixAction.Connect("https://matrix.example.org", "alice", "test", false))
        testScheduler.advanceUntilIdle()
        assertEquals(Status.RoomPicker, session.status.value)
        assertEquals(0, worker.starts)
        assertEquals(emptyList<MatrixAction>(), worker.selected)
        session.selectRoom(MatrixAction.CreateRoom)
        session.selectRoom(MatrixAction.JoinRoom("!other:example.org"))
        testScheduler.advanceUntilIdle()
        assertEquals(listOf(MatrixAction.CreateRoom), worker.selected)
        assertEquals(Status.Running("12345678", false), session.status.value)
        assertEquals("!room:example.org", session.matrixView.value?.roomId)
        session.stop()
        testScheduler.advanceUntilIdle()
        assertEquals(Status.Idle, session.status.value)
        assertEquals(null, session.matrixView.value)
    }

    @Test
    fun onlyConfirmedQuitOfTheCurrentRoomChangesMembership() = runTest {
        for (quit in listOf(false, true)) {
            val worker = ControlledWorker()
            worker.closed.complete(Unit)
            val session = Session(this, worker)
            session.startOnline(false, MatrixAction.Connect("https://matrix.example.org", "", "", true))
            testScheduler.advanceUntilIdle()
            session.selectRoom(MatrixAction.CreateRoom)
            testScheduler.advanceUntilIdle()
            session.quitRoom("!other:example.org")
            assertEquals(Status.Running("12345678", false), session.status.value)
            if (quit) session.quitRoom("!room:example.org")
            session.background()
            testScheduler.advanceUntilIdle()
            val expected = if (quit) listOf(MatrixAction.QuitRoom("!room:example.org")) else emptyList()
            assertEquals(expected, worker.commands)
            assertEquals(1, worker.stops)
            assertEquals(Status.Idle, session.status.value)
        }
    }

    @Test
    fun explicitDetachKeepsWorkerAndRejectsSubsequentChat() = runTest {
        val worker = ControlledWorker()
        worker.closed.complete(Unit)
        val session = Session(this, worker)
        session.startOnline(false, MatrixAction.Connect("https://matrix.example.org", "", "", true))
        testScheduler.advanceUntilIdle()
        session.selectRoom(MatrixAction.CreateRoom)
        testScheduler.advanceUntilIdle()
        session.matrixCommand(MatrixAction.GoOffline)
        testScheduler.advanceUntilIdle()
        assertEquals(null, session.matrixView.value)
        assertEquals(Status.Running("12345678", false), session.status.value)
        assertEquals(0, worker.stops)
        session.matrixCommand(MatrixAction.Send("must not send"))
        testScheduler.advanceUntilIdle()
        session.matrixCommand(MatrixAction.RelayOnly(true))
        testScheduler.advanceUntilIdle()
        assertEquals(listOf(MatrixAction.GoOffline, MatrixAction.RelayOnly(true)), worker.commands)
        for (enabled in listOf(true, false)) {
            session.matrixCommand(MatrixAction.RelayServer(enabled))
            testScheduler.advanceUntilIdle()
            assertEquals(Status.Running("12345678", enabled), session.status.value)
            assertEquals(MatrixAction.RelayServer(enabled), worker.commands.last())
            assertEquals(null, session.matrixView.value)
        }
        session.stop()
        testScheduler.advanceUntilIdle()
        assertEquals(1, worker.stops)
    }

    @Test
    fun stopInRoomPickerDoesNotStartNetwork() = runTest {
        val worker = ControlledWorker()
        worker.closed.complete(Unit)
        val session = Session(this, worker)
        session.startOnline(false, MatrixAction.Connect("https://matrix.example.org", "", "", true))
        testScheduler.advanceUntilIdle()
        session.stop()
        testScheduler.advanceUntilIdle()
        assertEquals(Status.Idle, session.status.value)
        assertEquals(0, worker.starts)
        assertEquals(emptyList<MatrixAction>(), worker.selected)
    }

    @Test
    fun startupErrorsDoNotExposeRawMessages() {
        val error = IllegalStateException("private password and /data/user/token")
        assertEquals("Matrix sign-in failed. Check the HTTPS address or restore an existing session.",
            startupGuidance(error, online = true, choosingRoom = false))
        assertEquals("Unlock the device.",
            startupGuidance(StartupFailure("Unlock the device."), online = true, choosingRoom = false))
    }

    @Test
    fun failedMatrixAuthenticationNeverStartsOffline() = runTest {
        val worker = ControlledWorker()
        worker.rejectLogin = true
        worker.closed.complete(Unit)
        val session = Session(this, worker)
        session.startOnline(false, MatrixAction.Connect("https://matrix.example.org", "alice", "test", false))
        testScheduler.advanceUntilIdle()
        assertEquals(Status.Failed, session.status.value)
        assertEquals(0, worker.starts)
        assertEquals(1, worker.stops)
        assertEquals(null, session.matrixView.value)
    }

    @Test
    fun exportRequiresVisibleCompleteReceiptAndMatchingDetail() {
        val item = LocalItem("example", LocalPhase.COMPLETE, 45uL, 45uL, true)
        val detail = Inventory.Detail(Inspection.Detail(item.id, 0u), item.total, 0, item, "abcd", emptyList(), 0)
        assertEquals(true, detail.canExport(item))
        assertEquals(false, detail.copy(selection = Inspection.Detail("other", 0u)).canExport(item))
        val local = Inventory.Local(Inspection.Local(), listOf(item))
        assertEquals(true, local.canExport(item))
        assertEquals(false, local.copy(page = Inspection.Local(filter = TransferFilter.ACTIVE)).canExport(item))
        val partial = item.copy(completed = 44uL)
        assertEquals(false, detail.copy(local = partial).canExport(partial))
        assertEquals(false, Inventory.Loading.canExport(item))
    }

    @Test
    fun loginHintsExcludeSecretsAndRoomHintsAreAccountScoped() {
        assertEquals(true, safeServer("https://matrix.example.org:8448"))
        for (url in listOf("http://example.org", "https://user:secret@example.org",
            "https://example.org/?token=secret", "https://example.org/#secret")) {
            assertEquals(false, safeServer(url))
        }
        org.junit.Assert.assertNotEquals(roomHint("a", "room"), roomHint("b", "room"))
    }

    @Test
    fun timelineRefreshDoesNotReplaceTheRoomOrSettings() = runTest {
        val worker = ControlledWorker()
        worker.closed.complete(Unit)
        val session = Session(this, worker)
        session.startOnline(false, MatrixAction.Connect("https://matrix.example.org", "alice", "test", false))
        testScheduler.runCurrent()
        session.selectRoom(MatrixAction.CreateRoom)
        testScheduler.runCurrent()
        val initial = checkNotNull(session.matrixView.value)
        val message = org.thematrix.engine.MatrixMessage("event", "bob", "hello", false)
        worker.timeline = initial.copy(timeline = listOf(message), autoDownload = true)
        session.refreshChat()
        assertEquals(initial.copy(timeline = listOf(message)), session.matrixView.value)
        worker.timeline = initial.copy(roomId = "!other:example.org")
        session.refreshChat()
        assertEquals(listOf(message), session.matrixView.value?.timeline)
        session.stop()
        testScheduler.advanceUntilIdle()
    }

    private class ControlledWorker : Worker {
        var timeline: MatrixView? = null
        val selected = mutableListOf<MatrixAction>()
        val commands = mutableListOf<MatrixAction>()
        override suspend fun matrixCommand(action: MatrixAction): MatrixView {
            commands += action
            if (action == MatrixAction.RefreshTimeline) return checkNotNull(timeline)
            if (action is MatrixAction.RelayOnly && MatrixAction.GoOffline !in commands) {
                return connected.copy(roomId = "!room:example.org")
            }
            return connected.copy(userId = "", notice = "Offline")
        }

        var login: MatrixAction.Connect? = null
        var rejectLogin = false
        var rejectRestore = false
        var connected = MatrixView("@alice:example.org", null, emptyList(), 0uL,
            emptyList(), 0uL, emptyList(), false, false, "", null)

        override suspend fun connectMatrix(relayOnly: Boolean, login: MatrixAction.Connect): MatrixView {
            this.login = login
            check(!rejectLogin)
            return connected
        }

        override suspend fun selectMatrixRoom(action: MatrixAction): Pair<Status.Running, MatrixView> {
            selected += action
            if (rejectRestore && action is MatrixAction.RestoreRoom) throw RoomRestoreRejected()
            return Status.Running("12345678", false) to connected.copy(roomId = "!room:example.org", snapshotAvailable = true)
        }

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
        session.filterTransfers(TransferFilter.ACTIVE)
        session.inspect(stop.copy(page = page.copy(filter = TransferFilter.ACTIVE)))
        session.filterTransfers(TransferFilter.ALL)
        assertEquals(local, session.inventory.value)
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
        assertEquals(true, action.matchesOffer("digest", listOf("peer")))
        assertEquals(false, action.matchesOffer("new", listOf("peer")))
        assertEquals(false, action.matchesOffer("digest", listOf("other")))
        assertEquals(false, action.copy(provider = null).matchesOffer("digest", listOf("peer")))
    }

    @Test
    fun localFiltersKeepOriginalCursorAndDoNotInferCompletion() {
        val running = LocalItem("00", LocalPhase.TRANSFERRING, 8uL, 8uL, false)
        val done = running.copy(id = "01", phase = LocalPhase.COMPLETE, seeding = true)
        val cancelled = running.copy(id = "02", phase = LocalPhase.CANCELLED)
        val seeds = List(61) { LocalItem("seed-$it", null, 0uL, 0uL, true) }
        val rows = listOf(running, done, cancelled) + seeds
        val page = Inspection.Local("0", TransferFilter.RETRY)
        val local = Inventory.Local(page, rows)
        assertEquals(listOf(cancelled), local.visible)
        assertEquals(page.copy(after = "seed-60"), local.next)
        assertEquals(listOf(running), rows.filter(TransferFilter.ACTIVE::matches))
        assertEquals(listOf(done), rows.filter(TransferFilter.COMPLETE::matches))
        assertEquals(62, rows.count(TransferFilter.SEEDING::matches))
        assertEquals(page, Inspection.Detail(cancelled.id, 0u, page).back())
        assertEquals(Inspection.Page(64u), Inspection.Detail(cancelled.id, 64u).back())
    }

    @Test
    fun providerPagesRejectHiddenBlockedAndStaleChoices() {
        val selected = Inspection.Detail("id", 0u, Inspection.Local("cursor", TransferFilter.RETRY))
        val item = LocalItem("id", LocalPhase.FAILED, 3uL, 8uL, false)
        val peers = List(8) { Provider("p$it", "Direct", it == 0, true) }
        val first = Inventory.Detail(selected, 8uL, 9, item, "digest", peers, 8)
        val action = Inspection.Action(selected, "digest", Operation.DOWNLOAD, "p1")
        assertEquals(true, first.allows(action))
        assertEquals(false, first.allows(action.copy(provider = "p0")))
        assertEquals(false, first.allows(action.copy(provider = "p8")))
        assertEquals(false, first.copy(local = item.copy(seeding = true)).allows(action))
        val next = checkNotNull(first.nextProviders)
        assertEquals(8, next.providerOffset)
        val last = first.copy(selection = next, providers = listOf(Provider("p8", "Via relay", false)))
        assertEquals(null, last.nextProviders)
        assertEquals(selected, last.previousProviders)
        assertEquals(false, last.allows(action))
        assertEquals(true, last.allows(action.copy(selection = next, provider = "p8")))
        assertEquals(selected, next.forProviderCount(8))
        assertEquals(selected, next.forProviderCount(0))
        assertEquals(next, next.forProviderCount(9))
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
