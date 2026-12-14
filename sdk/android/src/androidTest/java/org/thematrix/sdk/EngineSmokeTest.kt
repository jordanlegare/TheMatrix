package org.thematrix.sdk

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.net.ServerSocket
import java.util.UUID
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.thematrix.engine.Engine
import org.thematrix.engine.MatrixAction
import org.thematrix.engine.EngineException
import org.thematrix.engine.EnginePhase
import org.thematrix.engine.engineApiVersion
import org.thematrix.engine.networkApiVersion
import org.thematrix.engine.NetworkException

@RunWith(AndroidJUnit4::class)
class EngineSmokeTest {
    private suspend inline fun <reified E : NetworkException> expectError(call: suspend () -> Unit) {
        try {
            call()
            fail("Expected ${E::class.java.simpleName}")
        } catch (error: NetworkException) {
            if (error !is E) throw error
        }
    }

    @Test
    fun realKeystoreAndAndroidTlsSurviveReopening() = runBlocking {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val profile = "smoke-${UUID.randomUUID()}"
        val data = File(context.noBackupFilesDir, profile)
        val downloads = File(context.noBackupFilesDir, "$profile-downloads")
        val envelope = File(data, "android-profile-v1.bin")
        val alias = "org.thematrix.identity.v1.$profile"
        try {
            var original = byteArrayOf()
            repeat(2) { index ->
                Engine(data.absolutePath, downloads.absolutePath, 4001u.toUShort()).use { handle ->
                    try {
                        handle.unlockAndroidIdentity(context, data)
                        if (index == 0) original = envelope.readBytes()
                        assertEquals(60, original.size)
                        assertArrayEquals(original, envelope.readBytes())
                        AndroidTls.initialize(context)
                        try {
                            handle.matrixCommand(MatrixAction.Connect("https://example.invalid", "", "", true))
                            fail("Unexpected session on a new profile")
                        } catch (_: EngineException.MatrixNoSession) { }
                    } finally {
                        handle.shutdown()
                    }
                }
            }
        } finally {
            java.security.KeyStore.getInstance("AndroidKeyStore").apply {
                load(null)
                deleteEntry(alias)
            }
            data.deleteRecursively()
            downloads.deleteRecursively()
        }
        Unit
    }

    @Test
    fun restartsWithTheSameIdentity() = runBlocking {
        assertEquals(2u, engineApiVersion())
        assertEquals(1u, networkApiVersion())
        val files = InstrumentationRegistry.getInstrumentation().targetContext.filesDir
        val root = File(files, UUID.randomUUID().toString())
        val port = ServerSocket(0).use { it.localPort.toUShort() }
        Engine(File(root, "data").absolutePath, File(root, "downloads").absolutePath, port).use { engine ->
            try {
                withTimeout(90_000) {
                    val initial = engine.status()
                    assertEquals(EnginePhase.SUSPENDED, initial.phase)
                    val key = ByteArray(32).also { java.security.SecureRandom().nextBytes(it) }
                    try {
                        engine.unlockIdentity(key)
                    } finally {
                        key.fill(0)
                    }
                    try {
                        engine.matrixCommand(MatrixAction.Snapshot)
                        fail("Unauthenticated Matrix snapshot accepted")
                    } catch (_: EngineException.MatrixRejected) { }
                    engine.configureRelayOnly(true)
                    val first = engine.resume()
                    assertEquals(EnginePhase.RUNNING, engine.waitForChange(initial.revision).phase)
                    assertTrue(first.peerId.isNotEmpty())
                    assertFalse(first.relayServerEnabled)
                    engine.network().use { network ->
                        assertEquals(first.peerId, network.snapshot().peerId)
                        assertNull(network.lastDiscoveryRouteCount())
                        assertFalse(network.peerState(first.peerId).blocked)
                        assertTrue(network.blockedPeers(0u).isEmpty())
                        assertTrue(network.connectedPeers(0u).isEmpty())
                        assertTrue(network.remoteRecipients(0u).isEmpty())
                        assertTrue(network.connectedPeers(UInt.MAX_VALUE).isEmpty())
                        assertTrue(network.remoteRecipients(UInt.MAX_VALUE).isEmpty())
                        network.refresh()
                        assertTrue(network.catalogue(0u).isEmpty())
                        assertTrue(engine.verifiedDownload("absent") == null)
                        assertTrue(network.transferIds(0u).isEmpty())
                        assertTrue(network.providers("absent").isEmpty())
                        assertTrue(network.localTransfers("").isEmpty())
                        assertNull(network.localTransfer("absent"))
                        assertNull(network.progress("absent"))
                        assertFalse(network.seeding("absent"))
                        assertFalse(network.cancel("absent"))
                        assertFalse(network.stopSeeding("absent"))
                        expectError<NetworkException.UnknownSeed> { network.seed("absent") }
                        expectError<NetworkException.UnknownSeed> { network.discover("absent", "invalid") }
                        expectError<NetworkException.UnknownSeed> {
                            network.download("absent", "invalid", "invalid")
                        }
                        expectError<NetworkException.Rejected> { network.setBlocked(first.peerId, true) }
                        engine.suspend()
                        expectError<NetworkException.Stopped> { network.snapshot() }
                        expectError<NetworkException.Stopped> { network.lastDiscoveryRouteCount() }
                        expectError<NetworkException.Stopped> { network.connectedPeers(0u) }
                        expectError<NetworkException.Stopped> { network.remoteRecipients(0u) }
                    }
                    assertEquals(EnginePhase.SUSPENDED, engine.status().phase)
                    engine.configureRelayOnly(false)
                    assertEquals(first.peerId, engine.resume().peerId)
                    engine.network().use { assertEquals(first.peerId, it.snapshot().peerId) }
                }
            } finally {
                engine.shutdown()
                engine.shutdown()
                assertEquals(EnginePhase.CLOSED, engine.status().phase)
            }
        }
        root.deleteRecursively()
        Unit
    }
}
