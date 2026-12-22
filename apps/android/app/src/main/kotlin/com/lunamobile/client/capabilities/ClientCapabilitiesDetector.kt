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
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * Classificação de formato de tela do aparelho Android (smartphone, tablet ou dobrável aberto).
 */
enum class DeviceFormFactor {
    Phone,
    Tablet,
    Foldable,
}

/**
 * Representação pura de um candidato de decoder extraído do `MediaCodecList` para ranking determinístico.
 */
data class DecoderCandidate(
    val name: String,
    val mimeType: String,
    val isHardwareAccelerated: Boolean = false,
    val isSoftwareOnly: Boolean = false,
    val supportsLowLatency: Boolean = false,
    val isAlias: Boolean = false,
)

/**
 * Resultado completo da detecção de capacidades de tela e vídeo do aparelho Android.
 *
 * A lista em [hardwareDecodersByCodec] já é retornada ordenada por prioridade decrescente
 * (índice `0` = melhor decoder de hardware disponível para aquele codec).
 */
data class DeviceMediaCapabilities(
    val capabilities: ClientCapabilities,
    val hardwareDecodersByCodec: Map<VideoCodecId, List<String>>,
    val supportedRefreshRatesHz: List<Int>,
) {
    fun preferredDecoder(codec: VideoCodecId): String? =
        hardwareDecodersByCodec[codec]?.firstOrNull()

    fun supportsRefreshRate(hz: Int): Boolean =
        supportedRefreshRatesHz.contains(hz)

    val standardRefreshTiersHz: List<Int>
        get() = STANDARD_REFRESH_TIERS_HZ.filter { tier ->
            supportedRefreshRatesHz.any { it >= tier - 1 && it <= tier + 1 }
        }.ifEmpty { listOf(60) }

    val formFactor: DeviceFormFactor
        get() = ClientCapabilitiesDetector.detectFormFactor(
            widthPx = capabilities.viewportWidth,
            heightPx = capabilities.viewportHeight,
            densityDpi = capabilities.densityDpi,
        )

    companion object {
        val STANDARD_REFRESH_TIERS_HZ: List<Int> = listOf(60, 90, 120, 144)
    }
}

/**
 * Detecta resolução útil real (`WindowMetrics` em Android 11+ / `DisplayMetrics` em Android 10),
 * `densityDpi`, taxas de atualização suportadas (60/90/120/144 Hz) e ranqueia decoders de hardware
 * H.264/HEVC via `MediaCodecList` (Snapdragon, MediaTek, Exynos, Tensor) filtrando codecs de software.
 *
 * Compatível com qualquer smartphone, tablet ou dobrável (`minSdk = 29`, `API 30+` low-latency).
 */
object ClientCapabilitiesDetector {
    private val SOFTWARE_PREFIXES = listOf(
        "c2.android.",
        "omx.google.",
        "omx.ffmpeg.",
        "c2.ffmpeg.",
        "c2.vpx.",
    )

    private val SOFTWARE_SUBSTRINGS = listOf(
        ".sw.",
        ".software.",
    )

    private val HARDWARE_PREFIX_SCORES: List<Pair<String, Int>> = listOf(
        // Codec 2.0 (Android 10+) — prioridade máxima por SoC
        "c2.qti." to 100,
        "c2.mtk." to 95,
        "c2.exynos." to 95,
        "c2.google." to 95,
        "c2.sec." to 92,
        "c2.samsung." to 92,
        "c2.kirin." to 88,
        "c2.hisi." to 88,
        "c2.unisoc." to 86,
        "c2.rk." to 85,
        "c2.nvidia." to 88,
        "c2.intel." to 86,
        "c2.amlogic." to 84,
        "c2.realtek." to 82,
        // Legacy OpenMAX IL (Android 10 / dispositivos anteriores)
        "omx.qcom." to 80,
        "omx.mtk." to 78,
        "omx.exynos." to 76,
        "omx.sec." to 75,
        "omx.hisi." to 72,
        "omx.sprd." to 70,
        "omx.rk." to 70,
        "omx.nvidia." to 74,
        "omx.intel." to 72,
        "omx.amlogic." to 68,
    )

    private val KNOWN_STANDARD_REFRESH_RATES = intArrayOf(60, 90, 120, 144, 165)

    private const val LOW_LATENCY_SCORE_BONUS = 25
    private const val ALIAS_SCORE_PENALTY = 5
    private const val GENERIC_HW_BASE_SCORE = 60

    fun detect(context: Context, preferLandscape: Boolean = true): ClientCapabilities =
        detectDetailed(context, preferLandscape).capabilities

    fun detectDetailed(
        context: Context,
        preferLandscape: Boolean = true,
    ): DeviceMediaCapabilities {
        val windowManager = context.getSystemService(Context.WINDOW_SERVICE) as? WindowManager
        val display = resolveDisplay(context, windowManager)

        val (rawWidth, rawHeight) = readUsableViewport(context, windowManager, display)
        val viewportWidth = if (preferLandscape) maxOf(rawWidth, rawHeight) else rawWidth
        val viewportHeight = if (preferLandscape) minOf(rawWidth, rawHeight) else rawHeight

        val densityDpi = resolveDensityDpi(context, display).coerceIn(1, 0xFFFF)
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

    /**
     * Identifica codecs puramente de software (`c2.android.*`, `OMX.google.*`, etc.).
     */
    fun isSoftwareDecoderName(name: String): Boolean {
        val lower = name.trim().lowercase()
        if (lower.isEmpty()) return true
        if (SOFTWARE_PREFIXES.any { lower.startsWith(it) }) return true
        if (SOFTWARE_SUBSTRINGS.any { lower.contains(it) }) return true
        return false
    }

    /**
     * Identifica decoders DRM-only (`*.secure`), incompatíveis com `Surface` de streaming em claro.
     */
    fun isSecureDrmDecoderName(name: String): Boolean {
        val lower = name.trim().lowercase()
        return lower.endsWith(".secure") || lower.contains(".secure.")
    }

    /**
     * Calcula a pontuação de prioridade de um decoder candidato.
     * Retorna `-1` para codecs de software, DRM-only ou sem aceleração de hardware.
     */
    fun scoreHardwareDecoder(candidate: DecoderCandidate): Int {
        if (candidate.isSoftwareOnly) return -1
        if (isSoftwareDecoderName(candidate.name)) return -1
        if (isSecureDrmDecoderName(candidate.name)) return -1

        val lowerName = candidate.name.trim().lowercase()
        val matchedPrefixScore = HARDWARE_PREFIX_SCORES
            .firstOrNull { (prefix, _) -> lowerName.startsWith(prefix) }
            ?.second

        val baseScore = when {
            matchedPrefixScore != null -> matchedPrefixScore
            candidate.isHardwareAccelerated -> GENERIC_HW_BASE_SCORE
            else -> return -1
        }

        val lowLatencyBonus = if (candidate.supportsLowLatency) LOW_LATENCY_SCORE_BONUS else 0
        val aliasPenalty = if (candidate.isAlias) ALIAS_SCORE_PENALTY else 0
        return (baseScore + lowLatencyBonus - aliasPenalty).coerceAtLeast(1)
    }

    /**
     * Filtra codecs de software/DRM e ranqueia decoders de hardware por codec (`H264` e `Hevc`)
     * em ordem decrescente de prioridade (melhor hardware + `FEATURE_LowLatency` primeiro).
     */
    fun rankHardwareDecoders(
        candidates: List<DecoderCandidate>,
    ): Map<VideoCodecId, List<String>> {
        data class Scored(val codec: VideoCodecId, val name: String, val score: Int)

        val scoredByCodec = mutableMapOf<VideoCodecId, MutableList<Scored>>()
        for (candidate in candidates) {
            val codecId = mimeToVideoCodecId(candidate.mimeType) ?: continue
            val score = scoreHardwareDecoder(candidate)
            if (score < 0) continue
            scoredByCodec.getOrPut(codecId) { mutableListOf() }
                .add(Scored(codec = codecId, name = candidate.name, score = score))
        }

        return buildMap {
            for (codec in listOf(VideoCodecId.H264, VideoCodecId.Hevc)) {
                val ranked = scoredByCodec[codec]
                    ?.sortedWith(compareByDescending<Scored> { it.score }.thenBy { it.name.lowercase() })
                    ?.map { it.name }
                    ?.distinct()
                if (!ranked.isNullOrEmpty()) {
                    put(codec, ranked)
                }
            }
        }
    }

    /**
     * Normaliza frequências fracionárias reportadas pelo painel (ex.: `59.94`, `119.88`, `143.9`)
     * para taxas padrão (60/90/120/144/165 Hz) preservando modos adicionais `>= 30 Hz`.
     */
    fun normalizeRefreshRates(rawRatesHz: Iterable<Float>): List<Int> {
        val normalized = rawRatesHz
            .filter { !it.isNaN() && !it.isInfinite() && it >= 29.5f }
            .map { rate ->
                val snapped = KNOWN_STANDARD_REFRESH_RATES.firstOrNull { tier ->
                    abs(rate - tier.toFloat()) <= 1.2f
                }
                snapped ?: rate.roundToInt()
            }
            .filter { it >= 30 }
            .distinct()
            .sorted()
        return if (normalized.isEmpty()) listOf(60) else normalized
    }

    /**
     * Classifica o aparelho como smartphone, tablet ou dobrável aberto com base em `smallestWidthDp`
     * e razão de aspecto da área útil.
     */
    fun detectFormFactor(widthPx: Int, heightPx: Int, densityDpi: Int): DeviceFormFactor {
        val safeW = widthPx.coerceAtLeast(1)
        val safeH = heightPx.coerceAtLeast(1)
        val safeDpi = densityDpi.coerceAtLeast(120)
        val smallestPx = min(safeW, safeH)
        val largestPx = max(safeW, safeH)
        val smallestWidthDp = smallestPx * 160f / safeDpi
        val aspectRatio = largestPx.toFloat() / smallestPx.toFloat()

        return when {
            smallestWidthDp >= 520f && aspectRatio <= 1.38f -> DeviceFormFactor.Foldable
            smallestWidthDp >= 600f -> DeviceFormFactor.Tablet
            else -> DeviceFormFactor.Phone
        }
    }

    internal fun mimeToVideoCodecId(mime: String): VideoCodecId? = when {
        mime.equals(MediaFormat.MIMETYPE_VIDEO_AVC, ignoreCase = true) -> VideoCodecId.H264
        mime.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, ignoreCase = true) -> VideoCodecId.Hevc
        else -> null
    }

    private fun resolveDisplay(context: Context, windowManager: WindowManager?): Display? {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            try {
                context.display?.let { return it }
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
        return windowManager?.defaultDisplay
    }

    private fun readUsableViewport(
        context: Context,
        windowManager: WindowManager?,
        display: Display?,
    ): Pair<Int, Int> {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && windowManager != null) {
            val currentBounds = runCatching { windowManager.currentWindowMetrics.bounds }.getOrNull()
            if (currentBounds != null && currentBounds.width() > 0 && currentBounds.height() > 0) {
                return currentBounds.width() to currentBounds.height()
            }
            val maxBounds = runCatching { windowManager.maximumWindowMetrics.bounds }.getOrNull()
            if (maxBounds != null && maxBounds.width() > 0 && maxBounds.height() > 0) {
                return maxBounds.width() to maxBounds.height()
            }
        }

        if (display != null) {
            val dm = DisplayMetrics()
            val gotRealMetrics = runCatching {
                @Suppress("DEPRECATION")
                display.getRealMetrics(dm)
                dm.widthPixels > 0 && dm.heightPixels > 0
            }.getOrDefault(false)
            if (gotRealMetrics) {
                return dm.widthPixels to dm.heightPixels
            }

            val mode = runCatching { display.mode }.getOrNull()
            if (mode != null && mode.physicalWidth > 0 && mode.physicalHeight > 0) {
                return mode.physicalWidth to mode.physicalHeight
            }
        }

        val resDm = runCatching { context.resources.displayMetrics }.getOrNull()
        if (resDm != null && resDm.widthPixels > 0 && resDm.heightPixels > 0) {
            return resDm.widthPixels to resDm.heightPixels
        }

        return 1920 to 1080
    }

    private fun resolveDensityDpi(context: Context, display: Display?): Int {
        if (display != null && Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            val dm = DisplayMetrics()
            val ok = runCatching {
                @Suppress("DEPRECATION")
                display.getRealMetrics(dm)
                dm.densityDpi > 0
            }.getOrDefault(false)
            if (ok) return dm.densityDpi
        }
        val dpi = runCatching { context.resources.displayMetrics.densityDpi }.getOrDefault(0)
        return if (dpi > 0) dpi else DisplayMetrics.DENSITY_XHIGH
    }

    private fun readSupportedRefreshRates(display: Display?): List<Int> {
        if (display == null) return listOf(60)
        val rawRates = mutableListOf<Float>()
        runCatching { display.supportedModes }.getOrNull()?.forEach { mode ->
            rawRates.add(mode.refreshRate)
        }
        runCatching { display.refreshRate }.getOrNull()?.let { current ->
            if (current >= 29.5f) rawRates.add(current)
        }
        return normalizeRefreshRates(rawRates)
    }

    private data class CodecScanResult(
        val hwDecoders: Map<VideoCodecId, List<String>>,
        val supportsLowLatency: Boolean,
    )

    private fun scanHardwareVideoDecoders(): CodecScanResult {
        val codecInfos = runCatching {
            MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
        }.getOrDefault(emptyArray())

        val candidates = mutableListOf<DecoderCandidate>()
        var anyLowLatencyHw = false

        for (info in codecInfos) {
            if (info.isEncoder) continue
            val isHw = runCatching { info.isHardwareAccelerated }.getOrDefault(false)
            val isSw = runCatching { info.isSoftwareOnly }.getOrDefault(false)
            val isAlias = runCatching { info.isAlias }.getOrDefault(false)

            for (mime in info.supportedTypes) {
                if (mimeToVideoCodecId(mime) == null) continue
                val lowLatency = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    val caps = runCatching { info.getCapabilitiesForType(mime) }.getOrNull()
                    caps?.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency) == true
                } else {
                    false
                }

                val candidate = DecoderCandidate(
                    name = info.name,
                    mimeType = mime,
                    isHardwareAccelerated = isHw,
                    isSoftwareOnly = isSw,
                    supportsLowLatency = lowLatency,
                    isAlias = isAlias,
                )
                if (scoreHardwareDecoder(candidate) > 0 && lowLatency) {
                    anyLowLatencyHw = true
                }
                candidates.add(candidate)
            }
        }

        val ranked = rankHardwareDecoders(candidates)
        return CodecScanResult(
            hwDecoders = ranked,
            supportsLowLatency = anyLowLatencyHw,
        )
    }
}
