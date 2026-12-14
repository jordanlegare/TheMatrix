package org.thematrix.app

import org.thematrix.engine.LocalPhase
import org.thematrix.engine.RemoteRecipient

sealed interface Inspection {
    data class Local(val after: String = "", val filter: TransferFilter = TransferFilter.ALL,
        val recipientOffset: UInt? = null) : Inspection
    data class Control(val page: Local, val item: LocalItem, val operation: LocalOperation) : Inspection
    data class Page(val offset: UInt = 0u, val refresh: Boolean = false,
        val peerOffset: UInt? = null) : Inspection
    data class Detail(
        val id: String,
        val offset: UInt,
        val localPage: Local? = null,
        val providerOffset: Int = 0
    ) : Inspection {
        fun back(): Inspection = localPage ?: Page(offset)
    }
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

fun Inspection.Action.matchesOffer(currentDigest: String, providers: List<String>) =
    digest == currentDigest && (operation != Operation.DOWNLOAD || (provider != null && provider in providers))

data class Provider(val id: String, val route: String, val blocked: Boolean, val discovered: Boolean = false)

const val PROVIDER_PAGE_SIZE = 8

fun Inspection.Detail.forProviderCount(count: Int): Inspection.Detail =
    if (providerOffset in 0 until count) this else copy(providerOffset = 0)

enum class TransferFilter(val title: String) {
    ALL("All"), ACTIVE("Active"), RETRY("Needs attention"), COMPLETE("Complete"), SEEDING("Seeding");

    fun matches(row: LocalItem) = when (this) {
        ALL -> true
        ACTIVE -> row.active
        RETRY -> row.failed && row.canDownload
        COMPLETE -> row.phase == LocalPhase.COMPLETE
        SEEDING -> row.seeding
    }
}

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

    fun allows(operation: Operation) = when (operation) {
        Operation.DOWNLOAD, Operation.DISCOVER -> canDownload
        Operation.CANCEL -> active
        Operation.STOP_SEEDING -> seeding
    }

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
        val notice: String? = null,
        val recipients: List<RemoteRecipient> = emptyList()
    ) : Inventory {
        val visible get() = items.filter(page.filter::matches)
        val next get() = if (items.size == 64) page.copy(after = items.last().id) else null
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
        val requestedRefresh: Boolean,
        val labels: Map<String, String> = emptyMap(),
        val peerOffset: UInt? = null,
        val peers: List<Provider> = emptyList(),
        val publishedRoutes: UInt? = null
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
    ) : Inventory {
        val previousProviders get() = if (selection.providerOffset > 0)
            selection.copy(providerOffset = (selection.providerOffset - PROVIDER_PAGE_SIZE).coerceAtLeast(0))
            else null
        val nextProviders get() = if (providers.isNotEmpty() && selection.providerOffset + providers.size < providerCount)
            selection.copy(providerOffset = selection.providerOffset + providers.size) else null

        fun allows(request: Inspection.Action): Boolean {
            if (selection != request.selection || digest != request.digest) return false
            if (!local.allows(request.operation)) return false
            return request.operation != Operation.DOWNLOAD ||
                providers.any { it.id == request.provider && !it.blocked }
        }
    }
}

internal fun Inventory.canExport(item: LocalItem): Boolean {
    if (item.phase != LocalPhase.COMPLETE || item.completed != item.total) return false
    return when (this) {
        is Inventory.Local -> item in visible
        is Inventory.Detail -> selection.id == item.id && local == item
        else -> false
    }
}
