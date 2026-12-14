package org.thematrix.app

import java.util.Locale

private const val MAPS_URL = "https://www.google.com/maps/search/?api=1&query="

internal fun appendCoordinates(draft: String, coordinates: String) =
    if (draft.isEmpty()) coordinates else "$draft\n$coordinates"

internal fun coordinateText(latitude: Double, longitude: Double, precise: Boolean): String {
    require(latitude in -90.0..90.0 && longitude in -180.0..180.0)
    val label = if (precise) "Location" else "Approximate location"
    val format = if (precise) "%.6f" else "%.2f"
    val lat = String.format(Locale.ROOT, format, latitude)
    val lon = String.format(Locale.ROOT, format, longitude)
    return "$label: $MAPS_URL$lat%2C$lon"
}

internal data class LocationLink(val range: IntRange, val label: String, val url: String)

private const val NUMBER = """(-?[0-9]{1,3}(?:\.[0-9]{1,8})?)"""
private val locationPattern = Regex(
    """(?<!\S)(?:${Regex.escape(MAPS_URL)}$NUMBER(?:%2[Cc]|,)$NUMBER|(?:Location|Approximate location): $NUMBER, $NUMBER)(?!\S)"""
)

// Only rebuild known numeric links. Never forward an arbitrary room URL to an app.
internal fun locationLinks(body: String): List<LocationLink> =
    locationPattern.findAll(body).mapNotNull { match ->
        val legacy = match.groups[1] == null
        val lat = match.groupValues[if (legacy) 3 else 1]
        val lon = match.groupValues[if (legacy) 4 else 2]
        if (lat.toDouble() !in -90.0..90.0 || lon.toDouble() !in -180.0..180.0) return@mapNotNull null
        val label = if (legacy) match.value else "$lat, $lon"
        LocationLink(match.range, "$label · Google Maps", "$MAPS_URL$lat%2C$lon")
    }.toList()
