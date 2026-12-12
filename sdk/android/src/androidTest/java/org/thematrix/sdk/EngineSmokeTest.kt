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
import org.thematrix.engine.EnginePhase
import org.thematrix.engine.engineApiVersion

@RunWith(AndroidJUnit4::class)
class EngineSmokeTest {
    @Test
    fun restartsWithTheSameIdentity() = runBlocking {
        assertEquals(2u, engineApiVersion())
        val files = InstrumentationRegistry.getInstrumentation().targetContext.filesDir
        val root = File(files, UUID.randomUUID().toString())
        val port = ServerSocket(0).use { it.localPort.toUShort() }
        Engine(File(root, "data").absolutePath, File(root, "downloads").absolutePath, port).use { engine ->
            try {
                withTimeout(90_000) {
                    val initial = engine.status()
                    assertEquals(EnginePhase.SUSPENDED, initial.phase)
                    val first = engine.resume()
                    assertEquals(EnginePhase.RUNNING, engine.waitForChange(initial.revision).phase)
                    assertTrue(first.peerId.isNotEmpty())
                    assertFalse(first.relayServerEnabled)
                    engine.suspend()
                    assertEquals(EnginePhase.SUSPENDED, engine.status().phase)
                    assertEquals(first.peerId, engine.resume().peerId)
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
