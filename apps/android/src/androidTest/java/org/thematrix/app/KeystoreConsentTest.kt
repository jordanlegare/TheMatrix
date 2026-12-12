package org.thematrix.app

import android.content.Context
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Rule
import org.junit.Test

class KeystoreConsentTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()

    @Test
    fun cancelDoesNotAuthorizeOrStartEitherLoginPath() {
        val prefs = ui.activity.getSharedPreferences("matrix-onboarding", Context.MODE_PRIVATE)
        val key = "keystore-consent-v1"
        val previous = prefs.getBoolean(key, false)
        prefs.edit().remove(key).commit()
        try {
            ui.onNodeWithTag("Matrix username").performScrollTo().performTextInput("test")
            ui.onNodeWithTag("Password").performScrollTo().performTextInput("test")
            for (button in listOf("Connect to Matrix", "Restore saved Matrix session")) {
                ui.onNodeWithText(button).performScrollTo().performClick()
                ui.onNodeWithText("Use Android Keystore?").assertIsDisplayed()
                ui.onNodeWithText("Cancel").performClick()
                ui.waitForIdle()
                assertFalse(prefs.getBoolean(key, false))
                assertEquals(Status.Idle, (ui.activity.application as MatrixApplication).session.status.value)
            }
        } finally {
            if (previous) prefs.edit().putBoolean(key, true).commit()
        }
    }
}
