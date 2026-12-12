package org.thematrix.app

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.conflate

data class Link(val generation: Long, val label: String, val metered: Boolean)

fun Context.defaultLinks() = callbackFlow<Link> {
    val manager = checkNotNull(getSystemService(ConnectivityManager::class.java))
    val callback = object : ConnectivityManager.NetworkCallback() {
        private var active: Network? = null
        private var generation = 0L

        override fun onAvailable(network: Network) {
            active = network
            generation++
        }

        override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
            if (active != network) return
            val label = when {
                caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN) -> "VPN"
                caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "Wi-Fi"
                caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "Cellular"
                else -> "Network"
            }
            trySend(Link(generation, label, !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)))
        }

        override fun onLost(network: Network) {
            if (active == network) {
                active = null
                trySend(Link(generation, "Offline", true))
            }
        }
    }
    try {
        manager.registerDefaultNetworkCallback(callback)
    } catch (_: RuntimeException) {
        close()
        return@callbackFlow
    }
    awaitClose { manager.unregisterNetworkCallback(callback) }
}.conflate()
