package com.lunamobile.client.security

import com.lunamobile.client.protocol.AudioFramePacket
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.PacketType
import com.lunamobile.client.protocol.ProtocolException
import com.lunamobile.client.protocol.TouchAction
import com.lunamobile.client.protocol.TouchBatchPacket
import com.lunamobile.client.protocol.TouchPointer
import com.lunamobile.client.protocol.UdpPacketHeader
import com.lunamobile.client.protocol.VideoFragment
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

class AeadUdpTransportTest {

    private fun testKey(seed: Int = 0x11): ByteArray =
        ByteArray(AeadUdpCipher.KEY_SIZE_BYTES) { idx -> ((seed + idx * 7) and 0xFF).toByte() }

    @Test
    fun chaCha20Poly1305RoundtripWith12ByteAadAndRustCompatibleNonce() {
        val key = testKey(0x2A)
        val cipher = AeadUdpCipher(key)
        val sessionId = 0x00AB_CDEF
        val packetSeq = 0x0102_0304_0506_0708L

        val expectedNonce = byteArrayOf(
            0x00,
            0xAB.toByte(),
            0xCD.toByte(),
            0xEF.toByte(),
            0x01,
            0x02,
            0x03,
            0x04,
            0x05,
            0x06,
            0x07,
            0x08,
        )
        assertArrayEquals(expectedNonce, AeadUdpCipher.buildNonce(sessionId, packetSeq))

        val header = UdpPacketHeader(
            packetType = PacketType.TouchBatch,
            sessionId = sessionId,
            packetSeq = packetSeq,
        )
        val touchBatch = TouchBatchPacket(
            batchSeq = 42,
            action = TouchAction.Down,
            actionPointerId = 0,
            activePointersBitmask = 0b0001,
            pointers = listOf(
                TouchPointer(
                    pointerId = 0,
                    toolType = LunaProtocolConstants.TOUCH_TOOL_TYPE_FINGER,
                    x = 1080,
                    y = 540,
                    pressureU16 = 65535,
                ),
            ),
        )
        val payloadBuf = ByteBuffer.allocate(LunaProtocolConstants.MAX_TOUCH_BATCH_PAYLOAD_BYTES)
            .order(ByteOrder.BIG_ENDIAN)
        touchBatch.encodePayload(payloadBuf)
        val plaintext = ByteArray(payloadBuf.position())
        payloadBuf.flip()
        payloadBuf.get(plaintext)

        val wirePacket = cipher.seal(header, plaintext)
        assertEquals(
            LunaProtocolConstants.UDP_HEADER_AAD_BYTES + plaintext.size + LunaProtocolConstants.AEAD_TAG_BYTES,
            wirePacket.size,
        )
        assertTrue(wirePacket.size <= LunaProtocolConstants.MAX_UDP_PACKET_BYTES)

        // Cabeçalho AAD de 12 bytes deve permanecer em claro no início do datagrama
        val expectedHeaderBytes = ByteBuffer.allocate(12).order(ByteOrder.BIG_ENDIAN).also {
            header.encode(it)
        }.array()
        assertArrayEquals(expectedHeaderBytes, wirePacket.copyOfRange(0, 12))

        val decrypted = cipher.open(wirePacket, expectedSessionId = sessionId)
        assertEquals(header, decrypted.header)
        assertArrayEquals(plaintext, decrypted.plaintext)

        val decodedTouch = TouchBatchPacket.decodePayload(
            ByteBuffer.wrap(decrypted.plaintext).order(ByteOrder.BIG_ENDIAN),
        )
        assertEquals(touchBatch, decodedTouch)
    }

    @Test
    fun rejectsTamperedCiphertextTamperedAadWrongKeyAndOversizedMtu() {
        val cipher = AeadUdpCipher(testKey(0x33))
        val otherCipher = AeadUdpCipher(testKey(0x99))
        val header = UdpPacketHeader(
            packetType = PacketType.VideoFrag,
            sessionId = 0x0012_3456,
            packetSeq = 77L,
        )
        val plaintext = "LunaMobile-ChaCha20-Poly1305-payload".encodeToByteArray()
        val sealed = cipher.seal(header, plaintext)

        // 1. Adulteração no ciphertext
        val tamperedCiphertext = sealed.copyOf()
        tamperedCiphertext[LunaProtocolConstants.UDP_HEADER_AAD_BYTES + 3] =
            (tamperedCiphertext[LunaProtocolConstants.UDP_HEADER_AAD_BYTES + 3].toInt() xor 0x01).toByte()
        assertThrowsAuthFailure { cipher.open(tamperedCiphertext) }

        // 2. Adulteração na tag Poly1305
        val tamperedTag = sealed.copyOf()
        tamperedTag[tamperedTag.lastIndex] = (tamperedTag[tamperedTag.lastIndex].toInt() xor 0x80).toByte()
        assertThrowsAuthFailure { cipher.open(tamperedTag) }

        // 3. Adulteração no AAD de 12 bytes (altera packetType de VideoFrag=1 para AudioFrame=2)
        val tamperedAad = sealed.copyOf()
        tamperedAad[0] = 0x12
        assertThrowsAuthFailure { cipher.open(tamperedAad) }

        // 4. Chave errada
        assertThrowsAuthFailure { otherCipher.open(sealed) }

        // 5. SessionId divergente
        try {
            cipher.open(sealed, expectedSessionId = 0x0065_4321)
            fail("esperado SessionMismatch")
        } catch (e: AeadSecurityException.SessionMismatch) {
            assertEquals(0x0065_4321, e.expectedSessionId)
            assertEquals(0x0012_3456, e.actualSessionId)
        }

        // 6. Limite estrito de MTU (1200 bytes)
        val tooLargePlaintext = ByteArray(LunaProtocolConstants.MAX_CIPHERTEXT_PAYLOAD_BYTES + 1)
        try {
            cipher.seal(header, tooLargePlaintext)
            fail("esperado ProtocolException.MtuExceeded")
        } catch (e: ProtocolException.MtuExceeded) {
            assertEquals(LunaProtocolConstants.MAX_UDP_PACKET_BYTES + 1, e.actual)
        }
    }

    @Test
    fun antiReplaySlidingWindowOf64Packets() {
        val window = ReplayWindow()

        // Sequência inicial 0..63 aceita
        for (seq in 0L..63L) {
            assertTrue("seq=$seq deveria ser aceito", window.checkAndAccept(seq))
        }
        assertEquals(63L, window.highestSequence())

        // Replays duplicados dentro da janela são rejeitados
        assertFalse(window.checkAndAccept(0L))
        assertFalse(window.checkAndAccept(32L))
        assertFalse(window.checkAndAccept(63L))

        // Avança para seq=100 (janela válida passa a ser [37..100])
        assertTrue(window.checkAndAccept(100L))
        assertEquals(100L, window.highestSequence())

        // Pacote exatamente fora da janela de 64 (100 - 64 = 36) deve ser rejeitado
        assertFalse(window.checkAndAccept(36L))
        assertFalse(window.checkAndAccept(10L))

        // Pacote fora de ordem no limite inferior da janela (100 - 63 = 37) ainda não visto é rejeitado
        // porque 37 já foi aceito na primeira rodada (0..63), mas 64..99 ainda não foram vistos!
        assertFalse(window.checkAndAccept(37L))
        assertTrue(window.checkAndAccept(64L))
        assertTrue(window.checkAndAccept(99L))
        assertFalse(window.checkAndAccept(64L))
        assertFalse(window.checkAndAccept(99L))

        // Salto maior que 64 limpa o bitmap anterior e aceita 1000..937
        assertTrue(window.checkAndAccept(1000L))
        assertFalse(window.checkAndAccept(936L))
        assertTrue(window.checkAndAccept(937L))
        assertFalse(window.checkAndAccept(937L))
    }

    @Test
    fun forgedHighSeqPacketDoesNotAdvanceReplayWindow() {
        val key = testKey(0x55)
        val sessionId = 0x0000_0042
        val transport = AeadUdpTransport(
            sessionId = sessionId,
            sessionKey = key,
            remoteAddress = InetSocketAddress(InetAddress.getLoopbackAddress(), 47998),
        )
        val validCipher = AeadUdpCipher(key)
        val attackerCipher = AeadUdpCipher(testKey(0xEE))

        // Pacote legítimo seq=10
        val legit10 = validCipher.seal(
            UdpPacketHeader(PacketType.FastFeedback, sessionId, 10L),
            byteArrayOf(1, 2, 3),
        )
        assertEquals(10L, transport.decryptAndValidateIncoming(legit10).header.packetSeq)

        // Atacante envia pacote forjado com seq=50_000 — deve falhar na tag AEAD sem avançar a janela
        val forged = attackerCipher.seal(
            UdpPacketHeader(PacketType.FastFeedback, sessionId, 50_000L),
            byteArrayOf(9, 9, 9),
        )
        try {
            transport.decryptAndValidateIncoming(forged)
            fail("esperado AuthenticationFailed")
        } catch (_: AeadSecurityException.AuthenticationFailed) {
            // ok
        }

        // Pacote legítimo seq=11 continua sendo aceito normalmente
        val legit11 = validCipher.seal(
            UdpPacketHeader(PacketType.FastFeedback, sessionId, 11L),
            byteArrayOf(4, 5, 6),
        )
        assertEquals(11L, transport.decryptAndValidateIncoming(legit11).header.packetSeq)

        // Replay do pacote seq=11 é bloqueado
        try {
            transport.decryptAndValidateIncoming(legit11)
            fail("esperado ReplayRejected")
        } catch (e: AeadSecurityException.ReplayRejected) {
            assertEquals(11L, e.packetSeq)
        }
        transport.close()
    }

    @Test
    fun videoFrameReassemblerReassembles4FragmentFrameInOrderAndOutOfOrder() {
        val nowMs = AtomicLong(1_000L)
        val pliCount = AtomicInteger(0)
        val reassembler = VideoFrameReassembler(
            fragmentTimeoutMs = 40L,
            clockMs = { nowMs.get() },
            onPacketLossDetected = { pliCount.incrementAndGet() },
        )

        // Frame 1: 3500 bytes -> exatamente 4 fragmentos (MAX_VIDEO_NAL_CHUNK_BYTES = 1157)
        val originalFrame1 = ByteArray(3500) { ((it * 31) and 0xFF).toByte() }
        val frags1 = VideoFragment.packetizeVideoFrame(
            frameId = 1,
            ptsUs = 16_666L,
            isKeyframe = true,
            isCodecConfig = false,
            nalData = originalFrame1,
        )
        assertEquals(4, frags1.size)

        assertNull(reassembler.onFragment(frags1[0]))
        assertNull(reassembler.onFragment(frags1[1]))
        assertNull(reassembler.onFragment(frags1[2]))
        val assembled1 = reassembler.onFragment(frags1[3])
        assertNotNull(assembled1)
        assertEquals(1, assembled1!!.frameId)
        assertEquals(16_666L, assembled1.ptsUs)
        assertTrue(assembled1.isKeyframe)
        assertFalse(assembled1.isCodecConfig)
        assertArrayEquals(originalFrame1, assembled1.data)
        assertEquals(0, pliCount.get())

        // Frame 2: mesmos 4 fragmentos chegando fora de ordem (0, 2, 1, 3) sem disparo de PLI
        val originalFrame2 = ByteArray(3600) { ((it * 13 + 5) and 0xFF).toByte() }
        val frags2 = VideoFragment.packetizeVideoFrame(
            frameId = 2,
            ptsUs = 33_333L,
            isKeyframe = false,
            isCodecConfig = false,
            nalData = originalFrame2,
        )
        assertEquals(4, frags2.size)
        assertNull(reassembler.onFragment(frags2[0]))
        assertNull(reassembler.onFragment(frags2[2]))
        assertNull(reassembler.onFragment(frags2[1]))
        val assembled2 = reassembler.onFragment(frags2[3])
        assertNotNull(assembled2)
        assertEquals(2, assembled2!!.frameId)
        assertArrayEquals(originalFrame2, assembled2.data)
        assertEquals(0, pliCount.get())
    }

    @Test
    fun videoFrameReassemblerTriggersImmediatePliOnMissingFragmentGapAndTimeout() {
        val nowMs = AtomicLong(2_000L)
        val pliReasons = mutableListOf<VideoPacketLossReason>()
        val pliCount = AtomicInteger(0)
        val reassembler = VideoFrameReassembler(
            fragmentTimeoutMs = 40L,
            clockMs = { nowMs.get() },
            onPacketLossDetected = { pliCount.incrementAndGet() },
            onPacketLossReason = { pliReasons.add(it) },
        )

        // Cenário 1: Frame 10 perde fragmento #2 (recebe 0, 1, 3 com END_OF_FRAME) e Frame 11 começa
        val frags10 = VideoFragment.packetizeVideoFrame(
            frameId = 10,
            ptsUs = 100_000L,
            isKeyframe = true,
            isCodecConfig = false,
            nalData = ByteArray(3500) { 0x11 },
        )
        assertEquals(4, frags10.size)
        assertNull(reassembler.onFragment(frags10[0]))
        assertNull(reassembler.onFragment(frags10[1]))
        assertNull(reassembler.onFragment(frags10[3]))
        assertEquals(0, pliCount.get())

        val frags11 = VideoFragment.packetizeVideoFrame(
            frameId = 11,
            ptsUs = 116_666L,
            isKeyframe = false,
            isCodecConfig = false,
            nalData = ByteArray(400) { 0x22 },
        )
        val assembled11 = reassembler.onFragment(frags11[0])
        assertNotNull(assembled11)
        assertEquals(1, pliCount.get())
        assertTrue(pliReasons.last() is VideoPacketLossReason.IncompleteFrameDropped)

        // Cenário 2: Gap direto de frameId (salta de 11 para 13 -> frame 12 perdido inteiro)
        val frags13 = VideoFragment.packetizeVideoFrame(
            frameId = 13,
            ptsUs = 150_000L,
            isKeyframe = false,
            isCodecConfig = false,
            nalData = ByteArray(400) { 0x33 },
        )
        assertNotNull(reassembler.onFragment(frags13[0]))
        assertEquals(2, pliCount.get())
        val gapReason = pliReasons.last() as VideoPacketLossReason.FrameIdGap
        assertEquals(12, gapReason.expectedFrameId)
        assertEquals(13, gapReason.receivedFrameId)

        // Cenário 3: Fragmento perdido sem chegada de novos frames -> timeout dispara PLI imediato
        val frags14 = VideoFragment.packetizeVideoFrame(
            frameId = 14,
            ptsUs = 166_666L,
            isKeyframe = false,
            isCodecConfig = false,
            nalData = ByteArray(3500) { 0x44 },
        )
        assertNull(reassembler.onFragment(frags14[0]))
        assertNull(reassembler.onFragment(frags14[1]))
        assertEquals(1, reassembler.pendingFrameCount())

        nowMs.addAndGet(45L)
        val expired = reassembler.checkTimeouts()
        assertEquals(1, expired)
        assertEquals(0, reassembler.pendingFrameCount())
        assertEquals(3, pliCount.get())
        val timeoutReason = pliReasons.last() as VideoPacketLossReason.FragmentTimeout
        assertEquals(14, timeoutReason.frameId)
        assertEquals(2, timeoutReason.receivedFragments)
        assertEquals(4, timeoutReason.expectedFragments)
    }

    @Test
    fun udpLoopbackMicroBurstForTouchTransitionsAndEncryptedVideoReception() = runBlocking {
        val key = testKey(0x77)
        val sessionId = 0x0001_2345
        val rawPeerSocket = DatagramSocket(0, InetAddress.getLoopbackAddress()).apply {
            soTimeout = 1_500
        }

        val transport = AeadUdpTransport(
            sessionId = sessionId,
            sessionKey = key,
            remoteAddress = InetSocketAddress(InetAddress.getLoopbackAddress(), rawPeerSocket.localPort),
            microBurstDelayMs = 2L,
        )

        try {
            val clientPort = transport.open()
            assertTrue(clientPort > 0)

            // 1. Verifica micro-burst (2x) para Down, Up, PointerDown, PointerUp e 1x para Move
            val transitionActions = listOf(
                TouchAction.Down,
                TouchAction.PointerDown,
                TouchAction.PointerUp,
                TouchAction.Up,
            )
            val peerCipher = AeadUdpCipher(key)
            val recvBuf = ByteArray(LunaProtocolConstants.MAX_UDP_PACKET_BYTES)

            for ((idx, action) in transitionActions.withIndex()) {
                val batch = TouchBatchPacket(
                    batchSeq = idx + 1,
                    action = action,
                    actionPointerId = 0,
                    activePointersBitmask = if (action == TouchAction.Up) 0 else 1,
                    pointers = listOf(
                        TouchPointer(
                            pointerId = 0,
                            toolType = LunaProtocolConstants.TOUCH_TOOL_TYPE_FINGER,
                            x = 500 + idx,
                            y = 600,
                            pressureU16 = 65535,
                        ),
                    ),
                )
                val sentCount = transport.sendTouchBatch(batch)
                assertEquals("ação de transição $action deve disparar micro-burst 2x", 2, sentCount)

                val pkt1 = DatagramPacket(recvBuf, recvBuf.size)
                rawPeerSocket.receive(pkt1)
                val copy1 = recvBuf.copyOf(pkt1.length)

                val pkt2 = DatagramPacket(recvBuf, recvBuf.size)
                rawPeerSocket.receive(pkt2)
                val copy2 = recvBuf.copyOf(pkt2.length)

                // Ambas as cópias do micro-burst são o mesmo datagrama AEAD selado (mesmo packetSeq)
                assertArrayEquals(copy1, copy2)
                val dec = peerCipher.open(copy1, expectedSessionId = sessionId)
                assertEquals(PacketType.TouchBatch, dec.header.packetType)
            }

            val moveBatch = TouchBatchPacket(
                batchSeq = 99,
                action = TouchAction.Move,
                actionPointerId = 0,
                activePointersBitmask = 1,
                pointers = listOf(
                    TouchPointer(0, LunaProtocolConstants.TOUCH_TOOL_TYPE_FINGER, 520, 610, 50000),
                ),
            )
            assertEquals(1, transport.sendTouchBatch(moveBatch))
            val movePkt = DatagramPacket(recvBuf, recvBuf.size)
            rawPeerSocket.receive(movePkt)
            val decMove = peerCipher.open(recvBuf.copyOf(movePkt.length), expectedSessionId = sessionId)
            assertEquals(PacketType.TouchBatch, decMove.header.packetType)

            // 2. Verifica recepção UDP criptografada + remontagem de 4 fragmentos de vídeo + áudio
            val receivedFrame = CompletableDeferred<ReassembledVideoFrame>()
            val receivedAudio = CompletableDeferred<AudioFramePacket>()
            val rxJob = transport.startReceiving(
                scope = this,
                listener = object : AeadUdpMediaListener {
                    override fun onVideoFrame(frame: ReassembledVideoFrame) {
                        receivedFrame.complete(frame)
                    }

                    override fun onAudioFrame(packet: AudioFramePacket) {
                        receivedAudio.complete(packet)
                    }

                    override fun onPacketLossDetected() {}
                },
            )

            val fakeIdr = ByteArray(3500) { ((it + 9) and 0xFF).toByte() }
            val fragments = VideoFragment.packetizeVideoFrame(
                frameId = 5,
                ptsUs = 50_000L,
                isKeyframe = true,
                isCodecConfig = false,
                nalData = fakeIdr,
            )
            val clientAddr = InetSocketAddress(InetAddress.getLoopbackAddress(), clientPort)
            var hostSeq = 1L
            for (frag in fragments) {
                val payloadBuf = ByteBuffer.allocate(LunaProtocolConstants.MAX_CIPHERTEXT_PAYLOAD_BYTES)
                    .order(ByteOrder.BIG_ENDIAN)
                frag.encodePayload(payloadBuf)
                val payload = ByteArray(payloadBuf.position())
                payloadBuf.flip()
                payloadBuf.get(payload)
                val wire = peerCipher.seal(
                    UdpPacketHeader(PacketType.VideoFrag, sessionId, hostSeq++),
                    payload,
                )
                rawPeerSocket.send(DatagramPacket(wire, wire.size, clientAddr))
            }

            val audioPkt = AudioFramePacket(audioSeq = 7, ptsUs = 51_000L, opusData = byteArrayOf(1, 2, 3, 4, 5))
            val audioBuf = ByteBuffer.allocate(64).order(ByteOrder.BIG_ENDIAN)
            audioPkt.encodePayload(audioBuf)
            val audioPayload = ByteArray(audioBuf.position())
            audioBuf.flip()
            audioBuf.get(audioPayload)
            val audioWire = peerCipher.seal(
                UdpPacketHeader(PacketType.AudioFrame, sessionId, hostSeq++),
                audioPayload,
            )
            rawPeerSocket.send(DatagramPacket(audioWire, audioWire.size, clientAddr))

            val assembled = withTimeout(3_000L) { receivedFrame.await() }
            assertEquals(5, assembled.frameId)
            assertTrue(assembled.isKeyframe)
            assertArrayEquals(fakeIdr, assembled.data)

            val gotAudio = withTimeout(3_000L) { receivedAudio.await() }
            assertEquals(audioPkt, gotAudio)

            rxJob.cancel()
        } finally {
            transport.close()
            rawPeerSocket.close()
        }
    }

    private fun assertThrowsAuthFailure(block: () -> Unit) {
        try {
            block()
            fail("esperado AeadSecurityException.AuthenticationFailed")
        } catch (_: AeadSecurityException.AuthenticationFailed) {
            // ok
        }
    }
}
