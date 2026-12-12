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
            ui.onNodeWithText("Relay server disabled").assertExists()
            ui.waitUntil(10_000) { app.session.inventory.value is Inventory.Page }
            ui.onNodeWithText("Connections:", substring = true).assertExists()
            ui.onNodeWithText("Reload inventory").performScrollTo().performClick()
            ui.waitUntil(10_000) { app.session.inventory.value is Inventory.Page }
            return app.session.status.value as Status.Running
        }
        ui.onNodeWithText("Stopped").assertExists()
        val first = start()
        scenario.moveToState(Lifecycle.State.CREATED)
        ui.waitUntil(90_000) { app.session.status.value == Status.Idle }
        scenario.moveToState(Lifecycle.State.RESUMED)
        ui.onNodeWithText("Swarm and transfers").assertDoesNotExist()
        ui.onNodeWithText("Stopped").assertExists()
        assertEquals(first, start())
        ui.onNodeWithText("Stop networking").performScrollTo().performClick()
        ui.waitUntil(90_000) { app.session.status.value == Status.Idle }
        ui.onNodeWithText("Stopped").assertExists()
    }
}
