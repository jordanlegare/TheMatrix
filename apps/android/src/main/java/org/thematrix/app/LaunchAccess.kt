package org.thematrix.app

import android.content.Context
import androidx.activity.compose.LocalActivity
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG
import androidx.biometric.BiometricPrompt
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat

// An unlock is scoped to this foreground visit. Rotation can recreate
// Compose, but only one consumer can take the reconnect request.
internal class ForegroundGrant {
    var foreground = false
        private set
    @Volatile var authorized = false
        private set
    private var restorePending = false

    fun enter() { foreground = true }

    fun allow(reconnect: Boolean): Boolean {
        if (!foreground || authorized) return authorized
        authorized = true
        restorePending = reconnect
        return true
    }

    fun consumeRestore(): Boolean {
        if (!authorized || !restorePending) return false
        restorePending = false
        return true
    }

    fun leave() {
        authorized = false
        foreground = false
        restorePending = false
    }
}

internal enum class Challenge { UNLOCK, ENABLE, DISABLE }

// Main-thread state, retained across rotation but never serialized into a Bundle.
internal class LaunchAccess(context: Context) {
    private val prefs = context.getSharedPreferences("matrix-access", Context.MODE_PRIVATE)
    private val manager = BiometricManager.from(context)
    private fun available() = when (manager.canAuthenticate(BIOMETRIC_STRONG)) {
        BiometricManager.BIOMETRIC_SUCCESS, BiometricManager.BIOMETRIC_STATUS_UNKNOWN -> true
        else -> false
    }

    var required by mutableStateOf(prefs.getBoolean("lock", false))
        private set
    var reconnect by mutableStateOf(prefs.getBoolean("reconnect", true))
        private set
    // Compose can coalesce the locked and unlocked frames during a short
    // interruption. Give each foreground grant its own restoration effect.
    var visit by mutableStateOf(0L)
        private set
    var open by mutableStateOf(false)
        private set
    var pending by mutableStateOf<Challenge?>(null)
        private set
    var message by mutableStateOf("")
        private set
    private val grant = ForegroundGrant()

    fun checkAccess() {
        if (!grant.authorized) throw StartupFailure("Unlock TheMatrix before opening your profile.")
    }

    fun enter(prompt: BiometricPrompt) {
        if (grant.foreground) return
        grant.enter()
        if (open || pending != null) return
        // Once enabled, loss of enrollment or temporary lockout never turns it off.
        if (!prefs.contains("lock")) {
            when (manager.canAuthenticate(BIOMETRIC_STRONG)) {
                BiometricManager.BIOMETRIC_SUCCESS -> persistLockRequirement(true)
                BiometricManager.BIOMETRIC_STATUS_UNKNOWN -> return request(prompt, Challenge.UNLOCK)
                BiometricManager.BIOMETRIC_ERROR_NONE_ENROLLED,
                BiometricManager.BIOMETRIC_ERROR_NO_HARDWARE -> allow(false)
                else -> {
                    message = "Biometric status unavailable. Retry when the sensor is ready."
                    return
                }
            }
        }
        if (required) request(prompt, Challenge.UNLOCK)
        else if (!open) allow(false)
    }

    private fun allow(restore: Boolean) {
        val allowed = grant.allow(restore && reconnect)
        if (allowed && !open) visit++
        open = allowed
    }

    private fun persistLockRequirement(value: Boolean) {
        prefs.edit().putBoolean("lock", value).apply()
        required = value
    }

    fun reconnectAfterUnlock(value: Boolean) {
        prefs.edit().putBoolean("reconnect", value).apply()
        reconnect = value
    }

    fun consumeRestore() = grant.consumeRestore()

    fun leave(prompt: BiometricPrompt) {
        grant.leave()
        open = false
        if (pending != null) {
            pending = null
            prompt.cancelAuthentication()
        }
    }

    fun request(prompt: BiometricPrompt, action: Challenge) {
        if (!grant.foreground || pending != null || (action == Challenge.UNLOCK) == open) return
        if (!available()) {
            message = "Strong biometrics unavailable. Check face or fingerprint enrollment in Android settings and retry."
            return
        }
        message = ""
        pending = action
        val title = when (action) {
            Challenge.UNLOCK -> "Unlock TheMatrix"
            Challenge.ENABLE -> "Enable biometric unlock"
            Challenge.DISABLE -> "Disable biometric unlock"
        }
        try {
            prompt.authenticate(BiometricPrompt.PromptInfo.Builder()
                .setTitle(title)
                .setAllowedAuthenticators(BIOMETRIC_STRONG)
                .setNegativeButtonText("Cancel")
                .build())
        } catch (_: IllegalStateException) {
            pending = null
            message = "Could not show biometric authentication. Retry when the app is active."
        }
    }

    fun bind(activity: MainActivity) = BiometricPrompt(activity, ContextCompat.getMainExecutor(activity),
        object : BiometricPrompt.AuthenticationCallback() {
            override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                val action = pending ?: return
                if (!grant.foreground || activity.isFinishing || activity.isDestroyed) return
                pending = null
                message = ""
                when (action) {
                    Challenge.UNLOCK -> {
                        if (!required) persistLockRequirement(true)
                        allow(true)
                    }
                    Challenge.ENABLE -> persistLockRequirement(true)
                    Challenge.DISABLE -> persistLockRequirement(false)
                }
            }

            override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                if (pending == null) return
                pending = null
                message = errString.toString()
            }
        })
}

@Composable
internal fun LockedScreen(access: LaunchAccess, retry: () -> Unit) {
    Column(Modifier.fillMaxSize().safeDrawingPadding().padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(16.dp, Alignment.CenterVertically)) {
        Text("TheMatrix", style = MaterialTheme.typography.headlineLarge)
        Text("Your profile is locked.")
        if (access.message.isNotBlank()) Text(access.message)
        Button(retry, enabled = access.pending == null) { Text("Unlock with biometrics") }
    }
}

@Composable
internal fun LaunchSettings() {
    val activity = LocalActivity.current as? MainActivity ?: return
    val access = activity.access
    Text("App security", style = MaterialTheme.typography.titleMedium)
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Text("Require biometric unlock", Modifier.weight(1f))
        Switch(access.required, { activity.changeLock(it) },
            Modifier.semantics { contentDescription = "Require biometric unlock" }, enabled = access.pending == null)
    }
    Text("Use a strong face or fingerprint enrolled on this device.", style = MaterialTheme.typography.bodySmall)
    if (access.message.isNotBlank()) Text(access.message, color = MaterialTheme.colorScheme.error)
    if (access.required) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text("Reconnect after unlock", Modifier.weight(1f))
            Switch(access.reconnect, access::reconnectAfterUnlock,
                Modifier.semantics { contentDescription = "Reconnect after unlock" })
        }
        Text("Resume the last working Matrix room or offline P2P session. Relay serving starts off.",
            style = MaterialTheme.typography.bodySmall)
    }
}
