package org.thematrix.app

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.widget.Toast
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withLink

private const val MAPS_PACKAGE = "com.google.android.apps.maps"

private fun viewUrl(url: String) =
    Intent(Intent.ACTION_VIEW, Uri.parse(url)).addCategory(Intent.CATEGORY_BROWSABLE)

private fun Context.launchMapIntent(intent: Intent): Boolean = try {
    startActivity(intent)
    true
} catch (_: ActivityNotFoundException) {
    false
} catch (_: SecurityException) {
    false
}

private fun Context.openInBrowser(url: String) {
    // Resolve a neutral host locally. Resolving the Maps URL itself could
    // hand the Browser choice straight back to the Maps app.
    val probe = viewUrl("https://example.invalid/")
    val flags = PackageManager.MATCH_DEFAULT_ONLY
    val preferred = packageManager.resolveActivity(probe, flags)?.activityInfo?.packageName
    val browsers = packageManager.queryIntentActivities(probe, flags)
        .map { it.activityInfo.packageName }.distinct().filter { it != MAPS_PACKAGE }
    val choices = browsers.map { viewUrl(url).setPackage(it) }
    val target = when {
        preferred in browsers -> viewUrl(url).setPackage(preferred)
        choices.size == 1 -> choices.first()
        choices.isNotEmpty() -> Intent.createChooser(choices.first(), "Open in browser")
            .putExtra(Intent.EXTRA_INITIAL_INTENTS, choices.drop(1).toTypedArray())
        else -> null
    }
    if (target == null || !launchMapIntent(target)) {
        Toast.makeText(this, "No browser could open this location.", Toast.LENGTH_LONG).show()
    }
}

@Composable
internal fun LocationMessage(body: String) {
    val links = remember(body) { locationLinks(body) }
    if (links.isEmpty()) {
        Text(body)
        return
    }
    val context = LocalContext.current
    var pending by remember(body) { mutableStateOf<LocationLink?>(null) }
    val styles = TextLinkStyles(SpanStyle(
        color = MaterialTheme.colorScheme.primary, textDecoration = TextDecoration.Underline,
    ))
    Text(buildAnnotatedString {
        var start = 0
        for (link in links) {
            append(body.substring(start, link.range.first))
            withLink(LinkAnnotation.Clickable(link.url, styles) {
                val maps = viewUrl(link.url).setPackage(MAPS_PACKAGE)
                if (maps.resolveActivity(context.packageManager) != null) pending = link
                else context.openInBrowser(link.url)
            }) { append(link.label) }
            start = link.range.last + 1
        }
        append(body.substring(start))
    })
    pending?.let { link ->
        AlertDialog(
            onDismissRequest = { pending = null },
            title = { Text("Open in Google Maps?") },
            text = { Text(link.label) },
            confirmButton = { TextButton({
                pending = null
                if (!context.launchMapIntent(viewUrl(link.url).setPackage(MAPS_PACKAGE))) {
                    context.openInBrowser(link.url)
                }
            }) { Text("Google Maps") } },
            dismissButton = {
                TextButton({
                    pending = null
                    context.openInBrowser(link.url)
                }) { Text("Browser") }
                TextButton({ pending = null }) { Text("Cancel") }
            },
        )
    }
}
