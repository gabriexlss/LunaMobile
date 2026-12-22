package com.lunamobile.client.discovery

import android.content.Context
import android.content.SharedPreferences
import com.lunamobile.client.protocol.VmRuntimeState
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.withContext
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import java.net.InetSocketAddress
import java.net.Socket

/**
 * Repositório persistente (`SharedPreferences` + JSON) para hosts pareados (LAN/Tailscale)
 * e preferências de streaming do cliente Android.
 */
class HostRepository(
    context: Context,
) {
    private val prefs: SharedPreferences =
        context.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    private val json = Json {
        ignoreUnknownKeys = true
        encodeDefaults = true
    }

    fun loadHosts(): List<SavedHost> {
        val raw = prefs.getString(KEY_HOSTS_JSON, null)
        if (raw.isNullOrBlank()) {
            return if (!prefs.getBoolean(KEY_INITIALIZED, false)) {
                val seeded = defaultStarterHosts()
                saveHosts(seeded)
                seeded
            } else {
                emptyList()
            }
        }
        return runCatching {
            json.decodeFromString<List<SavedHost>>(raw)
        }.getOrElse {
            emptyList()
        }
    }

    fun saveHosts(hosts: List<SavedHost>) {
        val encoded = json.encodeToString(hosts)
        prefs.edit()
            .putBoolean(KEY_INITIALIZED, true)
            .putString(KEY_HOSTS_JSON, encoded)
            .apply()
    }

    fun upsertHost(host: SavedHost): List<SavedHost> {
        val current = loadHosts().toMutableList()
        val index = current.indexOfFirst { it.id == host.id }
        if (index >= 0) {
            current[index] = host
        } else {
            current.add(0, host)
        }
        saveHosts(current)
        return current
    }

    fun removeHost(hostId: String): List<SavedHost> {
        val updated = loadHosts().filterNot { it.id == hostId }
        saveHosts(updated)
        return updated
    }

    /**
     * Atualiza metadados de rede/VM de um host já salvo quando encontrado via mDNS,
     * preservando pareamento, fingerprint e lista de jogos instalados.
     */
    fun mergeDiscoveredIntoSaved(
        currentHosts: List<SavedHost>,
        discovered: DiscoveredHost,
    ): List<SavedHost> {
        if (discovered.hostAddress.isBlank()) return currentHosts
        val isDiscoveredTailscale = NetworkAddressClassifier.isTailscaleIp(discovered.hostAddress)
        val parsedVmState = parseVmState(discovered.vmStateRaw)

        val matchIndex = currentHosts.indexOfFirst { saved ->
            saved.name.equals(discovered.serviceName, ignoreCase = true) ||
                saved.lanAddress == discovered.hostAddress ||
                (saved.tailscaleAddress != null && saved.tailscaleAddress == discovered.hostAddress)
        }
        if (matchIndex < 0) return currentHosts

        val existing = currentHosts[matchIndex]
        val updated = existing.copy(
            lanAddress = if (isDiscoveredTailscale) existing.lanAddress else discovered.hostAddress,
            tailscaleAddress = discovered.tailscaleAddress
                ?: if (isDiscoveredTailscale) discovered.hostAddress else existing.tailscaleAddress,
            controlPort = discovered.port,
            gpuName = discovered.gpuName ?: existing.gpuName,
            vmState = parsedVmState ?: existing.vmState,
            lastSeenEpochMs = System.currentTimeMillis(),
        )
        if (updated == existing) return currentHosts

        val next = currentHosts.toMutableList()
        next[matchIndex] = updated
        saveHosts(next)
        return next
    }

    fun loadStreamPreferences(
        maxRefreshHz: Int,
        supportsHevc: Boolean,
    ): StreamPreferences {
        val raw = prefs.getString(KEY_STREAM_PREFS_JSON, null)
        if (raw.isNullOrBlank()) {
            val defaultFps = if (maxRefreshHz >= 120) 120 else 60
            return StreamPreferences(
                profile = StreamProfile.LanMaxQuality,
                resolution = ResolutionOption.Native,
                targetFps = defaultFps,
                bitrateMbps = 24,
                codecPreference = if (supportsHevc) CodecPreference.Auto else CodecPreference.H264,
                muteHostSpeakers = true,
                showLatencyStats = true,
            )
        }
        val decoded = runCatching {
            json.decodeFromString<StreamPreferences>(raw)
        }.getOrNull() ?: return StreamPreferences()

        val clampedFps = decoded.targetFps.takeIf { it <= maxRefreshHz } ?: 60
        val safeCodec = if (decoded.codecPreference == CodecPreference.Hevc && !supportsHevc) {
            CodecPreference.H264
        } else {
            decoded.codecPreference
        }
        return decoded.copy(
            targetFps = clampedFps,
            bitrateMbps = decoded.bitrateMbps.coerceIn(
                StreamPreferences.MIN_BITRATE_MBPS,
                StreamPreferences.MAX_BITRATE_MBPS,
            ),
            codecPreference = safeCodec,
        )
    }

    fun saveStreamPreferences(preferences: StreamPreferences) {
        val normalized = preferences.copy(
            bitrateMbps = preferences.bitrateMbps.coerceIn(
                StreamPreferences.MIN_BITRATE_MBPS,
                StreamPreferences.MAX_BITRATE_MBPS,
            ),
        )
        prefs.edit()
            .putString(KEY_STREAM_PREFS_JSON, json.encodeToString(normalized))
            .apply()
    }

    private fun parseVmState(raw: String?): VmRuntimeState? = when (raw?.lowercase()) {
        "stopped" -> VmRuntimeState.Stopped
        "starting" -> VmRuntimeState.Starting
        "running_virtual_display" -> VmRuntimeState.RunningVirtualDisplay
        "streaming" -> VmRuntimeState.Streaming
        "grace_hold" -> VmRuntimeState.GraceHold
        else -> null
    }

    companion object {
        private const val PREFS_NAME = "lunamobile_hosts_and_prefs"
        private const val KEY_INITIALIZED = "repository_initialized"
        private const val KEY_HOSTS_JSON = "saved_hosts_json"
        private const val KEY_STREAM_PREFS_JSON = "stream_prefs_json"

        private fun defaultStarterHosts(): List<SavedHost> = listOf(
            SavedHost(
                id = "local-demo",
                name = "PC Principal (Windows 11)",
                lanAddress = "192.168.1.100",
                tailscaleAddress = null,
                gpuName = "GPU D3D11 Auto",
                isPaired = false,
                vmState = VmRuntimeState.Stopped,
                installedGames = listOf(
                    InstalledGameEntry(
                        packageName = "com.android.vending",
                        displayName = "Play Store",
                        category = "Sistema",
                        accentColorHex = 0xFF2DD4BF,
                    ),
                    InstalledGameEntry(
                        packageName = "com.android.chrome",
                        displayName = "Navegador Chrome",
                        category = "App",
                        accentColorHex = 0xFF7C8CFF,
                    ),
                    InstalledGameEntry(
                        packageName = "com.android.settings",
                        displayName = "Configurações",
                        category = "Sistema",
                        accentColorHex = 0xFFA78BFA,
                    ),
                ),
            ),
        )
    }
}

/**
 * Sonda assíncrona TCP medindo latência em `ms` e elegendo automaticamente a rota ativa
 * entre **Wi-Fi Local (LAN)** e **Tailscale Remoto (4G/5G)**.
 */
object HostConnectivityProber {
    private const val LAN_TIMEOUT_MS = 650
    private const val TAILSCALE_TIMEOUT_MS = 1200

    suspend fun probeAllHosts(hosts: List<SavedHost>): Map<String, HostConnectivityStatus> =
        coroutineScope {
            hosts.map { host ->
                async { host.id to probeHost(host) }
            }.awaitAll().toMap()
        }

    suspend fun probeHost(host: SavedHost): HostConnectivityStatus = coroutineScope {
        val (resolvedLan, resolvedTailscale) = NetworkAddressClassifier.resolveEndpoints(
            primaryInput = host.lanAddress,
            tailscaleInput = host.tailscaleAddress,
        )

        val lanDeferred = if (resolvedLan.isNotBlank()) {
            async { tcpConnectLatencyMs(resolvedLan, host.controlPort, LAN_TIMEOUT_MS) }
        } else {
            null
        }
        val tailscaleDeferred = if (!resolvedTailscale.isNullOrBlank()) {
            async { tcpConnectLatencyMs(resolvedTailscale, host.controlPort, TAILSCALE_TIMEOUT_MS) }
        } else {
            null
        }

        val lanMs = lanDeferred?.await()
        val tailscaleMs = tailscaleDeferred?.await()
        val now = System.currentTimeMillis()

        when {
            lanMs != null -> HostConnectivityStatus(
                activeRoute = ActiveRoute.Lan,
                activeAddress = resolvedLan,
                latencyMs = lanMs,
                lanLatencyMs = lanMs,
                tailscaleLatencyMs = tailscaleMs,
                isProbing = false,
                lastCheckedEpochMs = now,
            )

            tailscaleMs != null && !resolvedTailscale.isNullOrBlank() -> HostConnectivityStatus(
                activeRoute = ActiveRoute.Tailscale,
                activeAddress = resolvedTailscale,
                latencyMs = tailscaleMs,
                lanLatencyMs = lanMs,
                tailscaleLatencyMs = tailscaleMs,
                isProbing = false,
                lastCheckedEpochMs = now,
            )

            else -> HostConnectivityStatus(
                activeRoute = ActiveRoute.Offline,
                activeAddress = host.preferredFallbackAddress(),
                latencyMs = null,
                lanLatencyMs = null,
                tailscaleLatencyMs = null,
                isProbing = false,
                lastCheckedEpochMs = now,
            )
        }
    }

    private suspend fun tcpConnectLatencyMs(
        address: String,
        port: Int,
        timeoutMs: Int,
    ): Int? = withContext(Dispatchers.IO) {
        val startNanos = System.nanoTime()
        runCatching {
            Socket().use { socket ->
                socket.tcpNoDelay = true
                socket.connect(InetSocketAddress(address, port), timeoutMs)
            }
            val elapsedMs = ((System.nanoTime() - startNanos) / 1_000_000L).toInt()
            elapsedMs.coerceAtLeast(1)
        }.getOrNull()
    }
}
