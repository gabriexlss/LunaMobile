package com.lunamobile.client.ui

import android.content.Context
import android.content.Intent
import com.lunamobile.client.discovery.ActiveRoute
import com.lunamobile.client.discovery.CodecPreference
import com.lunamobile.client.discovery.HostConnectivityStatus
import com.lunamobile.client.discovery.NetworkAddressClassifier
import com.lunamobile.client.discovery.ResolutionOption
import com.lunamobile.client.discovery.SavedHost
import com.lunamobile.client.discovery.StreamPreferences
import com.lunamobile.client.discovery.StreamProfile
import com.lunamobile.client.protocol.ClientCapabilities
import com.lunamobile.client.protocol.VideoCodecId
import com.lunamobile.client.stream.StreamActivity
import com.lunamobile.client.stream.StreamLaunchArgs

/**
 * Extras adicionais anexados ao `Intent` de `StreamActivity` sem modificar o contrato base.
 */
object LunaLaunchExtras {
    const val EXTRA_LAUNCH_PACKAGE = "extra_launch_package"
    const val EXTRA_SHOW_LATENCY_STATS = "extra_show_latency_stats"
    const val EXTRA_ROUTE_TYPE = "extra_route_type"
    const val EXTRA_IS_TAILSCALE_ROUTE = "extra_is_tailscale_route"
    const val EXTRA_PROFILE_NAME = "extra_profile_name"
}

/**
 * Lógica pura de resolução de perfil, dimensões, FPS e codec conforme hardware real do aparelho.
 */
object StreamConfigResolver {
    val ALL_FPS_OPTIONS = listOf(60, 90, 120, 144)

    fun resolveDimensions(
        option: ResolutionOption,
        capabilities: ClientCapabilities,
    ): Pair<Int, Int> = when (option) {
        ResolutionOption.Native -> capabilities.viewportWidth to capabilities.viewportHeight
        ResolutionOption.FhdPlus -> 2340 to 1080
        ResolutionOption.HdPlus -> 1560 to 720
    }

    fun highestSupportedFps(maxRefreshHz: Int): Int =
        ALL_FPS_OPTIONS.lastOrNull { it <= maxRefreshHz } ?: 60

    fun isFpsSupported(fps: Int, maxRefreshHz: Int): Boolean =
        fps == 60 || maxRefreshHz >= fps

    fun resolveEffectiveCodec(
        preference: CodecPreference,
        profile: StreamProfile,
        activeRoute: ActiveRoute,
        capabilities: ClientCapabilities,
    ): VideoCodecId {
        val supportsHevc = capabilities.supportedCodecs.contains(VideoCodecId.Hevc)
        return when (preference) {
            CodecPreference.H264 -> VideoCodecId.H264
            CodecPreference.Hevc -> if (supportsHevc) VideoCodecId.Hevc else VideoCodecId.H264
            CodecPreference.Auto -> when {
                supportsHevc && (
                    activeRoute == ActiveRoute.Tailscale ||
                        profile == StreamProfile.CellularTailscaleHevc ||
                        capabilities.supportsLowLatencyMediacodec
                    ) -> VideoCodecId.Hevc
                else -> VideoCodecId.H264
            }
        }
    }

    fun applyProfilePreset(
        current: StreamPreferences,
        profile: StreamProfile,
        maxRefreshHz: Int,
        supportsHevc: Boolean,
    ): StreamPreferences = when (profile) {
        StreamProfile.LanMaxQuality -> current.copy(
            profile = StreamProfile.LanMaxQuality,
            resolution = ResolutionOption.Native,
            targetFps = highestSupportedFps(maxRefreshHz),
            bitrateMbps = 32,
            codecPreference = if (supportsHevc) CodecPreference.Auto else CodecPreference.H264,
        )

        StreamProfile.CellularTailscaleHevc -> current.copy(
            profile = StreamProfile.CellularTailscaleHevc,
            resolution = ResolutionOption.HdPlus,
            targetFps = 60,
            bitrateMbps = 8,
            codecPreference = if (supportsHevc) CodecPreference.Hevc else CodecPreference.H264,
        )
    }

    fun buildStreamIntent(
        context: Context,
        host: SavedHost,
        status: HostConnectivityStatus?,
        prefs: StreamPreferences,
        capabilities: ClientCapabilities,
        launchPackage: String? = null,
    ): Intent {
        val targetAddress = status?.activeAddress?.takeIf { it.isNotBlank() }
            ?: host.preferredFallbackAddress()
        val effectiveRoute = status?.activeRoute
            ?.takeIf { it != ActiveRoute.Offline }
            ?: NetworkAddressClassifier.classifyAddress(targetAddress)
        val (targetWidth, targetHeight) = resolveDimensions(prefs.resolution, capabilities)
        val effectiveFps = if (isFpsSupported(prefs.targetFps, capabilities.maxRefreshHz)) {
            prefs.targetFps
        } else {
            highestSupportedFps(capabilities.maxRefreshHz)
        }
        val effectiveCodec = resolveEffectiveCodec(
            preference = prefs.codecPreference,
            profile = prefs.profile,
            activeRoute = effectiveRoute,
            capabilities = capabilities,
        )

        val baseIntent = StreamActivity.createIntent(
            context = context,
            args = StreamLaunchArgs(
                hostAddress = targetAddress,
                hostName = host.name,
                controlPort = host.controlPort,
                mediaUdpPort = host.mediaUdpPort,
                targetWidth = targetWidth,
                targetHeight = targetHeight,
                targetFps = effectiveFps,
                bitrateKbps = prefs.bitrateMbps * 1000,
                codec = effectiveCodec,
                muteHostSpeakers = prefs.muteHostSpeakers,
                certFingerprintSha256 = host.certFingerprintSha256,
                tailscaleAddress = host.tailscaleAddress,
                launchPackage = launchPackage?.takeIf { it.isNotBlank() },
                targetDpi = capabilities.densityDpi,
                showLatencyStats = prefs.showLatencyStats,
            ),
        )
        return baseIntent.apply {
            if (!launchPackage.isNullOrBlank()) {
                putExtra(LunaLaunchExtras.EXTRA_LAUNCH_PACKAGE, launchPackage)
            }
            putExtra(LunaLaunchExtras.EXTRA_SHOW_LATENCY_STATS, prefs.showLatencyStats)
            putExtra(LunaLaunchExtras.EXTRA_ROUTE_TYPE, effectiveRoute.name)
            putExtra(
                LunaLaunchExtras.EXTRA_IS_TAILSCALE_ROUTE,
                effectiveRoute == ActiveRoute.Tailscale ||
                    NetworkAddressClassifier.isTailscaleIp(targetAddress),
            )
            putExtra(LunaLaunchExtras.EXTRA_PROFILE_NAME, prefs.profile.name)
        }
    }
}
