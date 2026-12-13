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
        ui.onNodeWithText("Settings").performClick()
        ui.onNodeWithText("Network").performScrollTo().performClick()
        ui.onNodeWithText("Relay only").assertExists()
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
        assertEquals(first, start())
        ui.onNodeWithText("Settings").performClick()
        ui.onNodeWithText("Network").performScrollTo().performClick()
        ui.onNodeWithText("Direct first").assertExists()
        ui.onNodeWithContentDescription("Back to Settings").performClick()
        ui.onNodeWithText("Session").performScrollTo().performClick()
        ui.onNodeWithText("Stop networking").performScrollTo().performClick()
        ui.waitUntil(90_000) { app.session.status.value == Status.Idle }
        ui.onNodeWithText("Stopped").assertExists()
    }
}
