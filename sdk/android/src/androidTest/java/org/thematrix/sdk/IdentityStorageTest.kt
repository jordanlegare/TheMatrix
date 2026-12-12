package org.thematrix.sdk

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.net.ServerSocket
import java.security.KeyStore
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.thematrix.engine.Engine
import org.thematrix.engine.EnginePhase

@RunWith(AndroidJUnit4::class)
class IdentityStorageTest {
    @Test
    fun migrationRestartTamperAndKeyLoss() = runBlocking {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val name = UUID.randomUUID().toString()
        val data = File(app.noBackupFilesDir, name)
        val downloads = File(app.noBackupFilesDir, "$name-downloads")
        val alias = "org.thematrix.identity.v1.$name"
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        val port = ServerSocket(0).use { it.localPort.toUShort() }

        suspend fun open(body: suspend (Engine) -> Unit) {
            Engine(data.absolutePath, downloads.absolutePath, port).use { engine ->
                try {
                    body(engine)
                } finally {
                    withContext(NonCancellable) { engine.shutdown() }
                }
            }
        }

        suspend fun rejected() = open { engine ->
            try {
                engine.unlockAndroidIdentity(app, data)
                fail("Invalid or unavailable Keystore material accepted")
            } catch (error: CancellationException) {
                throw error
            } catch (_: Exception) {
                assertEquals(EnginePhase.SUSPENDED, engine.status().phase)
            }
        }

        try {
            withTimeout(90_000) {
                var original = ""
                open { original = it.resume().peerId }
                assertTrue(original.isNotBlank())
                repeat(2) {
                    open { engine ->
                        engine.unlockAndroidIdentity(app, data)
                        assertEquals(original, engine.resume().peerId)
                    }
                }
                assertNull(store.getKey(alias, null).encoded)
                val wrapped = File(data, "android-profile-v1.bin")
                val valid = wrapped.readBytes()
                val record = File(data, "mobile-identity-v1.bin")
                val saved = record.readBytes()
                val damaged = valid.clone()
                damaged[damaged.lastIndex] = (damaged.last().toInt() xor 1).toByte()
                wrapped.writeBytes(damaged)
                rejected()
                assertArrayEquals(damaged, wrapped.readBytes())
                assertTrue(wrapped.delete())
                rejected()
                assertFalse(wrapped.exists())
                wrapped.writeBytes(valid)
                store.deleteEntry(alias)
                rejected()
                assertFalse(store.containsAlias(alias))
                assertArrayEquals(saved, record.readBytes())
            }
        } finally {
            store.deleteEntry(alias)
            data.deleteRecursively()
            downloads.deleteRecursively()
        }
        Unit
    }
}
