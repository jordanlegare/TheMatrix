package org.thematrix.app

import android.content.Context
import org.thematrix.engine.MatrixAction

// Only a successful worker startup can replace this. Login form drafts,
// passwords, tokens, room IDs and the session-only relay server stay out.
internal data class LastConnection(val relayOnly: Boolean, val server: String?, val hint: String?) {
    fun valid() = if (server == null) hint == null
        else safeServer(server) && server.length <= 2048 && hint?.matches(Regex("[a-f0-9]{64}")) == true

    fun login(): MatrixAction.Connect? = server?.let { MatrixAction.Connect(it, "", "", true) }
}

internal class ConnectionStore(context: Context) {
    private val prefs = context.getSharedPreferences("matrix-last-success", Context.MODE_PRIVATE)
    private val consent = context.getSharedPreferences("matrix-onboarding", Context.MODE_PRIVATE)

    fun read(): LastConnection? {
        val relay = prefs.getBoolean("relay", false)
        return when (prefs.getString("mode", null)) {
            "offline" -> LastConnection(relay, null, null)
            "online" -> {
                if (!consent.getBoolean("keystore-consent-v1", false)) return null
                val server = prefs.getString("server", null) ?: return null
                LastConnection(relay, server, prefs.getString("hint", null)).takeIf { it.valid() }
            }
            else -> null
        }
    }

    fun save(value: LastConnection?) {
        val edit = prefs.edit().clear()
        if (value != null && value.valid()) {
            edit.putString("mode", if (value.server == null) "offline" else "online")
                .putBoolean("relay", value.relayOnly)
                .putString("server", value.server)
                .putString("hint", value.hint)
        }
        edit.apply()
    }
}
