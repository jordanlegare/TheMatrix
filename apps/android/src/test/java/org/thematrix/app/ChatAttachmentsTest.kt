package org.thematrix.app

import org.junit.Assert.assertEquals
import org.junit.Test

class ChatAttachmentsTest {
    private val maps = "https://www.google.com/maps/search/?api=1&query="

    @Test fun preciseCoordinatesKeepOrderAndSigns() {
        assertEquals("Location: ${maps}45.501689%2C-73.567256", coordinateText(45.501689, -73.567256, true))
    }

    @Test fun approximateCoordinatesAreLabelledAndRounded() {
        assertEquals("Approximate location: ${maps}45.50%2C-73.57", coordinateText(45.501689, -73.567256, false))
    }

    @Test fun linkTargetsUseOnlyDisplayedPrecision() {
        val draft = appendCoordinates("Meet here", coordinateText(45.501689, -73.567256, false))
        val link = locationLinks(draft).single()
        assertEquals("${maps}45.50%2C-73.57", link.url)
        assertEquals(link.url, draft.substring(link.range))
        assertEquals("45.50, -73.57 · Google Maps", link.label)
    }

    @Test fun legacyAndNewLocationsStayInOrder() {
        val body = "Location: -90.000000, 180.000000\n" + coordinateText(0.0, -0.25, true)
        assertEquals(listOf("${maps}-90.000000%2C180.000000", "${maps}0.000000%2C-0.250000"),
            locationLinks(body).map { it.url })
    }

    @Test fun rejectsInvalidOrUntrustedLinks() {
        for (body in listOf("${maps}90.1%2C0", "${maps}0,-181", "${maps}1,2&redirect=other",
            "${maps}NaN,2", "Location: 100, 20", "https://example.org/${maps}1,2",
            "${maps}1,2#fragment", "https://www.google.com.example.org/maps/search/?api=1&query=1,2")) {
            assertEquals(body, emptyList<LocationLink>(), locationLinks(body))
        }
    }

    @Test fun preservesDraft() {
        assertEquals("Meet here\npoint", appendCoordinates("Meet here", "point"))
        assertEquals("point", appendCoordinates("", "point"))
    }

    @Test(expected = IllegalArgumentException::class)
    fun rejectInvalidFix() {
        coordinateText(Double.NaN, 0.0, false)
    }
}
