package com.lunamobile.client.stream

import com.lunamobile.client.protocol.AudioFramePacket
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.sin

class LowLatencyAudioPlayerTest {

    // Espelho de teste exato de `PcmOpusTocEncoder` em `crates/capture-audio/src/codec.rs`
    private object ReferenceRustAdpcmEncoder {
        private val indexTable = intArrayOf(
            -1, -1, -1, -1, 2, 4, 6, 8,
            -1, -1, -1, -1, 2, 4, 6, 8,
        )
        private val stepTable = intArrayOf(
            7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
            73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
            494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
            2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
            10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
        )

        fun encode(
            channels: Int,
            frames: Int,
            pcm: ShortArray,
            initialPredictors: IntArray = IntArray(channels),
            initialStepIndices: IntArray = IntArray(channels),
            tocByte: Byte = 0xEC.toByte(),
        ): ByteArray {
            val totalSamples = frames * channels
            require(pcm.size == totalSamples)
            val nibbleBytes = (totalSamples + 1) / 2
            val buf = ByteBuffer.allocate(7 + channels * 4 + nibbleBytes).order(ByteOrder.BIG_ENDIAN)
            buf.put(tocByte)
            buf.put('L'.code.toByte())
            buf.put('A'.code.toByte())
            buf.put('1'.code.toByte())
            buf.put(channels.toByte())
            buf.putShort(frames.toShort())

            val predictors = initialPredictors.copyOf()
            val stepIndices = initialStepIndices.copyOf()
            for (c in 0 until channels) {
                buf.putShort(predictors[c].toShort())
                buf.put(stepIndices[c].toByte())
                buf.put(0.toByte())
            }

            var pendingLow = -1
            for (i in 0 until totalSamples) {
                val ch = i % channels
                val step = stepTable[stepIndices[ch]]
                var diff = pcm[i].toInt() - predictors[ch]
                var nibble = 0
                if (diff < 0) {
                    nibble = 8
                    diff = -diff
                }
                var vpdiff = step shr 3
                if (diff >= step) {
                    nibble = nibble or 4
                    diff -= step
                    vpdiff += step
                }
                val step2 = step shr 1
                if (diff >= step2) {
                    nibble = nibble or 2
                    diff -= step2
                    vpdiff += step2
                }
                val step4 = step shr 2
                if (diff >= step4) {
                    nibble = nibble or 1
                    vpdiff += step4
                }
                predictors[ch] = if ((nibble and 8) != 0) {
                    predictors[ch] - vpdiff
                } else {
                    predictors[ch] + vpdiff
                }.coerceIn(-32768, 32767)
                stepIndices[ch] = (stepIndices[ch] + indexTable[nibble]).coerceIn(0, stepTable.lastIndex)

                if (pendingLow < 0) {
                    pendingLow = nibble and 0x0F
                } else {
                    buf.put((pendingLow or ((nibble and 0x0F) shl 4)).toByte())
                    pendingLow = -1
                }
            }
            if (pendingLow >= 0) {
                buf.put(pendingLow.toByte())
            }
            return buf.array()
        }
    }

    @Test
    fun detectsAndDecodesStereoLa1PacketMatchingRustCodec() {
        val frames = 480 // 10 ms @ 48 kHz
        val stereoPcm = ShortArray(frames * 2) { idx ->
            val frame = idx / 2
            val isRight = idx % 2 == 1
            val freq = if (isRight) 880.0 else 440.0
            (sin(2.0 * PI * freq * frame / 48_000.0) * 12_000.0).toInt().toShort()
        }

        val packet = ReferenceRustAdpcmEncoder.encode(
            channels = 2,
            frames = frames,
            pcm = stereoPcm,
            initialPredictors = intArrayOf(123, -456),
            initialStepIndices = intArrayOf(5, 9),
        )
        // 7B header + 2*4B estado + 960/2B nibbles = 495 bytes exatos (mesmo tamanho documentado no Rust!)
        assertEquals(495, packet.size)
        assertTrue(LunaAdpcmDecoder.isLunaAdpcmPacket(packet))
        assertFalse(LunaAdpcmDecoder.isLunaAdpcmPacket(byteArrayOf(0xFC.toByte(), 0x01, 0x02, 0x03)))

        val decoded = LunaAdpcmDecoder.decodeToPcm16Samples(packet)
        assertEquals(2, decoded.channels)
        assertEquals(frames, decoded.frames)
        assertEquals(frames * 2, decoded.samples.size)

        // Verifica fidelidade (SNR > 20 dB, mesmo critério de crates/capture-audio/src/lib.rs)
        // e ordenação Little-Endian para AudioTrack.
        var signalEnergy = 0.0
        var noiseEnergy = 0.0
        for (i in stereoPcm.indices) {
            val orig = stereoPcm[i].toDouble()
            val err = orig - decoded.samples[i].toDouble()
            signalEnergy += orig * orig
            noiseEnergy += err * err
        }
        val snrDb = 10.0 * kotlin.math.log10(signalEnergy / noiseEnergy.coerceAtLeast(1.0))
        assertTrue("SNR ADPCM abaixo do esperado: $snrDb dB", snrDb > 20.0)

        // Garante isolamento entre os estados L/R (canal direito em silêncio não pode vazar do esquerdo).
        val leftOnly = ShortArray(frames * 2) { idx ->
            if (idx % 2 == 0) {
                (sin(2.0 * PI * 1_000.0 * (idx / 2) / 48_000.0) * 14_000.0).toInt().toShort()
            } else {
                0
            }
        }
        val leftOnlyPkt = ReferenceRustAdpcmEncoder.encode(channels = 2, frames = frames, pcm = leftOnly)
        val leftOnlyDec = LunaAdpcmDecoder.decodeToPcm16Samples(leftOnlyPkt)
        var rightPeak = 0
        for (f in 0 until frames) {
            val r = abs(leftOnlyDec.samples[f * 2 + 1].toInt())
            if (r > rightPeak) rightPeak = r
        }
        assertTrue("canal direito silencioso vazou: $rightPeak", rightPeak <= 16)

        val pcmLe = LunaAdpcmDecoder.decodeToStereoPcm16LeBytes(packet)
        assertEquals(frames * 2 * 2, pcmLe.size)
        val firstSampleLe = ByteBuffer.wrap(pcmLe, 0, 2).order(ByteOrder.LITTLE_ENDIAN).short
        assertEquals(decoded.samples[0], firstSampleLe)
    }

    @Test
    fun decodesExactGoldenLa1VectorBitForBit() {
        // Vetor dourado manual (1 canal, 2 frames, predictor = -100, step_index = 0 -> step = 7):
        // sample 0 nibble = 0x5 (+4,+1): vpdiff = (7>>3)+7+(7>>2) = 0+7+1 = 8 -> pred = -92, idx = 0+4 = 4 (step = 11)
        // sample 1 nibble = 0xC (-4): vpdiff = (11>>3)+11 = 1+11 = 12 -> pred = -104, idx = 4+2 = 6
        val packet = byteArrayOf(
            0xE8.toByte(), // TOC mono 10ms
            'L'.code.toByte(),
            'A'.code.toByte(),
            '1'.code.toByte(),
            0x01, // channels = 1
            0x00, 0x02, // frames = 2 (BE)
            0xFF.toByte(), 0x9C.toByte(), // predictor = -100 (BE i16)
            0x00, // step_index = 0
            0x00, // reserved
            0xC5.toByte(), // low=0x5 (sample 0), high=0xC (sample 1)
        )
        val decoded = LunaAdpcmDecoder.decodeToPcm16Samples(packet)
        assertEquals(1, decoded.channels)
        assertEquals(2, decoded.frames)
        assertArrayEquals(shortArrayOf(-92, -104), decoded.samples)

        // Na saída estéreo LE, cada amostra mono deve ser duplicada para L e R.
        val stereoLe = LunaAdpcmDecoder.decodeToStereoPcm16LeBytes(packet)
        assertEquals(8, stereoLe.size)
        val shorts = ShortArray(4)
        ByteBuffer.wrap(stereoLe).order(ByteOrder.LITTLE_ENDIAN).asShortBuffer().get(shorts)
        assertArrayEquals(shortArrayOf(-92, -92, -104, -104), shorts)
    }

    @Test
    fun rejectsMalformedLa1PacketsAndOutOfRangeStepIndex() {
        val truncated = byteArrayOf(0xEC.toByte(), 'L'.code.toByte(), 'A'.code.toByte(), '1'.code.toByte(), 2)
        try {
            LunaAdpcmDecoder.decodeToPcm16Samples(truncated)
            fail("esperava erro de pacote truncado")
        } catch (_: IllegalArgumentException) {
            // ok
        }

        val badStep = byteArrayOf(
            0xE8.toByte(),
            'L'.code.toByte(),
            'A'.code.toByte(),
            '1'.code.toByte(),
            1,
            0x00, 0x01,
            0x00, 0x00,
            89, // >= IMA_STEP_TABLE.size (89)
            0x00,
            0x00,
        )
        try {
            LunaAdpcmDecoder.decodeToPcm16Samples(badStep)
            fail("esperava erro de step_index fora do intervalo")
        } catch (_: IllegalArgumentException) {
            // ok
        }
    }

    @Test
    fun jitterBufferHandlesSeqWrapAroundAndBurstShedding() {
        val jb = AdaptiveAudioJitterBuffer(targetDelayMs = 20, maxQueueMs = 30, frameDurationMs = 10)
        // Envia 4 pacotes atravessando wrap 65534 -> 1 (max 3 frames = 30 ms).
        jb.enqueue(AudioFramePacket(65534, 0L, byteArrayOf(1)))
        jb.enqueue(AudioFramePacket(65535, 10_000L, byteArrayOf(2)))
        jb.enqueue(AudioFramePacket(0, 20_000L, byteArrayOf(3)))
        jb.enqueue(AudioFramePacket(1, 30_000L, byteArrayOf(4)))

        assertEquals(3, jb.bufferedFrames)
        assertEquals(1L, jb.droppedBurstFrames)

        val first = jb.poll()
        assertNotNull(first)
        assertEquals(65535, first!!.audioSeq)
        assertEquals(0, jb.poll()!!.audioSeq)
        assertEquals(1, jb.poll()!!.audioSeq)
        assertNull(jb.poll())
        assertEquals(1L, jb.underrunCount)

        // Pacote atrasado já reproduzido deve ser descartado.
        jb.enqueue(AudioFramePacket(0, 20_000L, byteArrayOf(3)))
        assertEquals(1L, jb.droppedLateFrames)
    }

    @Test
    fun buildsValid19ByteOpusHeadAndDecodesUdpKeyHex() {
        val opusHead = LowLatencyAudioPlayer.buildOpusHeadCsd(
            channels = 2,
            sampleRateHz = 48_000,
            preSkipSamples = 312,
        )
        assertEquals(19, opusHead.size)
        assertEquals("OpusHead", opusHead.decodeToString(0, 8))
        val buf = ByteBuffer.wrap(opusHead).order(ByteOrder.LITTLE_ENDIAN)
        buf.position(8)
        assertEquals(1, buf.get().toInt())
        assertEquals(2, buf.get().toInt())
        assertEquals(312, buf.short.toInt())
        assertEquals(48_000, buf.int)

        val hex = "00112233445566778899aabbccddeeff0123456789abcdef0123456789abcdef"
        val key = SessionKeyHexCodec.decodeKey32(hex)
        assertEquals(32, key.size)
        assertEquals(0x00.toByte(), key[0])
        assertEquals(0xEF.toByte(), key[31])

        try {
            SessionKeyHexCodec.decodeKey32("abcd")
            fail("esperava erro para chave != 64 chars hex")
        } catch (_: IllegalArgumentException) {
            // ok
        }
    }
}
