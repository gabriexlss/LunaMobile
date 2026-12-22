package com.lunamobile.client.stream

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Process
import android.view.Surface
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.VideoCodecId
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference

/**
 * Métricas em tempo real do decodificador de vídeo por hardware para exibição no HUD.
 */
data class VideoDecoderStats(
    val codec: VideoCodecId = VideoCodecId.H264,
    val decoderName: String = "",
    val lowLatencyEnabled: Boolean = false,
    val width: Int = 0,
    val height: Int = 0,
    val targetFps: Int = 60,
    val renderedFps: Float = 0f,
    val decodeLatencyMs: Float = 0f,
    val lastDecodeLatencyMs: Float = 0f,
    val bitrateKbps: Int = 0,
    val renderedFrames: Long = 0L,
    val droppedInputUnits: Long = 0L,
    val codecConfigCount: Long = 0L,
    val isRunning: Boolean = false,
    val lastError: String? = null,
)

/**
 * Decodificador de vídeo por hardware (`MediaCodec`) ultra-low-latency renderizando diretamente
 * na `Surface` da `SurfaceView` para H.264 (`video/avc`) e HEVC (`video/hevc`).
 *
 * - Ativa `MediaFormat.KEY_LOW_LATENCY = 1` em `API 30+`, `KEY_PRIORITY = 0` (tempo real) e chaves
 *   vendor para Snapdragon (`qti`), MediaTek (`mtk`, ex.: Dimensity 1080) e Exynos (`rtc`).
 * - Em `API 30+`, sincroniza a taxa da tela via `surface.setFrameRate(fps, FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)`.
 * - Alimenta buffers de entrada sem bloqueio e libera buffers de saída imediatamente (`render = true`).
 */
class HardwareVideoDecoder(
    private val onDecoderError: ((Throwable) -> Unit)? = null,
) : AutoCloseable {

    private val lifecycleLock = Any()
    private val inputLock = Any()
    private val ptsLock = Any()
    private val windowLock = Any()

    private val running = AtomicBoolean(false)
    private val renderedFramesTotal = AtomicLong(0L)
    private val droppedInputTotal = AtomicLong(0L)
    private val codecConfigTotal = AtomicLong(0L)
    private val statsSnapshot = AtomicReference(VideoDecoderStats())

    private var mediaCodec: MediaCodec? = null
    private var drainThread: Thread? = null
    private var activeCodecId: VideoCodecId = VideoCodecId.H264
    private var activeDecoderName: String = ""
    private var activeLowLatencyEnabled: Boolean = false
    @Volatile
    private var activeWidth: Int = 0
    @Volatile
    private var activeHeight: Int = 0
    private var activeTargetFps: Int = 60
    private var activeSurface: Surface? = null
    private var lastErrorMessage: String? = null

    // Último buffer SPS/PPS/VPS recebido para reinício transparente em `surfaceChanged`.
    @Volatile
    private var cachedCodecConfig: ByteArray? = null

    // Ring-buffer primitivo para correlacionar `ptsUs -> enqueueNanoTime` sem alocação por frame.
    private val ptsKeys = LongArray(PTS_RING_CAPACITY) { Long.MIN_VALUE }
    private val ptsEnqueueNs = LongArray(PTS_RING_CAPACITY)
    private var ptsWriteCursor = 0

    // Janela deslizante de 1 s para cálculo real de FPS e bitrate.
    private var windowStartNs = 0L
    private var windowRenderedFrames = 0
    private var windowSubmittedBytes = 0L
    private var lastRenderNs = 0L
    private var lastSubmitNs = 0L
    private var currentRenderedFps = 0f
    private var currentBitrateKbps = 0
    private var emaDecodeLatencyMs = 0f
    private var lastDecodeLatencyMs = 0f

    val isRunning: Boolean
        get() = running.get()

    /**
     * Inicializa e configura o `MediaCodec` de hardware diretamente na [surface].
     * Retorna `true` se o pipeline estiver pronto para receber NALs.
     */
    fun start(
        surface: Surface,
        width: Int,
        height: Int,
        targetFps: Int,
        codec: VideoCodecId = VideoCodecId.H264,
        preferredDecoderName: String? = null,
    ): Boolean = synchronized(lifecycleLock) {
        stopLocked()

        if (!surface.isValid) {
            recordError("Surface inválida ao iniciar decoder de vídeo")
            return false
        }

        val safeWidth = width.coerceAtLeast(16)
        val safeHeight = height.coerceAtLeast(16)
        val safeFps = targetFps.coerceIn(30, 240)
        val mimeType = mimeTypeFor(codec)

        applySurfaceFrameRate(surface, safeFps)

        val candidates = resolveCandidateDecoders(mimeType, preferredDecoderName)
        var configuredCodec: MediaCodec? = null
        var chosenName = ""
        var usedVendorKeys = false
        var lastException: Exception? = null

        for (candidate in candidates) {
            val attempt = tryCreateAndConfigure(
                codecName = candidate,
                mimeType = mimeType,
                surface = surface,
                width = safeWidth,
                height = safeHeight,
                targetFps = safeFps,
            )
            if (attempt != null) {
                configuredCodec = attempt.codec
                chosenName = attempt.name
                usedVendorKeys = attempt.lowLatencyConfigured
                break
            }
        }

        if (configuredCodec == null) {
            // Último recurso: deixar o Android selecionar o decoder padrão por MIME type.
            try {
                val defaultCodec = MediaCodec.createDecoderByType(mimeType)
                val configured = configureWithFallback(
                    codec = defaultCodec,
                    mimeType = mimeType,
                    surface = surface,
                    width = safeWidth,
                    height = safeHeight,
                    targetFps = safeFps,
                )
                defaultCodec.start()
                configuredCodec = defaultCodec
                chosenName = defaultCodec.name
                usedVendorKeys = configured
            } catch (e: Exception) {
                lastException = e
            }
        }

        if (configuredCodec == null) {
            val detail = lastException?.message ?: "nenhum decoder compatível encontrado para $mimeType"
            recordError("Falha ao inicializar MediaCodec ($mimeType): $detail")
            lastException?.let { onDecoderError?.invoke(it) }
            return false
        }

        synchronized(ptsLock) {
            ptsKeys.fill(Long.MIN_VALUE)
            ptsEnqueueNs.fill(0L)
            ptsWriteCursor = 0
        }
        synchronized(windowLock) {
            val nowNs = System.nanoTime()
            windowStartNs = nowNs
            windowRenderedFrames = 0
            windowSubmittedBytes = 0L
            lastRenderNs = nowNs
            lastSubmitNs = nowNs
            currentRenderedFps = 0f
            currentBitrateKbps = 0
            emaDecodeLatencyMs = 0f
            lastDecodeLatencyMs = 0f
        }

        synchronized(inputLock) {
            mediaCodec = configuredCodec
        }
        activeCodecId = codec
        activeDecoderName = chosenName
        activeLowLatencyEnabled = usedVendorKeys || Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
        activeWidth = safeWidth
        activeHeight = safeHeight
        activeTargetFps = safeFps
        activeSurface = surface
        lastErrorMessage = null
        running.set(true)

        val worker = Thread({ drainLoop(configuredCodec) }, DRAIN_THREAD_NAME).apply {
            isDaemon = true
            priority = Thread.MAX_PRIORITY
        }
        drainThread = worker
        worker.start()

        // Reenvia CSD em cache se houver reinício após `surfaceChanged`.
        cachedCodecConfig?.let { csd ->
            submitAccessUnit(
                data = csd,
                ptsUs = 0L,
                flags = LunaProtocolConstants.VIDEO_FLAG_CODEC_CONFIG,
            )
        }

        publishStats()
        return true
    }

    /**
     * Atualiza a `Surface` e a taxa de atualização alvo sem recriar o decoder quando possível.
     */
    fun updateSurface(surface: Surface, width: Int, height: Int): Boolean =
        synchronized(lifecycleLock) {
            if (!surface.isValid) return false
            val currentCodec = mediaCodec
            if (currentCodec == null || !running.get()) {
                return start(
                    surface = surface,
                    width = width,
                    height = height,
                    targetFps = activeTargetFps,
                    codec = activeCodecId,
                )
            }

            applySurfaceFrameRate(surface, activeTargetFps)

            if (width == activeWidth && height == activeHeight) {
                val switched = runCatching {
                    currentCodec.setOutputSurface(surface)
                    true
                }.getOrDefault(false)
                if (switched) {
                    activeSurface = surface
                    publishStats()
                    return true
                }
            }

            return start(
                surface = surface,
                width = width,
                height = height,
                targetFps = activeTargetFps,
                codec = activeCodecId,
                preferredDecoderName = activeDecoderName.takeIf { it.isNotBlank() },
            )
        }

    /**
     * Alimenta uma unidade de acesso Annex-B (SPS/PPS/VPS, IDR ou P-frame) sem bloquear a thread
     * de rede. Retorna `false` se nenhum buffer de entrada estiver livre ou se o decoder não estiver ativo.
     */
    fun submitAccessUnit(
        data: ByteArray,
        ptsUs: Long,
        flags: Int,
        offset: Int = 0,
        length: Int = data.size - offset,
    ): Boolean {
        if (!running.get() || length <= 0 || offset < 0 || offset + length > data.size) {
            return false
        }

        val isCodecConfig = (flags and LunaProtocolConstants.VIDEO_FLAG_CODEC_CONFIG) != 0
        val isKeyframe = (flags and LunaProtocolConstants.VIDEO_FLAG_KEYFRAME) != 0

        if (isCodecConfig && !isKeyframe) {
            cachedCodecConfig = data.copyOfRange(offset, offset + length)
        }

        val codecFlags = resolveMediaCodecFlags(isCodecConfig = isCodecConfig, isKeyframe = isKeyframe)

        synchronized(inputLock) {
            val codec = mediaCodec ?: return false
            if (!running.get()) return false
            return try {
                val inputIndex = codec.dequeueInputBuffer(0L)
                if (inputIndex < 0) {
                    droppedInputTotal.incrementAndGet()
                    return false
                }
                val inputBuffer = codec.getInputBuffer(inputIndex)
                if (inputBuffer == null || inputBuffer.capacity() < length) {
                    codec.queueInputBuffer(inputIndex, 0, 0, ptsUs, 0)
                    droppedInputTotal.incrementAndGet()
                    return false
                }
                inputBuffer.clear()
                inputBuffer.put(data, offset, length)

                val nowNs = System.nanoTime()
                if (!isCodecConfig || isKeyframe) {
                    recordEnqueueTimestamp(ptsUs, nowNs)
                } else {
                    codecConfigTotal.incrementAndGet()
                }
                recordSubmittedBytes(length, nowNs)

                codec.queueInputBuffer(inputIndex, 0, length, ptsUs, codecFlags)
                true
            } catch (e: Exception) {
                handleCodecFailure("submitAccessUnit", e)
                false
            }
        }
    }

    /**
     * Sobrecarga zero-copy via `ByteBuffer` (lê de `position()` até `limit()`).
     */
    fun submitAccessUnit(
        data: ByteBuffer,
        ptsUs: Long,
        flags: Int,
    ): Boolean {
        val length = data.remaining()
        if (!running.get() || length <= 0) return false

        val isCodecConfig = (flags and LunaProtocolConstants.VIDEO_FLAG_CODEC_CONFIG) != 0
        val isKeyframe = (flags and LunaProtocolConstants.VIDEO_FLAG_KEYFRAME) != 0

        if (isCodecConfig && !isKeyframe) {
            val dup = data.duplicate()
            val copy = ByteArray(dup.remaining())
            dup.get(copy)
            cachedCodecConfig = copy
        }

        val codecFlags = resolveMediaCodecFlags(isCodecConfig = isCodecConfig, isKeyframe = isKeyframe)

        synchronized(inputLock) {
            val codec = mediaCodec ?: return false
            if (!running.get()) return false
            return try {
                val inputIndex = codec.dequeueInputBuffer(0L)
                if (inputIndex < 0) {
                    droppedInputTotal.incrementAndGet()
                    return false
                }
                val inputBuffer = codec.getInputBuffer(inputIndex)
                if (inputBuffer == null || inputBuffer.capacity() < length) {
                    codec.queueInputBuffer(inputIndex, 0, 0, ptsUs, 0)
                    droppedInputTotal.incrementAndGet()
                    return false
                }
                inputBuffer.clear()
                val oldLimit = data.limit()
                inputBuffer.put(data)
                data.limit(oldLimit)

                val nowNs = System.nanoTime()
                if (!isCodecConfig || isKeyframe) {
                    recordEnqueueTimestamp(ptsUs, nowNs)
                } else {
                    codecConfigTotal.incrementAndGet()
                }
                recordSubmittedBytes(length, nowNs)

                codec.queueInputBuffer(inputIndex, 0, length, ptsUs, codecFlags)
                true
            } catch (e: Exception) {
                handleCodecFailure("submitAccessUnit(ByteBuffer)", e)
                false
            }
        }
    }

    /**
     * Limpa buffers pendentes no `MediaCodec` (útil após gap grave antes de um novo IDR).
     */
    fun flush() {
        synchronized(lifecycleLock) {
            synchronized(inputLock) {
                val codec = mediaCodec ?: return
                if (!running.get()) return
                runCatching { codec.flush() }
            }
            synchronized(ptsLock) {
                ptsKeys.fill(Long.MIN_VALUE)
            }
        }
    }

    /**
     * Retorna uma fotografia lock-free das métricas atuais para o overlay de estatísticas.
     */
    fun snapshotStats(): VideoDecoderStats {
        val nowNs = System.nanoTime()
        synchronized(windowLock) {
            maybeRollWindowLocked(nowNs)
            if (running.get() && lastRenderNs > 0L && nowNs - lastRenderNs > STALE_METRICS_NS) {
                currentRenderedFps = 0f
            }
            if (running.get() && lastSubmitNs > 0L && nowNs - lastSubmitNs > STALE_METRICS_NS) {
                currentBitrateKbps = 0
            }
        }
        publishStats()
        return statsSnapshot.get()
    }

    fun stop() = synchronized(lifecycleLock) {
        stopLocked()
    }

    override fun close() {
        stop()
    }

    private fun stopLocked() {
        running.set(false)

        val worker = drainThread
        drainThread = null
        if (worker != null && worker !== Thread.currentThread()) {
            try {
                worker.join(DRAIN_JOIN_TIMEOUT_MS)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
            }
        }

        val codecToRelease: MediaCodec?
        synchronized(inputLock) {
            codecToRelease = mediaCodec
            mediaCodec = null
        }
        activeSurface = null

        if (codecToRelease != null) {
            runCatching { codecToRelease.stop() }
            runCatching { codecToRelease.release() }
        }

        synchronized(windowLock) {
            currentRenderedFps = 0f
            currentBitrateKbps = 0
        }
        publishStats()
    }

    private fun drainLoop(codec: MediaCodec) {
        runCatching {
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
        }
        val info = MediaCodec.BufferInfo()
        while (running.get()) {
            try {
                val outIndex = codec.dequeueOutputBuffer(info, DRAIN_WAIT_US)
                when {
                    outIndex >= 0 -> {
                        val isConfigBuffer = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                        val shouldRender = !isConfigBuffer && info.size > 0
                        // Libera imediatamente para reduzir fila de apresentação e latência glass-to-glass.
                        codec.releaseOutputBuffer(outIndex, shouldRender)
                        if (shouldRender) {
                            val nowNs = System.nanoTime()
                            val enqueueNs = takeEnqueueTimestamp(info.presentationTimeUs)
                            val latencyMs = if (enqueueNs > 0L && nowNs >= enqueueNs) {
                                (nowNs - enqueueNs) / 1_000_000f
                            } else {
                                -1f
                            }
                            renderedFramesTotal.incrementAndGet()
                            recordRenderedFrame(nowNs, latencyMs)
                        }
                    }
                    outIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                        val outFormat = runCatching { codec.outputFormat }.getOrNull()
                        if (outFormat != null) {
                            val w = outFormat.getSafeInt(MediaFormat.KEY_WIDTH)
                            val h = outFormat.getSafeInt(MediaFormat.KEY_HEIGHT)
                            if (w > 0 && h > 0) {
                                activeWidth = w
                                activeHeight = h
                                publishStats()
                            }
                        }
                    }
                    outIndex == MediaCodec.INFO_TRY_AGAIN_LATER -> {
                        // Aguarda próximo buffer sem spin.
                    }
                }
            } catch (e: Exception) {
                if (running.get()) {
                    handleCodecFailure("drainLoop", e)
                }
                break
            }
        }
    }

    private fun handleCodecFailure(stage: String, error: Throwable) {
        recordError("$stage: ${error.message ?: error::class.java.simpleName}")
        running.set(false)
        publishStats()
        onDecoderError?.invoke(error)
    }

    private fun recordError(message: String) {
        lastErrorMessage = message
        publishStats()
    }

    private fun recordEnqueueTimestamp(ptsUs: Long, nowNs: Long) {
        synchronized(ptsLock) {
            val idx = ptsWriteCursor
            ptsKeys[idx] = ptsUs
            ptsEnqueueNs[idx] = nowNs
            ptsWriteCursor = (idx + 1) % PTS_RING_CAPACITY
        }
    }

    private fun takeEnqueueTimestamp(ptsUs: Long): Long {
        synchronized(ptsLock) {
            for (i in 0 until PTS_RING_CAPACITY) {
                if (ptsKeys[i] == ptsUs) {
                    val ts = ptsEnqueueNs[i]
                    ptsKeys[i] = Long.MIN_VALUE
                    ptsEnqueueNs[i] = 0L
                    return ts
                }
            }
            return 0L
        }
    }

    private fun recordSubmittedBytes(length: Int, nowNs: Long) {
        synchronized(windowLock) {
            if (windowStartNs == 0L) windowStartNs = nowNs
            windowSubmittedBytes += length.toLong()
            lastSubmitNs = nowNs
            maybeRollWindowLocked(nowNs)
        }
    }

    private fun recordRenderedFrame(nowNs: Long, sampleLatencyMs: Float) {
        synchronized(windowLock) {
            if (windowStartNs == 0L) windowStartNs = nowNs
            windowRenderedFrames++
            lastRenderNs = nowNs
            if (sampleLatencyMs >= 0f) {
                lastDecodeLatencyMs = sampleLatencyMs
                emaDecodeLatencyMs = if (emaDecodeLatencyMs <= 0f) {
                    sampleLatencyMs
                } else {
                    (emaDecodeLatencyMs * 0.8f) + (sampleLatencyMs * 0.2f)
                }
            }
            maybeRollWindowLocked(nowNs)
        }
        publishStats()
    }

    private fun maybeRollWindowLocked(nowNs: Long) {
        val elapsedNs = nowNs - windowStartNs
        if (elapsedNs >= METRICS_WINDOW_NS) {
            val elapsedSec = elapsedNs / 1_000_000_000.0
            currentRenderedFps = (windowRenderedFrames / elapsedSec).toFloat()
            currentBitrateKbps = ((windowSubmittedBytes * 8.0) / 1000.0 / elapsedSec).toInt()
            windowStartNs = nowNs
            windowRenderedFrames = 0
            windowSubmittedBytes = 0L
        }
    }

    private fun publishStats() {
        val snapshot = synchronized(windowLock) {
            VideoDecoderStats(
                codec = activeCodecId,
                decoderName = activeDecoderName,
                lowLatencyEnabled = activeLowLatencyEnabled,
                width = activeWidth,
                height = activeHeight,
                targetFps = activeTargetFps,
                renderedFps = currentRenderedFps,
                decodeLatencyMs = emaDecodeLatencyMs,
                lastDecodeLatencyMs = lastDecodeLatencyMs,
                bitrateKbps = currentBitrateKbps,
                renderedFrames = renderedFramesTotal.get(),
                droppedInputUnits = droppedInputTotal.get(),
                codecConfigCount = codecConfigTotal.get(),
                isRunning = running.get(),
                lastError = lastErrorMessage,
            )
        }
        statsSnapshot.set(snapshot)
    }

    private data class ConfiguredCodec(
        val codec: MediaCodec,
        val name: String,
        val lowLatencyConfigured: Boolean,
    )

    private fun tryCreateAndConfigure(
        codecName: String,
        mimeType: String,
        surface: Surface,
        width: Int,
        height: Int,
        targetFps: Int,
    ): ConfiguredCodec? {
        var codec: MediaCodec? = null
        return try {
            codec = MediaCodec.createByCodecName(codecName)
            val lowLatencyOk = configureWithFallback(
                codec = codec,
                mimeType = mimeType,
                surface = surface,
                width = width,
                height = height,
                targetFps = targetFps,
            )
            codec.start()
            ConfiguredCodec(codec = codec, name = codecName, lowLatencyConfigured = lowLatencyOk)
        } catch (_: Exception) {
            runCatching { codec?.release() }
            null
        }
    }

    private fun configureWithFallback(
        codec: MediaCodec,
        mimeType: String,
        surface: Surface,
        width: Int,
        height: Int,
        targetFps: Int,
    ): Boolean {
        val vendorFormat = buildLowLatencyFormat(
            mimeType = mimeType,
            width = width,
            height = height,
            targetFps = targetFps,
            includeVendorKeys = true,
        )
        return try {
            codec.configure(vendorFormat, surface, null, 0)
            true
        } catch (_: Exception) {
            // Alguns HALs mais rígidos rejeitam chaves vendor desconhecidas; tenta apenas padrão.
            val standardFormat = buildLowLatencyFormat(
                mimeType = mimeType,
                width = width,
                height = height,
                targetFps = targetFps,
                includeVendorKeys = false,
            )
            codec.configure(standardFormat, surface, null, 0)
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
        }
    }

    private fun MediaFormat.getSafeInt(key: String): Int =
        if (containsKey(key)) getInteger(key) else -1

    companion object {
        private const val DRAIN_THREAD_NAME = "LunaVideoDrain"
        private const val DRAIN_WAIT_US = 4_000L
        private const val DRAIN_JOIN_TIMEOUT_MS = 500L
        private const val PTS_RING_CAPACITY = 64
        private const val METRICS_WINDOW_NS = 1_000_000_000L
        private const val STALE_METRICS_NS = 2_000_000_000L

        /**
         * Chaves vendor low-latency para Snapdragon, MediaTek (incl. Dimensity 1080) e Exynos.
         */
        val VENDOR_LOW_LATENCY_KEYS: List<String> = listOf(
            "vendor.qti-ext-dec-low-latency.enable",
            "vendor.mtk.ext.dec.low-latency.enable",
            "vendor.rtc-ext-dec-low-latency.enable",
        )

        private val PREFERRED_HW_PREFIXES = listOf(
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

        fun mimeTypeFor(codec: VideoCodecId): String = when (codec) {
            VideoCodecId.H264 -> MediaFormat.MIMETYPE_VIDEO_AVC
            VideoCodecId.Hevc -> MediaFormat.MIMETYPE_VIDEO_HEVC
        }

        /**
         * Sincroniza a taxa de atualização da `Surface` em 60/90/120/144 Hz (Android 11+).
         */
        fun applySurfaceFrameRate(surface: Surface, targetFps: Int) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && surface.isValid) {
                runCatching {
                    surface.setFrameRate(
                        targetFps.toFloat(),
                        Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE,
                    )
                }
            }
        }

        /**
         * Constrói o `MediaFormat` de baixa latência para decodificação direta em `Surface`.
         */
        fun buildLowLatencyFormat(
            mimeType: String,
            width: Int,
            height: Int,
            targetFps: Int,
            includeVendorKeys: Boolean = true,
        ): MediaFormat = MediaFormat.createVideoFormat(mimeType, width, height).apply {
            setInteger(MediaFormat.KEY_PRIORITY, 0) // 0 = tempo real
            setInteger(MediaFormat.KEY_OPERATING_RATE, targetFps.coerceAtLeast(30))
            setInteger(MediaFormat.KEY_FRAME_RATE, targetFps.coerceAtLeast(30))

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            if (includeVendorKeys) {
                for (key in VENDOR_LOW_LATENCY_KEYS) {
                    setInteger(key, 1)
                }
            }
        }

        private fun resolveMediaCodecFlags(
            isCodecConfig: Boolean,
            isKeyframe: Boolean,
        ): Int = when {
            // Quando SPS/PPS/VPS vêm embutidos no mesmo AU de um IDR, envia como KEY_FRAME
            // para evitar que o decoder trate o slice IDR como metadado puro de configuração.
            isCodecConfig && !isKeyframe -> MediaCodec.BUFFER_FLAG_CODEC_CONFIG
            isKeyframe -> MediaCodec.BUFFER_FLAG_KEY_FRAME
            else -> 0
        }

        private fun resolveCandidateDecoders(
            mimeType: String,
            preferredDecoderName: String?,
        ): List<String> {
            val ranked = mutableListOf<String>()
            if (!preferredDecoderName.isNullOrBlank()) {
                ranked.add(preferredDecoderName)
            }

            val codecList = runCatching {
                MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            }.getOrDefault(emptyArray())

            val lowLatencyHw = mutableListOf<String>()
            val standardHw = mutableListOf<String>()

            for (info in codecList) {
                if (info.isEncoder) continue
                val supportsMime = info.supportedTypes.any { it.equals(mimeType, ignoreCase = true) }
                if (!supportsMime) continue
                if (!isHardwareDecoder(info)) continue

                val hasLowLatency = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    runCatching {
                        info.getCapabilitiesForType(mimeType)
                            .isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
                    }.getOrDefault(false)
                } else {
                    false
                }

                if (hasLowLatency) {
                    lowLatencyHw.add(info.name)
                } else {
                    standardHw.add(info.name)
                }
            }

            for (name in lowLatencyHw + standardHw) {
                if (name !in ranked) {
                    ranked.add(name)
                }
            }
            return ranked
        }

        private fun isHardwareDecoder(info: MediaCodecInfo): Boolean {
            if (info.isSoftwareOnly) return false
            val lower = info.name.lowercase()
            if (lower.startsWith("c2.android.") || lower.startsWith("omx.google.")) return false
            return info.isHardwareAccelerated || PREFERRED_HW_PREFIXES.any { lower.startsWith(it) }
        }
    }
}
