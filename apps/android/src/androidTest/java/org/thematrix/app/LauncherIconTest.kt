package org.thematrix.app

import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.drawable.AdaptiveIconDrawable
import android.content.Intent
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class LauncherIconTest {
    @Test
    fun manifestAndLauncherResolveBundledAdaptiveArtwork() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        assertEquals(R.mipmap.ic_launcher, context.applicationInfo.icon)
        val intent = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
            .setPackage(context.packageName)
        val launcher = context.packageManager.resolveActivity(intent, 0)
        assertNotNull(launcher)
        assertEquals(R.mipmap.ic_launcher, launcher!!.activityInfo.iconResource)
        assertTrue(launcher.loadIcon(context.packageManager) is AdaptiveIconDrawable)

        val artwork = BitmapFactory.decodeResource(context.resources, R.drawable.thematrix_launcher_art)
        assertNotNull(artwork)
        assertEquals(192, artwork.width)
        assertEquals(192, artwork.height)
        val hub = artwork.getPixel(96, 88)
        assertTrue(Color.green(hub) > Color.red(hub))
        assertTrue(Color.green(hub) > Color.blue(hub))
        artwork.recycle()
    }
}
