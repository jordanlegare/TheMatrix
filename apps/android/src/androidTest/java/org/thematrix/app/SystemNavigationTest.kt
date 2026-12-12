package org.thematrix.app

import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.test.filters.SdkSuppress
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.UiDevice
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class SystemNavigationTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val device = UiDevice.getInstance(instrumentation)

    private fun awaitFocus(expected: Boolean) {
        ui.waitUntil(10_000) {
            var focused = false
            instrumentation.runOnMainSync { focused = ui.activity.hasWindowFocus() }
            focused == expected
        }
    }

    private fun returnToApp() {
        val context = instrumentation.targetContext
        context.startActivity(checkNotNull(context.packageManager.getLaunchIntentForPackage(context.packageName)))
        awaitFocus(true)
        ui.onNodeWithText("Connect to Matrix").assertExists()
    }

    @Test
    fun homeLeavesAppAndLauncherCanReturn() {
        awaitFocus(true)
        assertTrue(device.pressHome())
        awaitFocus(false)
        returnToApp()
    }

    @Test
    fun recentsLeavesAppAndBackReturns() {
        awaitFocus(true)
        assertTrue(device.pressRecentApps())
        awaitFocus(false)
        try {
            assertTrue(device.pressBack())
            awaitFocus(true)
            ui.onNodeWithText("Connect to Matrix").assertExists()
        } finally {
            returnToApp()
        }
    }

    @Test
    @SdkSuppress(minSdkVersion = 31)
    fun rootBackReturnsControlToAndroid() {
        awaitFocus(true)
        assertTrue(device.pressBack())
        awaitFocus(false)
        returnToApp()
    }
}
