package org.thematrix.app

import androidx.test.filters.SdkSuppress
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.util.UUID
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test

class DownloadsTest {
    @Test
    @SdkSuppress(minSdkVersion = 29)
    fun publicCopyIsCompleteAndLeavesPrivateSourceIntact() = runBlocking {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val dir = File(context.noBackupFilesDir, "downloads")
        check(dir.isDirectory || dir.mkdir())
        val file = File(dir, "test-${UUID.randomUUID()}.txt")
        val bytes = ByteArray(131073) { it.toByte() }
        file.writeBytes(bytes)
        try {
            val uri = writeVerifiedCopy(context, file.name, bytes.size.toULong(), null)
            try {
                val resolver = context.contentResolver
                resolver.query(uri, arrayOf("_display_name", "relative_path", "is_pending"), null, null, null).use {
                    val row = checkNotNull(it)
                    assertTrue(row.moveToFirst())
                    assertEquals(file.name, row.getString(0))
                    assertEquals("Download/TheMatrix/", row.getString(1))
                    assertEquals(0, row.getInt(2))
                }
                assertArrayEquals(bytes, checkNotNull(resolver.openInputStream(uri)).use { it.readBytes() })
                assertArrayEquals(bytes, file.readBytes())
            } finally {
                context.contentResolver.delete(uri, null, null)
            }
        } finally {
            file.delete()
        }
    }
}
