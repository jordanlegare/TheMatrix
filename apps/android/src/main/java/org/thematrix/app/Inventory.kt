package org.thematrix.app

sealed interface Inspection {
    data class Page(val offset: UInt = 0u, val refresh: Boolean = false) : Inspection
    data class Detail(val id: String, val offset: UInt) : Inspection
}

sealed interface Inventory {
    data object Loading : Inventory
    data object Unavailable : Inventory
    data class Page(
        val connections: ULong,
        val entries: ULong,
        val offset: UInt,
        val ids: List<String>,
        val requestedRefresh: Boolean
    ) : Inventory {
        val previous get() = offset.coerceAtLeast(64u) - 64u
        val next get() = if (ids.size == 64 && offset <= UInt.MAX_VALUE - 64u) offset + 64u else null
    }
    data class Detail(
        val selection: Inspection.Detail,
        val size: ULong,
        val providerCount: Int,
        val seeding: Boolean,
        val progress: String
    ) : Inventory
}

fun progressLabel(completed: ULong, total: ULong, complete: Boolean, failed: Boolean): String {
    val state = when {
        failed -> "Failed, cancelled or unavailable"
        complete -> "Complete"
        else -> "Incomplete"
    }
    return "$state · $completed of $total bytes"
}
