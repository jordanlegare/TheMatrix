package org.thematrix.app

import android.content.Context
import android.content.SharedPreferences
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalContext

@Composable
internal fun preferences(): SharedPreferences {
    val context = LocalContext.current
    return remember(context) { context.getSharedPreferences("matrix-ui", Context.MODE_PRIVATE) }
}

internal fun safeServer(value: String): Boolean = runCatching {
    val url = java.net.URI(value)
    url.scheme == "https" && url.host != null && url.userInfo == null &&
        url.query == null && url.fragment == null
}.getOrDefault(false)

internal fun SharedPreferences.transferFilter() =
    TransferFilter.entries.firstOrNull { it.name == getString("filter", null) } ?: TransferFilter.ALL

// Only rank a room already returned for the signed-in account. Never join
// automatically, and avoid keeping room IDs in UI preferences.
internal fun roomHint(user: String, room: String) = java.security.MessageDigest
    .getInstance("SHA-256").digest("$user\u0000$room".toByteArray()).joinToString("") { "%02x".format(it) }
