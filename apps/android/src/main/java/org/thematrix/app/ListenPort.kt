package org.thematrix.app

import android.content.SharedPreferences
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.KeyboardType

internal const val DEFAULT_LISTEN_PORT = 4001
private const val PORT_KEY = "p2p-listen-port"
private val listenPorts = 1024..65535

internal fun parseListenPort(text: String): Int? {
    if (text.length !in 1..5 || text.any { it !in '0'..'9' }) return null
    return text.toIntOrNull()?.takeIf { it in listenPorts }
}

internal fun SharedPreferences.listenPort(): Int =
    (all[PORT_KEY] as? Int)?.takeIf { it in listenPorts } ?: DEFAULT_LISTEN_PORT

@Composable
internal fun ListenPortSetting(active: Int? = null) {
    val prefs = preferences()
    var saved by remember { mutableIntStateOf(prefs.listenPort()) }
    var draft by rememberSaveable { mutableStateOf<String?>(null) }

    OutlinedButton({ draft = saved.toString() }, Modifier.fillMaxWidth()) {
        Text("P2P port · $saved")
    }
    if (active != null && active != saved) {
        Text("Using port $active until you reconnect. Next port is $saved.",
            style = MaterialTheme.typography.bodySmall)
    }
    draft?.let { input ->
        val port = parseListenPort(input)
        AlertDialog(
            onDismissRequest = { draft = null },
            title = { Text("P2P listening port") },
            text = {
                Column {
                    Text("TCP and QUIC use this port on the next connection.")
                    MatrixInput("Port number", input, { draft = it }, type = KeyboardType.Number)
                    if (port == null) {
                        Text("Enter a port from 1024 to 65535.", color = MaterialTheme.colorScheme.error)
                    }
                    TextButton({ draft = DEFAULT_LISTEN_PORT.toString() }) {
                        Text("Use default ($DEFAULT_LISTEN_PORT)")
                    }
                }
            },
            confirmButton = {
                Button(onClick = {
                    if (port != null) {
                        prefs.edit().putInt(PORT_KEY, port).apply()
                        saved = port
                        draft = null
                    }
                }, enabled = port != null) { Text("Save port") }
            },
            dismissButton = { TextButton({ draft = null }) { Text("Cancel") } }
        )
    }
}
