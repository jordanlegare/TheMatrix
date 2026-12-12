package org.thematrix.app

import org.thematrix.engine.LocalPhase

sealed interface Inspection {
    data class Local(val after: String = "") : Inspection
    data class Control(val page: Local, val item: LocalItem, val operation: LocalOperation) : Inspection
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

enum class LocalOperation { CANCEL, STOP_SEEDING }

data class LocalItem(
    val id: String,
    val phase: LocalPhase?,
    val completed: ULong,
    val total: ULong,
    val seeding: Boolean
) {
    val active get() = when (phase) {
        LocalPhase.PREPARING, LocalPhase.TRANSFERRING,
        LocalPhase.DISCOVERING, LocalPhase.FALLBACK_PENDING -> true
        else -> false
    }
    val canDownload get() = !active && !seeding && phase != LocalPhase.COMPLETE
    val failed get() = phase == LocalPhase.FAILED || phase == LocalPhase.CANCELLED ||
        phase == LocalPhase.DISCOVERY_FAILED || phase == LocalPhase.UNAVAILABLE
    val fraction get() = if (phase == null || total == 0uL) null
        else (completed.toDouble() / total.toDouble()).toFloat().coerceIn(0f, 1f)

    fun allows(operation: LocalOperation) = when (operation) {
        LocalOperation.CANCEL -> active
        LocalOperation.STOP_SEEDING -> seeding
    }

    fun label(): String {
        val status = when (phase) {
            null -> return "No retained download status"
            LocalPhase.COMPLETE -> "Complete"
            LocalPhase.AVAILABLE -> "Provider available"
            LocalPhase.UNAVAILABLE -> "Unavailable"
            LocalPhase.PREPARING -> "Preparing"
            LocalPhase.DISCOVERING -> "Finding providers"
            LocalPhase.DISCOVERY_FAILED -> "Discovery failed"
            LocalPhase.FALLBACK_PENDING -> "Waiting for fallback"
            LocalPhase.TRANSFERRING -> "Downloading"
            LocalPhase.CANCELLED -> "Cancelled"
            LocalPhase.FAILED -> "Failed"
            LocalPhase.OFFERED -> "Offered"
        }
        return "$status · $completed of $total bytes"
    }
}

sealed interface Inventory {
    data class Local(
        val page: Inspection.Local,
        val items: List<LocalItem>,
        val notice: String? = null
    ) : Inventory {
        val next get() = if (items.size == 64) Inspection.Local(items.last().id) else null
    }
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
        val local: LocalItem,
        val digest: String,
        val providers: List<Provider>,
        val discovered: Int,
        val notice: String? = null
    ) : Inventory
}
