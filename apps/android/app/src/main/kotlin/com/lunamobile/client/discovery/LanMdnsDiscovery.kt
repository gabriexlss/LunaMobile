package com.lunamobile.client.discovery

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import com.lunamobile.client.protocol.LunaProtocolConstants
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Host LunaMobile descoberto na rede local via mDNS (`_lunamobile._tcp.`).
 */
data class DiscoveredHost(
    val serviceName: String,
    val hostAddress: String,
    val port: Int = LunaProtocolConstants.DEFAULT_CONTROL_PORT,
    val attributes: Map<String, String> = emptyMap(),
)

/**
 * Descoberta mDNS LAN via `NsdManager` + `WifiManager.MulticastLock`.
 * Esqueleto pronto para `@worker-android-ui` evoluir na Onda 1 (resolução completa API 34+ e retry).
 */
class LanMdnsDiscovery(
    context: Context,
) {
    private val appContext = context.applicationContext
    private val nsdManager: NsdManager? =
        appContext.getSystemService(Context.NSD_SERVICE) as? NsdManager
    private val wifiManager: WifiManager? =
        appContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager

    private val _hosts = MutableStateFlow<List<DiscoveredHost>>(emptyList())
    val hosts: StateFlow<List<DiscoveredHost>> = _hosts.asStateFlow()

    private var multicastLock: WifiManager.MulticastLock? = null
    private var discoveryListener: NsdManager.DiscoveryListener? = null

    fun startDiscovery() {
        if (discoveryListener != null) return
        val manager = nsdManager ?: return

        acquireMulticastLock()
        val listener = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(serviceType: String) = Unit

            override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                if (serviceInfo.serviceType?.contains("_lunamobile") != true) return
                // Resolução detalhada de IP/TXT será completada na Onda 1 (`@worker-android-ui`),
                // usando ServiceInfoCallback em API 34+ e ResolveListener em API 29..33.
                val placeholder = DiscoveredHost(
                    serviceName = serviceInfo.serviceName ?: "Host LunaMobile",
                    hostAddress = "",
                    port = serviceInfo.port.takeIf { it > 0 }
                        ?: LunaProtocolConstants.DEFAULT_CONTROL_PORT,
                )
                if (_hosts.value.none { it.serviceName == placeholder.serviceName }) {
                    _hosts.value = _hosts.value + placeholder
                }
            }

            override fun onServiceLost(serviceInfo: NsdServiceInfo) {
                val lostName = serviceInfo.serviceName ?: return
                _hosts.value = _hosts.value.filterNot { it.serviceName == lostName }
            }

            override fun onDiscoveryStopped(serviceType: String) {
                releaseMulticastLock()
            }

            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                stopDiscovery()
            }

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {
                releaseMulticastLock()
            }
        }

        discoveryListener = listener
        runCatching {
            manager.discoverServices(SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, listener)
        }.onFailure {
            discoveryListener = null
            releaseMulticastLock()
        }
    }

    fun stopDiscovery() {
        val listener = discoveryListener
        discoveryListener = null
        if (listener != null) {
            runCatching { nsdManager?.stopServiceDiscovery(listener) }
        }
        releaseMulticastLock()
    }

    private fun acquireMulticastLock() {
        val lock = multicastLock ?: wifiManager
            ?.createMulticastLock("lunamobile_mdns_lock")
            ?.apply { setReferenceCounted(false) }
            .also { multicastLock = it }
        if (lock != null && !lock.isHeld) {
            runCatching { lock.acquire() }
        }
    }

    private fun releaseMulticastLock() {
        val lock = multicastLock
        if (lock != null && lock.isHeld) {
            runCatching { lock.release() }
        }
    }

    companion object {
        const val SERVICE_TYPE = "_lunamobile._tcp."
    }
}
