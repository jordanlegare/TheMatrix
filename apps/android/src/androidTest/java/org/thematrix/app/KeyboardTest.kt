package org.thematrix.app

import android.view.WindowInsets
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.text.input.ImeAction
import androidx.test.filters.SdkSuppress
import org.junit.Rule
import org.junit.Test

class KeyboardTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()

    @Test
    fun nextMovesThroughLoginAndGoHonorsValidation() {
        val server = ui.onNodeWithTag("Homeserver HTTPS URL")
        val username = ui.onNodeWithTag("Matrix username")
        val password = ui.onNodeWithTag("Password")
        server.performScrollTo().performClick()
        server.assert(hasImeAction(ImeAction.Next)).performImeAction()
        username.assertIsFocused().performTextInput("@alice:example.org")
        username.assert(hasImeAction(ImeAction.Next)).performImeAction()
        password.assertIsFocused().assert(hasImeAction(ImeAction.Go)).performImeAction()
        // An empty password must never start authentication.
        ui.onNodeWithText("Connect to Matrix").assertIsNotEnabled()
        ui.onNodeWithText("Stopped").assertExists()
    }

    @Test
    @SdkSuppress(minSdkVersion = 30)
    fun tappingUsernameShowsAndReopensTheSystemKeyboard() {
        val username = ui.onNodeWithTag("Matrix username")
        val window = ui.activity.window
        fun awaitKeyboard(visible: Boolean) {
            ui.waitUntil(5_000) {
                ui.runOnUiThread {
                    window.decorView.rootWindowInsets?.isVisible(WindowInsets.Type.ime()) == visible
                }
            }
        }
        username.performScrollTo().performTouchInput { click() }
        username.assertIsFocused()
        awaitKeyboard(true)
        ui.runOnUiThread { window.insetsController?.hide(WindowInsets.Type.ime()) }
        awaitKeyboard(false)
        username.assertIsFocused().performScrollTo().performTouchInput { click() }
        awaitKeyboard(true)
        username.performTextInput("alice")
        username.assertTextContains("alice")
    }
}
