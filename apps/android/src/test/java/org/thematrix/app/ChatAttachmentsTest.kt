package org.thematrix.app

import org.junit.Assert.assertEquals
import org.junit.Test

class ChatAttachmentsTest {
    @Test fun preciseCoordinatesKeepOrderAndSigns() {
        assertEquals("Location: 45.501689, -73.567256", coordinateText(45.501689, -73.567256, true))
    }

    @Test fun approximateCoordinatesAreLabelledAndRounded() {
        assertEquals("Approximate location: 45.50, -73.57", coordinateText(45.501689, -73.567256, false))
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
