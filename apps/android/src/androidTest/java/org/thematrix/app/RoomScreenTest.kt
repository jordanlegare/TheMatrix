package org.thematrix.app

import androidx.activity.compose.setContent
import androidx.compose.material3.MaterialTheme
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.UiDevice
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.thematrix.engine.MatrixMessage
import org.thematrix.engine.MatrixView

class RoomScreenTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()

    @Test
    fun systemBackFollowsVisitedPagesInsteadOfFixedParents() {
        val activity = ui.activity
        val session = (activity.application as MatrixApplication).session
        val room = MatrixView("@me:example.org", "!test:example.org", emptyList(), 0uL, emptyList(), 0uL,
            emptyList(), true, false, "", null)
        ui.runOnUiThread {
            activity.setContent {
                MaterialTheme {
                    RoomScreen(session, Status.Running("12345678", false), room, false,
                        Inventory.Page(1uL, 0uL, 0uL, emptyList(), false), null, false, {}, null, "")
                }
            }
        }
        val device = UiDevice.getInstance(InstrumentationRegistry.getInstrumentation())
        ui.onNodeWithText("Settings").performClick()
        ui.onNodeWithText("Downloads").performScrollTo().performClick()
        ui.onNodeWithText("Files").performClick()
        ui.onNodeWithContentDescription("Back to Downloads").assertIsDisplayed()
        assertTrue(device.pressBack())
        ui.onNodeWithContentDescription("Back to Settings").assertIsDisplayed()
        assertTrue(device.pressBack())
        ui.onNodeWithContentDescription("Back to Chat").assertIsDisplayed()
        assertTrue(device.pressBack())
        ui.onNodeWithTag("Encrypted message").assertIsDisplayed()
        ui.onNodeWithContentDescription("Back to Chat").assertDoesNotExist()
    }

    @Test
    fun composerSurvivesSettingsAndFileNavigation() {
        val activity = ui.activity
        val session = (activity.application as MatrixApplication).session
        val room = MatrixView("@me:example.org", "!test:example.org", emptyList(), 0uL, emptyList(), 0uL,
            listOf(MatrixMessage("event", "@sender:example.org", "Hello", false)), true, false, "", null)
        ui.runOnUiThread {
            activity.setContent {
                MaterialTheme {
                    RoomScreen(session, Status.Running("12345678", false), room, false,
                        Inventory.Page(1uL, 0uL, 0u, emptyList(), false), null, false, {}, null, "")
                }
            }
        }
        ui.onNodeWithText("Hello").assertIsDisplayed()
        ui.onNodeWithContentDescription("Send encrypted message").assertIsNotEnabled()
        ui.onNodeWithTag("Encrypted message").performTextInput("unsent")
        ui.onNodeWithText("Settings").performClick()
        ui.onNodeWithText("Downloads").performScrollTo().performClick()
        ui.onNodeWithContentDescription("Back to Settings").performClick()
        ui.onNodeWithText("Files").performClick()
        ui.onNodeWithText("Local transfers").assertExists()
        ui.onNodeWithText("Chat").performClick()
        ui.onNodeWithTag("Encrypted message").assertTextContains("unsent")
        ui.onNodeWithContentDescription("Send encrypted message").assertIsEnabled()
        ui.onNodeWithContentDescription("Add attachment").performClick()
        ui.onNodeWithText("File").assertIsDisplayed().assertHasClickAction()
        ui.onNodeWithText("Location").assertIsDisplayed().assertHasClickAction()
        ui.onNodeWithText("Camera").assertDoesNotExist()
    }
}
