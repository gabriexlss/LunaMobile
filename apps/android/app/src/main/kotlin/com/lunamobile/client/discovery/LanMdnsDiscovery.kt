package com.lunamobile.client.discovery

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import com.lunamobile.client.protocol.LunaProtocolConstants
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.net.Inet4Address
import java.net.InetAddress
import java.util.ArrayDeque
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Host LunaMobile descoberto na rede local via mDNS (`_lunamobile._tcp.`).
 */
data class DiscoveredHost(
    val serviceName: String,
    val hostAddress: String,
    val port: Int = LunaProtocolConstants.DEFAULT_CONTROL_PORT,
    val attributes: Map<String, String> = emptyMap(),
) {
    val tailscaleAddress: String?
        get() = attributes["tailscale_ip"]?.takeIf { NetworkAddressClassifier.isTailscaleIp(it) }
            ?: hostAddress.takeIf { NetworkAddressClassifier.isTailscaleIp(it) }

    val gpuName: String?
        get() = attributes["gpu"]?.takeIf { it.isNotBlank() }

    val vmStateRaw: String?
        get() = attributes["vm_state"]?.takeIf { it.isNotBlank() }
}

/**
 * Descoberta mDNS LAN via `NsdManager` + `WifiManager.MulticastLock`, com resolução
 * completa em API 34+ (`registerServiceInfoCallback`) e fila serializada com retry
 * em API 29..33 (`resolveService`).
 */
class LanMdnsDiscovery(
    context: Context,
) {
    private val appContext = context.applicationContext
    private val nsdManager: NsdManager? =
        appContext.getSystemService(Context.NSD_SERVICE) as? NsdManager
    private val wifiManager: WifiManager? =
        appContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager

    private val mainHandler = Handler(Looper.getMainLooper())
    private val callbackExecutor = Executor { command -> mainHandler.post(command) }

    private val hostsLock = Any()
    private val resolvedHosts = LinkedHashMap<String, DiscoveredHost>()

    private val _hosts = MutableStateFlow<List<DiscoveredHost>>(emptyList())
    val hosts: StateFlow<List<DiscoveredHost>> = _hosts.asStateFlow()

    private val _isDiscovering = MutableStateFlow(false)
    val isDiscovering: StateFlow<Boolean> = _isDiscovering.asStateFlow()

    private var multicastLock: WifiManager.MulticastLock? = null
    private var discoveryListener: NsdManager.DiscoveryListener? = null

    // API 34+ callbacks por nome de serviço para cancelamento limpo
    private val serviceInfoCallbacks = mutableMapOf<String, Any>()

    // Fila serializada para API 29..33 onde `NsdManager.resolveService` não permite concorrência
    private val resolveQueue = ArrayDeque<Pair<NsdServiceInfo, Int>>()
    private val isResolvingLegacy = AtomicBoolean(false)

    fun startDiscovery() {
        if (discoveryListener != null) return
        val manager = nsdManager ?: return

        acquireMulticastLock()
        val listener = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(serviceType: String) {
                _isDiscovering.value = true
            }

            override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                if (serviceInfo.serviceType?.contains("_lunamobile") != true) return
                val serviceName = serviceInfo.serviceName ?: return

                // Registra placeholder imediatamente para resposta rápida na UI enquanto resolve IP/TXT
                upsertHostIfMissing(
                    DiscoveredHost(
                        serviceName = serviceName,
                        hostAddress = "",
                        port = serviceInfo.port.takeIf { it > 0 }
                            ?: LunaProtocolConstants.DEFAULT_CONTROL_PORT,
                    ),
                )

                resolveDiscoveredService(manager, serviceInfo)
            }

            override fun onServiceLost(serviceInfo: NsdServiceInfo) {
                val lostName = serviceInfo.serviceName ?: return
                unregisterServiceCallback(manager, lostName)
                synchronized(hostsLock) {
                    resolvedHosts.remove(lostName)
                    _hosts.value = resolvedHosts.values.toList()
                }
            }

            override fun onDiscoveryStopped(serviceType: String) {
                _isDiscovering.value = false
                releaseMulticastLock()
            }

            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                _isDiscovering.value = false
                stopDiscovery()
            }

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {
                _isDiscovering.value = false
                releaseMulticastLock()
            }
        }

        discoveryListener = listener
        runCatching {
            manager.discoverServices(SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, listener)
        }.onFailure {
            discoveryListener = null
            _isDiscovering.value = false
            releaseMulticastLock()
        }
    }

    fun stopDiscovery() {
        val manager = nsdManager
        val listener = discoveryListener
        discoveryListener = null
        _isDiscovering.value = false

        if (manager != null) {
            unregisterAllServiceCallbacks(manager)
            if (listener != null) {
                runCatching { manager.stopServiceDiscovery(listener) }
            }
        }

        synchronized(resolveQueue) {
            resolveQueue.clear()
        }
        isResolvingLegacy.set(false)
        releaseMulticastLock()
    }

    fun restartDiscovery() {
        stopDiscovery()
        synchronized(hostsLock) {
            resolvedHosts.clear()
            _hosts.value = emptyList()
        }
        startDiscovery()
    }

    private fun resolveDiscoveredService(manager: NsdManager, serviceInfo: NsdServiceInfo) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            registerApi34Callback(manager, serviceInfo)
        } else {
            enqueueLegacyResolve(manager, serviceInfo, attempt = 0)
        }
    }

    private fun registerApi34Callback(manager: NsdManager, serviceInfo: NsdServiceInfo) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.UPSIDE_DOWN_CAKE) return
        val serviceName = serviceInfo.serviceName ?: return
        unregisterServiceCallback(manager, serviceName)

        val callback = object : NsdManager.ServiceInfoCallback {
            override fun onServiceInfoCallbackRegistrationFailed(errorCode: Int) {
                synchronized(serviceInfoCallbacks) {
                    serviceInfoCallbacks.remove(serviceName)
                }
            }

            override fun onServiceUpdated(updatedInfo: NsdServiceInfo) {
                val resolvedIp = selectPreferredAddress(updatedInfo.hostAddresses)
                val attrs = extractAttributes(updatedInfo)
                upsertHost(
                    DiscoveredHost(
                        serviceName = updatedInfo.serviceName ?: serviceName,
                        hostAddress = resolvedIp,
                        port = updatedInfo.port.takeIf { it > 0 }
                            ?: LunaProtocolConstants.DEFAULT_CONTROL_PORT,
                        attributes = attrs,
                    ),
                )
            }

            override fun onServiceLost() {
                synchronized(hostsLock) {
                    resolvedHosts.remove(serviceName)
                    _hosts.value = resolvedHosts.values.toList()
                }
            }

            override fun onServiceInfoCallbackUnregistered() {
                synchronized(serviceInfoCallbacks) {
                    serviceInfoCallbacks.remove(serviceName)
                }
            }
        }

        synchronized(serviceInfoCallbacks) {
            serviceInfoCallbacks[serviceName] = callback
        }
        runCatching {
            manager.registerServiceInfoCallback(serviceInfo, callbackExecutor, callback)
        }.onFailure {
            synchronized(serviceInfoCallbacks) {
                serviceInfoCallbacks.remove(serviceName)
            }
        }
    }

    private fun enqueueLegacyResolve(
        manager: NsdManager,
        serviceInfo: NsdServiceInfo,
        attempt: Int,
    ) {
        synchronized(resolveQueue) {
            resolveQueue.addLast(serviceInfo to attempt)
        }
        drainLegacyResolveQueue(manager)
    }

    private fun drainLegacyResolveQueue(manager: NsdManager) {
        if (!isResolvingLegacy.compareAndSet(false, true)) return
        val next = synchronized(resolveQueue) {
            if (resolveQueue.isEmpty()) null else resolveQueue.removeFirst()
        }
        if (next == null) {
            isResolvingLegacy.set(false)
            return
        }

        val (serviceInfo, attempt) = next
        @Suppress("DEPRECATION")
        runCatching {
            manager.resolveService(
                serviceInfo,
                object : NsdManager.ResolveListener {
                    override fun onResolveFailed(failedInfo: NsdServiceInfo, errorCode: Int) {
                        isResolvingLegacy.set(false)
                        if (errorCode == NsdManager.FAILURE_ALREADY_ACTIVE && attempt < MAX_RESOLVE_RETRIES) {
                            mainHandler.postDelayed(
                                { enqueueLegacyResolve(manager, failedInfo, attempt + 1) },
                                RESOLVE_RETRY_DELAY_MS * (attempt + 1),
                            )
                        } else {
                            drainLegacyResolveQueue(manager)
                        }
                    }

                    override fun onServiceResolved(resolvedInfo: NsdServiceInfo) {
                        isResolvingLegacy.set(false)
                        val hostAddress = resolvedInfo.host?.hostAddress.orEmpty()
                        val attrs = extractAttributes(resolvedInfo)
                        upsertHost(
                            DiscoveredHost(
                                serviceName = resolvedInfo.serviceName
                                    ?: serviceInfo.serviceName
                                    ?: "Host LunaMobile",
                                hostAddress = hostAddress,
                                port = resolvedInfo.port.takeIf { it > 0 }
                                    ?: LunaProtocolConstants.DEFAULT_CONTROL_PORT,
                                attributes = attrs,
                            ),
                        )
                        drainLegacyResolveQueue(manager)
                    }
                },
            )
        }.onFailure {
            isResolvingLegacy.set(false)
            drainLegacyResolveQueue(manager)
        }
    }

    private fun unregisterServiceCallback(manager: NsdManager, serviceName: String) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.UPSIDE_DOWN_CAKE) return
        val callback = synchronized(serviceInfoCallbacks) {
            serviceInfoCallbacks.remove(serviceName)
        } as? NsdManager.ServiceInfoCallback ?: return
        runCatching { manager.unregisterServiceInfoCallback(callback) }
    }

    private fun unregisterAllServiceCallbacks(manager: NsdManager) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.UPSIDE_DOWN_CAKE) return
        val callbacks = synchronized(serviceInfoCallbacks) {
            serviceInfoCallbacks.values.toList().also { serviceInfoCallbacks.clear() }
        }
        callbacks.forEach { raw ->
            val cb = raw as? NsdManager.ServiceInfoCallback ?: return@forEach
            runCatching { manager.unregisterServiceInfoCallback(cb) }
        }
    }

    private fun selectPreferredAddress(addresses: List<InetAddress>): String {
        val ipv4Lan = addresses.firstOrNull { addr ->
            addr is Inet4Address &&
                !addr.isLoopbackAddress &&
                addr.hostAddress?.let(NetworkAddressClassifier::isTailscaleIp) == false
        }
        val ipv4Any = addresses.firstOrNull { it is Inet4Address && !it.isLoopbackAddress }
        val fallback = addresses.firstOrNull { !it.isLoopbackAddress }
        return (ipv4Lan ?: ipv4Any ?: fallback)?.hostAddress.orEmpty()
    }

    private fun extractAttributes(serviceInfo: NsdServiceInfo): Map<String, String> =
        runCatching {
            serviceInfo.attributes.entries.mapNotNull { (key, rawValue) ->
                val value = rawValue?.decodeToString()?.trim() ?: return@mapNotNull null
                key.lowercase() to value
            }.toMap()
        }.getOrDefault(emptyMap())

    private fun upsertHostIfMissing(host: DiscoveredHost) {
        synchronized(hostsLock) {
            if (!resolvedHosts.containsKey(host.serviceName)) {
                resolvedHosts[host.serviceName] = host
                _hosts.value = resolvedHosts.values.toList()
            }
        }
    }

    private fun upsertHost(host: DiscoveredHost) {
        synchronized(hostsLock) {
            resolvedHosts[host.serviceName] = host
            _hosts.value = resolvedHosts.values.toList()
        }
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
        private const val MAX_RESOLVE_RETRIES = 3
        private const val RESOLVE_RETRY_DELAY_MS = 250L
    }
}
