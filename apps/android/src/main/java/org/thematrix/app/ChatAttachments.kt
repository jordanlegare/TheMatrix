package org.thematrix.app

import android.Manifest.permission.ACCESS_COARSE_LOCATION
import android.Manifest.permission.ACCESS_FINE_LOCATION
import android.content.Context
import android.content.pm.PackageManager
import android.location.Location
import android.location.LocationManager
import android.os.Build
import android.os.CancellationSignal
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Box
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.core.content.ContextCompat
import androidx.core.location.LocationManagerCompat
import java.util.Locale
import kotlin.coroutines.resume
import kotlinx.coroutines.*

private fun Context.allowed(permission: String) =
    checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

private val locationPermissions = arrayOf(ACCESS_COARSE_LOCATION, ACCESS_FINE_LOCATION)

@Composable
internal fun FirstSharePermissions() {
    val context = LocalContext.current
    val prefs = remember { context.getSharedPreferences("matrix-ui", Context.MODE_PRIVATE) }
    var show by remember { mutableStateOf(!prefs.getBoolean("share-permissions-v1", false)) }
    val request = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {}
    fun close() {
        prefs.edit().putBoolean("share-permissions-v1", true).apply()
        show = false
    }
    if (show) AlertDialog(
        onDismissRequest = ::close,
        title = { Text("Allow location sharing?") },
        text = { Text("Use Location in the + menu to add your current coordinates to a draft. You can review them before sending.") },
        confirmButton = { TextButton({
            close()
            request.launch(locationPermissions)
        }) { Text("Continue") } },
        dismissButton = { TextButton(::close) { Text("Skip") } }
    )
}

internal fun appendCoordinates(draft: String, coordinates: String) =
    if (draft.isEmpty()) coordinates else "$draft\n$coordinates"

internal fun coordinateText(latitude: Double, longitude: Double, precise: Boolean): String {
    require(latitude in -90.0..90.0 && longitude in -180.0..180.0)
    return if (precise) String.format(Locale.ROOT, "Location: %.6f, %.6f", latitude, longitude)
    else String.format(Locale.ROOT, "Approximate location: %.2f, %.2f", latitude, longitude)
}

private suspend fun Context.fix(provider: String, manager: LocationManager): Location? =
    suspendCancellableCoroutine { continuation ->
        val signal = CancellationSignal()
        continuation.invokeOnCancellation { signal.cancel() }
        LocationManagerCompat.getCurrentLocation(manager, provider, signal,
            ContextCompat.getMainExecutor(this)) { continuation.resume(it) }
    }

private suspend fun Context.coordinates(): String {
    val manager = checkNotNull(getSystemService(LocationManager::class.java))
    val precise = allowed(ACCESS_FINE_LOCATION)
    val providers = buildList {
        if (precise) add(LocationManager.GPS_PROVIDER)
        add(LocationManager.NETWORK_PROVIDER)
        if (Build.VERSION.SDK_INT >= 31) add(LocationManager.FUSED_PROVIDER)
    }.filter { manager.isProviderEnabled(it) }
    for (provider in providers) {
        val location = withTimeoutOrNull(if (provider == LocationManager.GPS_PROVIDER) 20000L else 8000L) {
            fix(provider, manager)
        } ?: continue
        return coordinateText(location.latitude, location.longitude, precise && allowed(ACCESS_FINE_LOCATION))
    }
    error("No fix")
}

@Composable
internal fun AttachmentMenu(
    busy: Boolean, pickFile: () -> Unit,
    append: (String) -> Unit, fail: (String) -> Unit
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var expanded by remember { mutableStateOf(false) }
    var locating by remember { mutableStateOf<Job?>(null) }
    fun locate() {
        locating = scope.launch(start = CoroutineStart.LAZY) {
            try { append(context.coordinates()) }
            catch (e: CancellationException) { throw e }
            catch (_: Exception) { fail("No position found. Turn on Location and check location access in Android settings, then retry.") }
            finally { locating = null }
        }
        locating?.start()
    }
    val locationAccess = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
        if (locationPermissions.any { context.allowed(it) }) locate()
        else fail("Enable Location in Android app permissions to add coordinates.")
    }
    Box {
        IconButton({ expanded = true }, enabled = !busy) {
            Icon(painterResource(R.drawable.chat_add), "Add attachment")
        }
        DropdownMenu(expanded, { expanded = false }) {
            DropdownMenuItem(text = { Text("File") }, leadingIcon = { Icon(painterResource(R.drawable.chat_file), null) },
                onClick = { expanded = false; pickFile() })
            DropdownMenuItem(text = { Text("Location") }, leadingIcon = { Icon(painterResource(R.drawable.chat_earth), null) },
                onClick = {
                    expanded = false
                    if (locationPermissions.any { context.allowed(it) }) locate()
                    else locationAccess.launch(locationPermissions)
                })
        }
    }
    locating?.let { job ->
        AlertDialog(onDismissRequest = { job.cancel() }, title = { Text("Finding your location…") },
            confirmButton = { TextButton({ job.cancel() }) { Text("Cancel") } })
    }
}
