package com.lunamobile.client.capabilities

import android.content.Context
import android.hardware.display.DisplayManager
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.util.DisplayMetrics
import android.view.Display
import android.view.WindowManager
import com.lunamobile.client.protocol.ClientCapabilities
import com.lunamobile.client.protocol.VideoCodecId
import kotlin.math.roundToInt

/**
 * Resultado completo da detecção de capacidades de tela e vídeo do aparelho Android.
 */
data class DeviceMediaCapabilities(
    val capabilities: ClientCapabilities,
    val hardwareDecodersByCodec: Map<VideoCodecId, List<String>>,
    val supportedRefreshRatesHz: List<Int>,
)

/**
 * Detecta resolução útil real, `densityDpi`, taxas de atualização suportadas (60/90/120/144 Hz)
 * e decoders de hardware H.264/HEVC via `MediaCodecList` (Snapdragon, MediaTek, Exynos, Tensor).
 *
 * Compatível com `minSdk = 29` (Android 10+) e caminho otimizado `FEATURE_LowLatency` em `API 30+`.
 */
object ClientCapabilitiesDetector {
    private val KNOWN_HW_PREFIXES = listOf(
        "c2.qti.",
        "omx.qcom.",
        "c2.mtk.",
        "omx.mtk.",
        "c2.exynos.",
        "omx.exynos.",
        "c2.google.",
        "c2.unisoc.",
        "omx.sprd.",
        "omx.hisi.",
        "c2.kirin.",
        "omx.rk.",
    )

    fun detect(context: Context, preferLandscape: Boolean = true): ClientCapabilities =
        detectDetailed(context, preferLandscape).capabilities

    fun detectDetailed(
        context: Context,
        preferLandscape: Boolean = true,
    ): DeviceMediaCapabilities {
        val windowManager = context.getSystemService(Context.WINDOW_SERVICE) as WindowManager
        val display = resolveDisplay(context, windowManager)

        val (rawWidth, rawHeight) = readUsableViewport(windowManager, display)
        val viewportWidth = if (preferLandscape) maxOf(rawWidth, rawHeight) else rawWidth
        val viewportHeight = if (preferLandscape) minOf(rawWidth, rawHeight) else rawHeight

        val densityDpi = context.resources.displayMetrics.densityDpi.coerceIn(1, 0xFFFF)
        val refreshRates = readSupportedRefreshRates(display)
        val maxRefreshHz = (refreshRates.maxOrNull() ?: 60).coerceIn(1, 0xFFFF)

        val codecScan = scanHardwareVideoDecoders()
        val supportedCodecs = buildList {
            if (codecScan.hwDecoders.containsKey(VideoCodecId.H264)) {
                add(VideoCodecId.H264)
            }
            if (codecScan.hwDecoders.containsKey(VideoCodecId.Hevc)) {
                add(VideoCodecId.Hevc)
            }
            if (isEmpty()) {
                add(VideoCodecId.H264)
            }
        }

        val model = listOfNotNull(
            Build.MANUFACTURER?.takeIf { it.isNotBlank() },
            Build.MODEL?.takeIf { it.isNotBlank() },
        ).joinToString(" ").ifBlank { "Android Device" }

        val capabilities = ClientCapabilities(
            deviceModel = model,
            androidSdkInt = Build.VERSION.SDK_INT,
            viewportWidth = viewportWidth.coerceIn(1, 0xFFFF),
            viewportHeight = viewportHeight.coerceIn(1, 0xFFFF),
            densityDpi = densityDpi,
            maxRefreshHz = maxRefreshHz,
            supportedCodecs = supportedCodecs,
            supportsLowLatencyMediacodec = codecScan.supportsLowLatency,
        )

        return DeviceMediaCapabilities(
            capabilities = capabilities,
            hardwareDecodersByCodec = codecScan.hwDecoders,
            supportedRefreshRatesHz = refreshRates,
        )
    }

    private fun resolveDisplay(context: Context, windowManager: WindowManager): Display? {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            try {
                return context.display
            } catch (_: UnsupportedOperationException) {
                // Contexto de Application não possui display associado; recorre ao DisplayManager.
            }
        }
        val displayManager = context.getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
        val primary = displayManager?.getDisplay(Display.DEFAULT_DISPLAY)
        if (primary != null) {
            return primary
        }
        @Suppress("DEPRECATION")
        return windowManager.defaultDisplay
    }

    private fun readUsableViewport(
        windowManager: WindowManager,
        display: Display?,
    ): Pair<Int, Int> {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val metrics = windowManager.currentWindowMetrics
            val bounds = metrics.bounds
            return bounds.width().coerceAtLeast(1) to bounds.height().coerceAtLeast(1)
        }
        val dm = DisplayMetrics()
        if (display != null) {
            @Suppress("DEPRECATION")
            display.getRealMetrics(dm)
            if (dm.widthPixels > 0 && dm.heightPixels > 0) {
                return dm.widthPixels to dm.heightPixels
            }
        }
        return 1920 to 1080
    }

    private fun readSupportedRefreshRates(display: Display?): List<Int> {
        if (display == null) return listOf(60)
        val rates = display.supportedModes
            .map { it.refreshRate.roundToInt() }
            .filter { it >= 30 }
            .distinct()
            .sorted()
        return if (rates.isEmpty()) listOf(60) else rates
    }

    private data class CodecScanResult(
        val hwDecoders: Map<VideoCodecId, List<String>>,
        val supportsLowLatency: Boolean,
    )

    private fun scanHardwareVideoDecoders(): CodecScanResult {
        val codecList = MediaCodecList(MediaCodecList.REGULAR_CODECS)
        val avcNames = mutableListOf<String>()
        val hevcNames = mutableListOf<String>()
        var supportsLowLatency = false

        for (info in codecList.codecInfos) {
            if (info.isEncoder) continue
            if (!isHardwareDecoder(info)) continue

            for (mime in info.supportedTypes) {
                val codecId = when {
                    mime.equals(MediaFormat.MIMETYPE_VIDEO_AVC, ignoreCase = true) ->
                        VideoCodecId.H264
                    mime.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, ignoreCase = true) ->
                        VideoCodecId.Hevc
                    else -> null
                } ?: continue

                when (codecId) {
                    VideoCodecId.H264 -> avcNames.add(info.name)
                    VideoCodecId.Hevc -> hevcNames.add(info.name)
                }

                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    val caps = runCatching { info.getCapabilitiesForType(mime) }.getOrNull()
                    if (caps?.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency) == true) {
                        supportsLowLatency = true
                    }
                }
            }
        }

        val map = buildMap {
            if (avcNames.isNotEmpty()) put(VideoCodecId.H264, avcNames)
            if (hevcNames.isNotEmpty()) put(VideoCodecId.Hevc, hevcNames)
        }
        return CodecScanResult(hwDecoders = map, supportsLowLatency = supportsLowLatency)
    }

    private fun isHardwareDecoder(info: MediaCodecInfo): Boolean {
        if (info.isSoftwareOnly) return false
        if (info.isHardwareAccelerated) return true
        val lowerName = info.name.lowercase()
        return KNOWN_HW_PREFIXES.any { lowerName.startsWith(it) }
    }
}
