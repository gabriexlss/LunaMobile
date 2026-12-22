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
 * Resultado da decodificação de um pacote `b"LA1"` IMA-ADPCM puro-Rust (`crates/capture-audio/src/codec.rs`).
 */
data class DecodedAdpcmFrame(
    val channels: Int,
    val frames: Int,
    val samples: ShortArray,
) {
    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is DecodedAdpcmFrame) return false
        return channels == other.channels &&
            frames == other.frames &&
            samples.contentEquals(other.samples)
    }

    override fun hashCode(): Int {
        var result = channels
        result = 31 * result + frames
        result = 31 * result + samples.contentHashCode()
        return result
    }
}

/**
 * Decodificador puro-Kotlin compatível byte-a-byte com `PcmOpusTocEncoder` em
 * `crates/capture-audio/src/codec.rs`:
 *
 * Layout:
 * - `[0]` (`u8`): byte Opus TOC hint (`0xE8`/`0xEC`/`0xF8`/`0xFC`)
 * - `[1..4]` (`3 B`): magic `b"LA1"` (`0x4C, 0x41, 0x31`)
 * - `[4]` (`u8`): contagem de canais (`1` ou `2`)
 * - `[5..7]` (`u16 BE`): número de frames por canal
 * - `[7 .. 7 + channels * 4]`: estado inicial por canal (`predictor: i16 BE`, `step_index: u8`, `reserved: u8`)
 * - restante: nibbles IMA-ADPCM empacotados (amostra par no nibble baixo, ímpar no alto)
 */
object LunaAdpcmDecoder {
    const val MAGIC_0: Byte = 'L'.code.toByte()
    const val MAGIC_1: Byte = 'A'.code.toByte()
    const val MAGIC_2: Byte = '1'.code.toByte()
    const val HEADER_FIXED_BYTES: Int = 7
    const val CHANNEL_STATE_BYTES: Int = 4

    private val IMA_INDEX_TABLE = intArrayOf(
        -1, -1, -1, -1, 2, 4, 6, 8,
        -1, -1, -1, -1, 2, 4, 6, 8,
    )

    private val IMA_STEP_TABLE = intArrayOf(
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
        73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
        494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
        2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
        10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
    )

    /**
     * Identifica se o payload começa com `[toc, 'L', 'A', '1']`.
     */
    fun isLunaAdpcmPacket(payload: ByteArray): Boolean =
        payload.size >= 4 &&
            payload[1] == MAGIC_0 &&
            payload[2] == MAGIC_1 &&
            payload[3] == MAGIC_2

    /**
     * Decodifica um pacote `b"LA1"` em amostras `ShortArray` intercaladas (`L, R, L, R...` ou mono).
     */
    fun decodeToPcm16Samples(packet: ByteArray): DecodedAdpcmFrame {
        if (packet.size < HEADER_FIXED_BYTES) {
            throw IllegalArgumentException(
                "pacote LA1 truncado (cabeçalho menor que $HEADER_FIXED_BYTES bytes: ${packet.size})",
            )
        }
        if (!isLunaAdpcmPacket(packet)) {
            throw IllegalArgumentException("marcador de formato LA1 inválido")
        }

        val channels = packet[4].toInt() and 0xFF
        if (channels != 1 && channels != 2) {
            throw IllegalArgumentException("contagem de canais inválida no pacote LA1: $channels")
        }

        val frames = ((packet[5].toInt() and 0xFF) shl 8) or (packet[6].toInt() and 0xFF)
        val stateEnd = HEADER_FIXED_BYTES + channels * CHANNEL_STATE_BYTES
        if (packet.size < stateEnd) {
            throw IllegalArgumentException("pacote LA1 truncado (estado ADPCM incompleto)")
        }

        val totalSamples = frames * channels
        val expectedNibbleBytes = (totalSamples + 1) / 2
        val availableDataBytes = packet.size - stateEnd
        if (availableDataBytes < expectedNibbleBytes) {
            throw IllegalArgumentException(
                "pacote LA1 truncado: $availableDataBytes bytes de dados, esperado $expectedNibbleBytes",
            )
        }

        val predictors = IntArray(channels)
        val stepIndices = IntArray(channels)
        for (c in 0 until channels) {
            val off = HEADER_FIXED_BYTES + c * CHANNEL_STATE_BYTES
            val rawPred = ((packet[off].toInt() and 0xFF) shl 8) or (packet[off + 1].toInt() and 0xFF)
            predictors[c] = rawPred.toShort().toInt()
            val idx = packet[off + 2].toInt() and 0xFF
            if (idx >= IMA_STEP_TABLE.size) {
                throw IllegalArgumentException("índice de passo ADPCM fora do intervalo: $idx")
            }
            stepIndices[c] = idx
        }

        val out = ShortArray(totalSamples)
        for (i in 0 until totalSamples) {
            val byteVal = packet[stateEnd + (i / 2)].toInt() and 0xFF
            val nibble = if (i % 2 == 0) (byteVal and 0x0F) else (byteVal ushr 4)
            val ch = i % channels
            val step = IMA_STEP_TABLE[stepIndices[ch]]
            var vpdiff = step shr 3
            if ((nibble and 4) != 0) vpdiff += step
            if ((nibble and 2) != 0) vpdiff += step shr 1
            if ((nibble and 1) != 0) vpdiff += step shr 2

            var pred = predictors[ch]
            if ((nibble and 8) != 0) {
                pred -= vpdiff
            } else {
                pred += vpdiff
            }
            pred = pred.coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt())
            predictors[ch] = pred
            stepIndices[ch] = (stepIndices[ch] + IMA_INDEX_TABLE[nibble]).coerceIn(0, IMA_STEP_TABLE.lastIndex)
            out[i] = pred.toShort()
        }

        return DecodedAdpcmFrame(channels = channels, frames = frames, samples = out)
    }

    /**
     * Decodifica diretamente para PCM16 estéreo Little-Endian pronto para `AudioTrack.write`.
     * Pacotes mono são duplicados para L e R preservando duração e altura tonal.
     */
    fun decodeToStereoPcm16LeBytes(packet: ByteArray): ByteArray {
        val decoded = decodeToPcm16Samples(packet)
        val stereoBytes = ByteArray(decoded.frames * 2 * 2)
        if (decoded.channels == 2) {
            for (i in decoded.samples.indices) {
                val s = decoded.samples[i].toInt()
                val byteOff = i * 2
                stereoBytes[byteOff] = (s and 0xFF).toByte()
                stereoBytes[byteOff + 1] = ((s ushr 8) and 0xFF).toByte()
            }
        } else {
            for (f in 0 until decoded.frames) {
                val s = decoded.samples[f].toInt()
                val lo = (s and 0xFF).toByte()
                val hi = ((s ushr 8) and 0xFF).toByte()
                val byteOff = f * 4
                stereoBytes[byteOff] = lo
                stereoBytes[byteOff + 1] = hi
                stereoBytes[byteOff + 2] = lo
                stereoBytes[byteOff + 3] = hi
            }
        }
        return stereoBytes
    }
}

/**
 * Métricas do reprodutor de áudio de baixa latência (`AudioTrack` Fast Track + `LA1`/Opus).
 */
data class AudioPlayerStats(
    val isRunning: Boolean = false,
    val sampleRateHz: Int = LowLatencyAudioPlayer.SAMPLE_RATE_HZ,
    val channels: Int = LowLatencyAudioPlayer.CHANNEL_COUNT,
    val performanceModeLowLatency: Boolean = false,
    val bufferedFrames: Int = 0,
    val bufferedDurationMs: Int = 0,
    val playedFrames: Long = 0L,
    val adpcmFramesPlayed: Long = 0L,
    val opusFramesPlayed: Long = 0L,
    val droppedBurstFrames: Long = 0L,
    val droppedLateFrames: Long = 0L,
    val underrunCount: Long = 0L,
    val decodeErrors: Long = 0L,
    val lastError: String? = null,
)

/**
 * Micro-jitter buffer adaptativo para quadros de 10 ms: mantém fila máxima de ~30–40 ms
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
 * - Decodificação automática **puro-Kotlin `b"LA1"` IMA-ADPCM** (paridade exata com `crates/capture-audio/src/codec.rs`)
 * - Fallback lazy para **`MediaCodec` (`audio/opus`)** com headers CSD padrão (`OpusHead` 19B + `codecDelayNs` + `seekPreRollNs`)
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
    private val adpcmFramesPlayed = AtomicLong(0L)
    private val opusFramesPlayed = AtomicLong(0L)
    private val decodeErrors = AtomicLong(0L)
    private val statsSnapshot = AtomicReference(AudioPlayerStats())

    private val jitterBuffer = AdaptiveAudioJitterBuffer(
        targetDelayMs = targetDelayMs,
        maxQueueMs = maxQueueMs,
        frameDurationMs = FRAME_DURATION_MS,
    )

    private var audioTrack: AudioTrack? = null
    private var opusDecoder: MediaCodec? = null
    private var opusInitFailed = false
    private var playbackThread: Thread? = null
    private var lowLatencyTrackActive = false
    private var lastErrorMessage: String? = null

    val isRunning: Boolean
        get() = running.get()

    /**
     * Inicializa o `AudioTrack` Fast Track. O decoder `MediaCodec` (`audio/opus`) é criado sob
     * demanda apenas se chegarem pacotes Opus padrão (fora do marcador `b"LA1"`).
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

        lowLatencyTrackActive =
            track.performanceMode == AudioTrack.PERFORMANCE_MODE_LOW_LATENCY
        audioTrack = track
        opusDecoder = null
        opusInitFailed = false
        lastErrorMessage = null
        jitterBuffer.clear()
        running.set(true)

        runCatching { track.play() }.onFailure { err ->
            lastErrorMessage = "Falha em AudioTrack.play(): ${err.message}"
            stopLocked()
            return false
        }

        val worker = Thread({ playbackLoop(track) }, PLAYBACK_THREAD_NAME).apply {
            isDaemon = true
            priority = Thread.MAX_PRIORITY
        }
        playbackThread = worker
        worker.start()

        publishStats()
        return true
    }

    /**
     * Enfileira um pacote `AudioFramePacket` (`b"LA1"` IMA-ADPCM ou Opus 48 kHz estéreo)
     * no micro-jitter buffer adaptativo.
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
        opusInitFailed = false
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

    private fun getOrCreateOpusDecoder(): MediaCodec? {
        opusDecoder?.let { return it }
        if (opusInitFailed) return null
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
            opusDecoder = codec
            codec
        } catch (e: Exception) {
            runCatching { codec?.release() }
            opusInitFailed = true
            lastErrorMessage = "Falha ao configurar decoder audio/opus: ${e.message}"
            null
        }
    }

    private fun playbackLoop(track: AudioTrack) {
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
                if (LunaAdpcmDecoder.isLunaAdpcmPacket(nextPacket.opusData)) {
                    decodeAndWriteAdpcm(track, nextPacket.opusData)
                } else {
                    val decoder = getOrCreateOpusDecoder()
                    if (decoder != null) {
                        feedOpusPacket(decoder, nextPacket)
                    } else {
                        decodeErrors.incrementAndGet()
                    }
                }
            }

            val activeOpus = opusDecoder
            if (activeOpus != null) {
                try {
                    while (running.get()) {
                        val outIndex = activeOpus.dequeueOutputBuffer(info, if (didWork) 0L else DRAIN_WAIT_US)
                        if (outIndex < 0) break
                        didWork = true
                        if (info.size > 0) {
                            val outBuf = activeOpus.getOutputBuffer(outIndex)
                            if (outBuf != null) {
                                if (scratchPcm.size < info.size) {
                                    scratchPcm = ByteArray(info.size)
                                }
                                outBuf.position(info.offset)
                                outBuf.limit(info.offset + info.size)
                                outBuf.get(scratchPcm, 0, info.size)
                                writePcmNonBlocking(track, scratchPcm, info.size)
                                playedFrames.incrementAndGet()
                                opusFramesPlayed.incrementAndGet()
                            }
                        }
                        activeOpus.releaseOutputBuffer(outIndex, false)
                    }
                } catch (e: Exception) {
                    decodeErrors.incrementAndGet()
                    lastErrorMessage = "Erro no loop audio/opus: ${e.message}"
                }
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

    private fun decodeAndWriteAdpcm(track: AudioTrack, payload: ByteArray) {
        try {
            val pcmBytes = LunaAdpcmDecoder.decodeToStereoPcm16LeBytes(payload)
            writePcmNonBlocking(track, pcmBytes, pcmBytes.size)
            playedFrames.incrementAndGet()
            adpcmFramesPlayed.incrementAndGet()
        } catch (e: Exception) {
            decodeErrors.incrementAndGet()
            lastErrorMessage = "Erro ao decodificar pacote LA1 IMA-ADPCM: ${e.message}"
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
                adpcmFramesPlayed = adpcmFramesPlayed.get(),
                opusFramesPlayed = opusFramesPlayed.get(),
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
