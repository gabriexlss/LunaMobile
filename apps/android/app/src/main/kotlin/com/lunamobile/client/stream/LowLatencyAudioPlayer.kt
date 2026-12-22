package com.lunamobile.client.stream

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Process
import com.lunamobile.client.protocol.AudioFramePacket
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.ArrayDeque
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference

/**
 * Métricas do reprodutor de áudio Opus de baixa latência (`AudioTrack` Fast Track).
 */
data class AudioPlayerStats(
    val isRunning: Boolean = false,
    val sampleRateHz: Int = LowLatencyAudioPlayer.SAMPLE_RATE_HZ,
    val channels: Int = LowLatencyAudioPlayer.CHANNEL_COUNT,
    val performanceModeLowLatency: Boolean = false,
    val bufferedFrames: Int = 0,
    val bufferedDurationMs: Int = 0,
    val playedFrames: Long = 0L,
    val droppedBurstFrames: Long = 0L,
    val droppedLateFrames: Long = 0L,
    val underrunCount: Long = 0L,
    val decodeErrors: Long = 0L,
    val lastError: String? = null,
)

/**
 * Micro-jitter buffer adaptativo para quadros Opus de 10 ms: mantém fila máxima de ~30–40 ms
 * descartando os quadros mais antigos durante rajadas de rede para que o áudio nunca atrase em
 * relação ao toque e ao vídeo.
 */
class AdaptiveAudioJitterBuffer(
    val targetDelayMs: Int = 20,
    val maxQueueMs: Int = 35,
    val frameDurationMs: Int = 10,
) {
    private val queue = ArrayDeque<AudioFramePacket>()
    private var primed = false
    private var hasLastPoppedSeq = false
    private var lastPoppedSeq = 0

    var droppedBurstFrames: Long = 0L
        private set
    var droppedLateFrames: Long = 0L
        private set
    var underrunCount: Long = 0L
        private set

    val bufferedFrames: Int
        @Synchronized get() = queue.size

    val bufferedDurationMs: Int
        @Synchronized get() = queue.size * frameDurationMs

    private val maxFrames: Int = (maxQueueMs / frameDurationMs.coerceAtLeast(1)).coerceAtLeast(1)
    private val primeFrames: Int =
        (targetDelayMs / frameDurationMs.coerceAtLeast(1)).coerceIn(1, maxFrames)

    @Synchronized
    fun enqueue(packet: AudioFramePacket) {
        if (hasLastPoppedSeq) {
            val diff = seqDiff(packet.audioSeq, lastPoppedSeq)
            if (diff <= 0 && diff > -SEQ_RESET_THRESHOLD) {
                // Pacote atrasado ou duplicado já reproduzido.
                droppedLateFrames++
                return
            }
            if (diff <= -SEQ_RESET_THRESHOLD) {
                // Reinício abrupto do transmissor: reseta o estado do buffer.
                queue.clear()
                hasLastPoppedSeq = false
                primed = false
            }
        }

        insertSorted(packet)

        while (queue.size > maxFrames) {
            queue.pollFirst()
            droppedBurstFrames++
        }
    }

    @Synchronized
    fun poll(): AudioFramePacket? {
        if (queue.isEmpty()) {
            if (primed) {
                underrunCount++
                primed = false
            }
            return null
        }

        if (!primed) {
            if (queue.size < primeFrames) {
                return null
            }
            primed = true
        }

        val packet = queue.pollFirst() ?: return null
        lastPoppedSeq = packet.audioSeq and 0xFFFF
        hasLastPoppedSeq = true
        return packet
    }

    @Synchronized
    fun clear() {
        queue.clear()
        primed = false
        hasLastPoppedSeq = false
        lastPoppedSeq = 0
    }

    private fun insertSorted(packet: AudioFramePacket) {
        val tail = queue.peekLast()
        if (tail == null || seqDiff(packet.audioSeq, tail.audioSeq) > 0) {
            queue.addLast(packet)
            return
        }
        // Reordenação pequena fora de ordem: insere mantendo ordem crescente de seq mod 65536.
        val temp = ArrayList<AudioFramePacket>(queue.size + 1)
        var inserted = false
        for (existing in queue) {
            val cmp = seqDiff(packet.audioSeq, existing.audioSeq)
            if (cmp == 0) {
                droppedLateFrames++
                return
            }
            if (!inserted && cmp < 0) {
                temp.add(packet)
                inserted = true
            }
            temp.add(existing)
        }
        if (!inserted) {
            temp.add(packet)
        }
        queue.clear()
        queue.addAll(temp)
    }

    companion object {
        private const val SEQ_RESET_THRESHOLD = 1000

        /** Diferença circular signed para `audioSeq` de 16 bits (`-32768..32767`). */
        fun seqDiff(a: Int, b: Int): Int {
            val raw = (((a and 0xFFFF) - (b and 0xFFFF)) + 0x10000) and 0xFFFF
            return if (raw >= 0x8000) raw - 0x10000 else raw
        }
    }
}

/**
 * Reprodutor de áudio de baixa latência combinando:
 * - `MediaCodec` (`audio/opus`) com headers CSD padrão (`OpusHead` 19 bytes + `codecDelayNs` + `seekPreRollNs`)
 * - `AdaptiveAudioJitterBuffer` (fila máxima ~35 ms descartando quadros antigos em rajadas)
 * - `AudioTrack` em `PERFORMANCE_MODE_LOW_LATENCY` (AAudio *Fast Track*), 48 kHz estéreo PCM 16-bit
 *   com `AudioAttributes.USAGE_GAME`.
 *
 * Observação SDK: a API pública do Android não define `AudioAttributes.CONTENT_TYPE_GAME`;
 * utiliza-se `CONTENT_TYPE_MUSIC` em conjunto com `USAGE_GAME` para áudio estéreo full-range de jogos.
 */
class LowLatencyAudioPlayer(
    private val targetDelayMs: Int = 20,
    private val maxQueueMs: Int = 35,
    private val preSkipSamples: Int = 0,
    private val seekPreRollNs: Long = DEFAULT_SEEK_PRE_ROLL_NS,
) : AutoCloseable {

    private val lifecycleLock = Any()
    private val running = AtomicBoolean(false)
    private val playedFrames = AtomicLong(0L)
    private val decodeErrors = AtomicLong(0L)
    private val statsSnapshot = AtomicReference(AudioPlayerStats())

    private val jitterBuffer = AdaptiveAudioJitterBuffer(
        targetDelayMs = targetDelayMs,
        maxQueueMs = maxQueueMs,
        frameDurationMs = FRAME_DURATION_MS,
    )

    private var audioTrack: AudioTrack? = null
    private var opusDecoder: MediaCodec? = null
    private var playbackThread: Thread? = null
    private var lowLatencyTrackActive = false
    private var lastErrorMessage: String? = null

    val isRunning: Boolean
        get() = running.get()

    /**
     * Inicializa o `AudioTrack` Fast Track e o decodificador `MediaCodec` (`audio/opus`).
     */
    fun start(): Boolean = synchronized(lifecycleLock) {
        stopLocked()

        val track = createLowLatencyAudioTrack()
        if (track == null || track.state != AudioTrack.STATE_INITIALIZED) {
            runCatching { track?.release() }
            lastErrorMessage = "Falha ao inicializar AudioTrack low-latency 48 kHz estéreo"
            publishStats()
            return false
        }

        val decoder = createAndStartOpusDecoder()
        if (decoder == null) {
            runCatching { track.release() }
            publishStats()
            return false
        }

        lowLatencyTrackActive =
            track.performanceMode == AudioTrack.PERFORMANCE_MODE_LOW_LATENCY
        audioTrack = track
        opusDecoder = decoder
        lastErrorMessage = null
        jitterBuffer.clear()
        running.set(true)

        runCatching { track.play() }.onFailure { err ->
            lastErrorMessage = "Falha em AudioTrack.play(): ${err.message}"
            stopLocked()
            return false
        }

        val worker = Thread({ playbackLoop(decoder, track) }, PLAYBACK_THREAD_NAME).apply {
            isDaemon = true
            priority = Thread.MAX_PRIORITY
        }
        playbackThread = worker
        worker.start()

        publishStats()
        return true
    }

    /**
     * Enfileira um pacote `AudioFramePacket` (Opus 48 kHz estéreo) no micro-jitter buffer adaptativo.
     */
    fun submitAudioPacket(packet: AudioFramePacket) {
        if (!running.get() || packet.opusData.isEmpty()) return
        jitterBuffer.enqueue(packet)
    }

    /**
     * Sobrecarga conveniente para escrita direta a partir de bytes já decodificados do UDP.
     */
    fun submitOpusFrame(audioSeq: Int, ptsUs: Long, opusData: ByteArray) {
        if (!running.get() || opusData.isEmpty()) return
        jitterBuffer.enqueue(
            AudioFramePacket(
                audioSeq = audioSeq,
                ptsUs = ptsUs,
                opusData = opusData,
            ),
        )
    }

    fun snapshotStats(): AudioPlayerStats {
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

        val worker = playbackThread
        playbackThread = null
        if (worker != null && worker !== Thread.currentThread()) {
            try {
                worker.join(PLAYBACK_JOIN_TIMEOUT_MS)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
            }
        }

        jitterBuffer.clear()

        val decoder = opusDecoder
        opusDecoder = null
        if (decoder != null) {
            runCatching { decoder.stop() }
            runCatching { decoder.release() }
        }

        val track = audioTrack
        audioTrack = null
        if (track != null) {
            runCatching { track.pause() }
            runCatching { track.flush() }
            runCatching { track.stop() }
            runCatching { track.release() }
        }

        lowLatencyTrackActive = false
        publishStats()
    }

    private fun createLowLatencyAudioTrack(): AudioTrack? = runCatching {
        val attributes = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_GAME)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()

        val format = AudioFormat.Builder()
            .setSampleRate(SAMPLE_RATE_HZ)
            .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .build()

        val minBufferBytes = AudioTrack.getMinBufferSize(
            SAMPLE_RATE_HZ,
            AudioFormat.CHANNEL_OUT_STEREO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        val bufferSizeBytes = if (minBufferBytes > 0) {
            maxOf(minBufferBytes, FRAME_PCM16_BYTES)
        } else {
            FRAME_PCM16_BYTES * 2
        }

        AudioTrack.Builder()
            .setAudioAttributes(attributes)
            .setAudioFormat(format)
            .setBufferSizeInBytes(bufferSizeBytes)
            .setTransferMode(AudioTrack.MODE_STREAM)
            .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            .build()
    }.getOrNull()

    private fun createAndStartOpusDecoder(): MediaCodec? {
        var codec: MediaCodec? = null
        return try {
            val format = buildOpusMediaFormat(
                sampleRateHz = SAMPLE_RATE_HZ,
                channels = CHANNEL_COUNT,
                preSkipSamples = preSkipSamples,
                seekPreRollNs = seekPreRollNs,
            )
            codec = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_AUDIO_OPUS)
            codec.configure(format, null, null, 0)
            codec.start()
            codec
        } catch (e: Exception) {
            runCatching { codec?.release() }
            lastErrorMessage = "Falha ao configurar decoder audio/opus: ${e.message}"
            null
        }
    }

    private fun playbackLoop(decoder: MediaCodec, track: AudioTrack) {
        runCatching {
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        }
        val info = MediaCodec.BufferInfo()
        var scratchPcm = ByteArray(FRAME_PCM16_BYTES * 2)

        while (running.get()) {
            var didWork = false

            val nextPacket = jitterBuffer.poll()
            if (nextPacket != null) {
                didWork = true
                feedOpusPacket(decoder, nextPacket)
            }

            try {
                while (running.get()) {
                    val outIndex = decoder.dequeueOutputBuffer(info, if (didWork) 0L else DRAIN_WAIT_US)
                    if (outIndex < 0) break
                    didWork = true
                    if (info.size > 0) {
                        val outBuf = decoder.getOutputBuffer(outIndex)
                        if (outBuf != null) {
                            if (scratchPcm.size < info.size) {
                                scratchPcm = ByteArray(info.size)
                            }
                            outBuf.position(info.offset)
                            outBuf.limit(info.offset + info.size)
                            outBuf.get(scratchPcm, 0, info.size)
                            writePcmNonBlocking(track, scratchPcm, info.size)
                            playedFrames.incrementAndGet()
                        }
                    }
                    decoder.releaseOutputBuffer(outIndex, false)
                }
            } catch (e: Exception) {
                decodeErrors.incrementAndGet()
                lastErrorMessage = "Erro no loop audio/opus: ${e.message}"
            }

            if (!didWork && running.get()) {
                try {
                    Thread.sleep(IDLE_POLL_SLEEP_MS)
                } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                    break
                }
            }
        }
    }

    private fun feedOpusPacket(decoder: MediaCodec, packet: AudioFramePacket) {
        try {
            val inIndex = decoder.dequeueInputBuffer(INPUT_WAIT_US)
            if (inIndex < 0) {
                decodeErrors.incrementAndGet()
                return
            }
            val inBuf = decoder.getInputBuffer(inIndex)
            if (inBuf == null || inBuf.capacity() < packet.opusData.size) {
                decoder.queueInputBuffer(inIndex, 0, 0, packet.ptsUs, 0)
                decodeErrors.incrementAndGet()
                return
            }
            inBuf.clear()
            inBuf.put(packet.opusData)
            decoder.queueInputBuffer(inIndex, 0, packet.opusData.size, packet.ptsUs, 0)
        } catch (e: Exception) {
            decodeErrors.incrementAndGet()
            lastErrorMessage = "Erro ao alimentar pacote Opus: ${e.message}"
        }
    }

    private fun writePcmNonBlocking(track: AudioTrack, data: ByteArray, size: Int) {
        var offset = 0
        var emptyWrites = 0
        while (running.get() && offset < size && emptyWrites < MAX_EMPTY_WRITES) {
            val written = track.write(data, offset, size - offset, AudioTrack.WRITE_NON_BLOCKING)
            when {
                written > 0 -> {
                    offset += written
                    emptyWrites = 0
                }
                written == 0 -> {
                    emptyWrites++
                    try {
                        Thread.sleep(1L)
                    } catch (_: InterruptedException) {
                        Thread.currentThread().interrupt()
                        break
                    }
                }
                else -> break
            }
        }
    }

    private fun publishStats() {
        statsSnapshot.set(
            AudioPlayerStats(
                isRunning = running.get(),
                sampleRateHz = SAMPLE_RATE_HZ,
                channels = CHANNEL_COUNT,
                performanceModeLowLatency = lowLatencyTrackActive,
                bufferedFrames = jitterBuffer.bufferedFrames,
                bufferedDurationMs = jitterBuffer.bufferedDurationMs,
                playedFrames = playedFrames.get(),
                droppedBurstFrames = jitterBuffer.droppedBurstFrames,
                droppedLateFrames = jitterBuffer.droppedLateFrames,
                underrunCount = jitterBuffer.underrunCount,
                decodeErrors = decodeErrors.get(),
                lastError = lastErrorMessage,
            ),
        )
    }

    companion object {
        const val SAMPLE_RATE_HZ = 48_000
        const val CHANNEL_COUNT = 2
        const val FRAME_DURATION_MS = 10
        const val OPUS_HEAD_BYTES = 19
        const val DEFAULT_SEEK_PRE_ROLL_NS = 80_000_000L

        private const val SAMPLES_PER_FRAME_10MS = SAMPLE_RATE_HZ * FRAME_DURATION_MS / 1000 // 480
        private const val FRAME_PCM16_BYTES = SAMPLES_PER_FRAME_10MS * CHANNEL_COUNT * 2 // 1920
        private const val PLAYBACK_THREAD_NAME = "LunaAudioPlayer"
        private const val PLAYBACK_JOIN_TIMEOUT_MS = 400L
        private const val INPUT_WAIT_US = 2_000L
        private const val DRAIN_WAIT_US = 2_000L
        private const val IDLE_POLL_SLEEP_MS = 2L
        private const val MAX_EMPTY_WRITES = 8

        /**
         * Constrói o `MediaFormat` para decodificação `audio/opus` com os 3 buffers CSD exigidos
         * pelo `MediaCodec` (`csd-0`: `OpusHead` 19B, `csd-1`: `codecDelayNs`, `csd-2`: `seekPreRollNs`).
         */
        fun buildOpusMediaFormat(
            sampleRateHz: Int = SAMPLE_RATE_HZ,
            channels: Int = CHANNEL_COUNT,
            preSkipSamples: Int = 0,
            seekPreRollNs: Long = DEFAULT_SEEK_PRE_ROLL_NS,
        ): MediaFormat {
            val codecDelayNs = (preSkipSamples.coerceAtLeast(0).toLong() * 1_000_000_000L) /
                SAMPLE_RATE_HZ.toLong()
            return MediaFormat.createAudioFormat(
                MediaFormat.MIMETYPE_AUDIO_OPUS,
                sampleRateHz,
                channels,
            ).apply {
                setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 4000)
                setByteBuffer("csd-0", ByteBuffer.wrap(buildOpusHeadCsd(channels, sampleRateHz, preSkipSamples)))
                setByteBuffer("csd-1", ByteBuffer.wrap(buildNanosecondsCsd(codecDelayNs)))
                setByteBuffer("csd-2", ByteBuffer.wrap(buildNanosecondsCsd(seekPreRollNs)))
            }
        }

        /**
         * Constrói o cabeçalho RFC 7845 `OpusHead` de exatamente 19 bytes (Little-Endian).
         */
        fun buildOpusHeadCsd(
            channels: Int = CHANNEL_COUNT,
            sampleRateHz: Int = SAMPLE_RATE_HZ,
            preSkipSamples: Int = 0,
        ): ByteArray = ByteBuffer.allocate(OPUS_HEAD_BYTES)
            .order(ByteOrder.LITTLE_ENDIAN)
            .apply {
                put('O'.code.toByte())
                put('p'.code.toByte())
                put('u'.code.toByte())
                put('s'.code.toByte())
                put('H'.code.toByte())
                put('e'.code.toByte())
                put('a'.code.toByte())
                put('d'.code.toByte())
                put(0x01.toByte()) // versão OpusHead
                put(channels.coerceIn(1, 2).toByte())
                putShort(preSkipSamples.coerceIn(0, 0xFFFF).toShort())
                putInt(sampleRateHz)
                putShort(0.toShort()) // ganho de saída = 0 dB
                put(0x00.toByte()) // channel mapping family = 0 (mono/estéreo)
            }
            .array()

        /**
         * Serializa `codecDelayNs` (`csd-1`) ou `seekPreRollNs` (`csd-2`) em 8 bytes Little-Endian.
         */
        fun buildNanosecondsCsd(nanos: Long): ByteArray =
            ByteBuffer.allocate(8)
                .order(ByteOrder.LITTLE_ENDIAN)
                .putLong(nanos.coerceAtLeast(0L))
                .array()
    }
}
