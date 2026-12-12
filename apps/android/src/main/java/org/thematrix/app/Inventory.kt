package org.thematrix.app

sealed interface Inspection {
    data class Page(val offset: UInt = 0u, val refresh: Boolean = false) : Inspection
    data class Detail(val id: String, val offset: UInt) : Inspection
    data class Blocks(val offset: UInt = 0u) : Inspection
    data class SetBlocked(val peer: String, val blocked: Boolean) : Inspection
    data class Action(
        val selection: Detail,
        val digest: String,
        val operation: Operation,
        val provider: String? = null
    ) : Inspection
}

enum class Operation { DISCOVER, DOWNLOAD, CANCEL, STOP_SEEDING }

fun Inspection.Action.validate(currentDigest: String, providers: List<String>) {
    require(digest == currentDigest)
    if (operation == Operation.DOWNLOAD) require(provider != null && provider in providers)
}

data class Provider(val id: String, val route: String, val blocked: Boolean)

sealed interface Inventory {
    data object Loading : Inventory
    data object Unavailable : Inventory
    data class Blocks(val offset: UInt, val peers: List<String>) : Inventory
    data class Changed(val notice: String) : Inventory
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
        val progress: String,
        val digest: String,
        val providers: List<Provider>,
        val discovered: Int,
        val complete: Boolean,
        val failed: Boolean,
        val notice: String? = null,
        val fraction: Float? = null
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
