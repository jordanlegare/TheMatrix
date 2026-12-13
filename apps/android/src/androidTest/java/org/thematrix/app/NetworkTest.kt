package org.thematrix.app

import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.lifecycle.Lifecycle
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

class NetworkTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()

    @Test
    fun foregroundRestartRestoresPeerWithoutAutomaticNetworking() {
        val scenario = ui.activityRule.scenario
        val app = ui.activity.application as MatrixApplication
        fun start(): Status.Running {
            ui.onNodeWithText("Start offline P2P").performScrollTo().performClick()
            ui.waitUntil(90_000) { app.session.status.value is Status.Running }
            ui.onNodeWithText("Settings").performClick()
            ui.onNodeWithText("Network").performScrollTo().performClick()
            ui.onNodeWithText("Relay server disabled").assertExists()
            ui.onNodeWithText("Files").performClick()
            ui.waitUntil(10_000) { app.session.inventory.value is Inventory.Page }
            ui.onNodeWithText("Connections:", substring = true).assertExists()
            ui.onNodeWithText("Reload inventory").performScrollTo().performClick()
            ui.waitUntil(10_000) { app.session.inventory.value is Inventory.Page }
            return app.session.status.value as Status.Running
        }
        ui.onNodeWithText("Stopped").assertExists()
        ui.onNodeWithContentDescription("Relay only").assertIsOff().performScrollTo().performClick()
        val first = start()
        assertEquals(DEFAULT_LISTEN_PORT, first.listenPort)
        val nextPort = java.net.ServerSocket(0).use { it.localPort }
        ui.onNodeWithText("Settings").performClick()
        ui.onNodeWithText("Network").performScrollTo().performClick()
        ui.onNodeWithText("Relay only").assertExists()
        ui.onNodeWithText("P2P port · 4001").performScrollTo().performClick()
        ui.onNodeWithTag("Port number").performTextReplacement("65536")
        ui.onNodeWithText("Save port").assertIsNotEnabled()
        ui.onNodeWithTag("Port number").performTextReplacement(nextPort.toString())
        ui.onNodeWithText("Save port").performClick()
        ui.onNodeWithText("Using port 4001 until you reconnect. Next port is $nextPort.").assertExists()
        assertEquals(first, app.session.status.value)
        for (enabled in listOf(true, false, true)) {
            ui.onNodeWithContentDescription("Relay server").performScrollTo().performClick()
            ui.waitUntil(10_000) { app.session.status.value == first.copy(servingRelay = enabled) }
            ui.onNodeWithText(if (enabled) "Relay server enabled" else "Relay server disabled").assertExists()
            ui.onNodeWithText("Relay only").assertExists()
        }
        ui.onNodeWithText("Files").performClick()
        ui.onNodeWithText("Local transfers").performScrollTo().performClick()
        ui.waitUntil(10_000) { app.session.inventory.value is Inventory.Local }
        ui.onNodeWithText("Needs attention (", substring = true).performScrollTo().performClick()
        ui.onNodeWithText("Needs attention (", substring = true).assertIsSelected()
        ui.onNodeWithText("Refresh transfers").performScrollTo().performClick()
        ui.waitUntil(10_000) { app.session.inventory.value is Inventory.Local }
        ui.onNodeWithText("Needs attention (", substring = true).assertIsSelected()
        ui.onNodeWithText("Back to inventory").performScrollTo().performClick()
        ui.waitUntil(10_000) { app.session.inventory.value is Inventory.Page }
        ui.onNodeWithText("Blocked peers").performScrollTo().performClick()
        ui.waitUntil(10_000) { app.session.inventory.value is Inventory.Blocks }
        ui.onNodeWithText("Back to inventory").performScrollTo().performClick()
        ui.waitUntil(10_000) { app.session.inventory.value is Inventory.Page }
        scenario.moveToState(Lifecycle.State.CREATED)
        ui.waitUntil(90_000) { app.session.status.value == Status.Idle }
        scenario.moveToState(Lifecycle.State.RESUMED)
        ui.onNodeWithText("Local transfers").assertDoesNotExist()
        ui.onNodeWithText("Stopped").assertExists()
        ui.onNodeWithContentDescription("Relay only").assertIsOn().performScrollTo().performClick()
        ui.onNodeWithText("P2P port · $nextPort").assertExists()
        assertEquals(first.copy(listenPort = nextPort), start())
        java.net.Socket().use {
            it.connect(java.net.InetSocketAddress("127.0.0.1", nextPort), 3000)
        }
        ui.onNodeWithText("Settings").performClick()
        ui.onNodeWithText("Network").performScrollTo().performClick()
        ui.onNodeWithText("Direct first").assertExists()
        ui.onNodeWithText("P2P port · $nextPort").performScrollTo().performClick()
        ui.onNodeWithText("Use default (4001)").performClick()
        ui.onNodeWithText("Save port").performClick()
        ui.onNodeWithText("P2P port · 4001").assertExists()
        ui.onNodeWithContentDescription("Back to Settings").performClick()
        ui.onNodeWithText("Session").performScrollTo().performClick()
        ui.onNodeWithText("Stop networking").performScrollTo().performClick()
        ui.waitUntil(90_000) { app.session.status.value == Status.Idle }
        ui.onNodeWithText("Stopped").assertExists()
    }
}
