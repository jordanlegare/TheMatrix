package org.thematrix.sdk

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.spec.GCMParameterSpec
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

        suspend fun rejected(expected: ProfileProblem? = null) = open { engine ->
            try {
                engine.unlockAndroidIdentity(app, data)
                fail("Invalid or unavailable Keystore material accepted")
            } catch (error: CancellationException) {
                throw error
            } catch (error: Exception) {
                if (expected != null) assertEquals(expected, (error as ProfileStorageException).problem)
                assertEquals(EnginePhase.SUSPENDED, engine.status().phase)
            }
        }

        try {
            withTimeout(90_000) {
                // Simulate a previous APK that generated the alias but was
                // denied permission to hard-link its first encrypted file.
                val key = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
                    init(KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                        .setKeySize(256)
                        .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                        .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                        .build())
                    generateKey()
                }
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
                assertEquals(60, valid.size)
                val cipher = Cipher.getInstance("AES/GCM/NoPadding")
                cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, valid, 0, 12))
                cipher.updateAAD(alias.toByteArray(Charsets.UTF_8))
                val recovered = cipher.doFinal(valid, 12, 48)
                try {
                    assertEquals(32, recovered.size)
                } finally {
                    recovered.fill(0)
                }
                assertFalse(data.listFiles()!!.any { it.name.startsWith("profile-") && it.name.endsWith(".tmp") })
                val record = File(data, "mobile-identity-v1.bin")
                val saved = record.readBytes()
                val damaged = valid.clone()
                damaged[damaged.lastIndex] = (damaged.last().toInt() xor 1).toByte()
                wrapped.writeBytes(damaged)
                rejected()
                assertArrayEquals(damaged, wrapped.readBytes())
                wrapped.writeBytes(valid.copyOf(59))
                rejected(ProfileProblem.INVALID_ENVELOPE)
                assertArrayEquals(valid.copyOf(59), wrapped.readBytes())
                assertTrue(wrapped.delete())
                rejected(ProfileProblem.MISSING_ENVELOPE)
                assertFalse(wrapped.exists())
                wrapped.writeBytes(valid)
                store.deleteEntry(alias)
                rejected(ProfileProblem.MISSING_KEY)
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
