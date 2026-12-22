package com.lunamobile.client.protocol

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder

class LunaWireProtocolTest {

    @Test
    fun udpHeaderRoundtripAndGoldenBytes() {
        val header = UdpPacketHeader(
            packetType = PacketType.TouchBatch,
            sessionId = 0x00AB_CDEF,
            packetSeq = 0x0102_0304_0506_0708L,
        )

        val buf = ByteBuffer.allocate(LunaProtocolConstants.UDP_HEADER_AAD_BYTES)
            .order(ByteOrder.BIG_ENDIAN)
        header.encode(buf)

        val expected = byteArrayOf(
            0x13, // v1 (0x10) | TouchBatch (0x03)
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
        assertArrayEquals(expected, buf.array())

        buf.flip()
        val decoded = UdpPacketHeader.decode(buf)
        assertEquals(header, decoded)
        assertEquals(0, buf.remaining())
    }

    @Test
    fun udpHeaderRejectsBadVersionUnknownTypeAndTruncation() {
        val badVersion = ByteBuffer.wrap(
            byteArrayOf(0x23, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1),
        )
        try {
            UdpPacketHeader.decode(badVersion)
            fail("expected UnsupportedVersion")
        } catch (e: ProtocolException.UnsupportedVersion) {
            assertEquals(2, e.version)
        }

        val badType = ByteBuffer.wrap(
            byteArrayOf(0x1F, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1),
        )
        try {
            UdpPacketHeader.decode(badType)
            fail("expected UnknownPacketType")
        } catch (e: ProtocolException.UnknownPacketType) {
            assertEquals(0x0F, e.rawType)
        }

        val truncated = ByteBuffer.wrap(byteArrayOf(0x13, 0x00, 0x01))
        try {
            UdpPacketHeader.decode(truncated)
            fail("expected TruncatedPacket")
        } catch (e: ProtocolException.TruncatedPacket) {
            assertEquals(LunaProtocolConstants.UDP_HEADER_AAD_BYTES, e.expected)
            assertEquals(3, e.actual)
        }
    }

    @Test
    fun videoPacketizerRespectsTailscaleMtu1200() {
        val fakeIdr = ByteArray(3500) { 0x42 }
        val frags = VideoFragment.packetizeVideoFrame(
            frameId = 7,
            ptsUs = 16_666L,
            isKeyframe = true,
            isCodecConfig = false,
            nalData = fakeIdr,
        )
        assertEquals(4, frags.size)

        val scratch = ByteBuffer.allocate(LunaProtocolConstants.MAX_CIPHERTEXT_PAYLOAD_BYTES)
            .order(ByteOrder.BIG_ENDIAN)

        for ((index, frag) in frags.withIndex()) {
            scratch.clear()
            frag.encodePayload(scratch)
            val payloadBytes = scratch.position()
            val totalWire = LunaProtocolConstants.UDP_HEADER_AAD_BYTES +
                payloadBytes +
                LunaProtocolConstants.AEAD_TAG_BYTES
            assertTrue(
                "fragment $index exceeded 1200B MTU: $totalWire",
                totalWire <= LunaProtocolConstants.MAX_UDP_PACKET_BYTES,
            )

            scratch.flip()
            val parsed = VideoFragment.decodePayload(scratch)
            assertEquals(frag, parsed)
            assertTrue(parsed.isKeyframe)
            assertFalse(parsed.isCodecConfig)
        }

        assertTrue(frags[3].isEndOfFrame)
        assertFalse(frags[0].isEndOfFrame)
    }

    @Test
    fun audioFrameRoundtripAndMtuGuard() {
        val opus = ByteArray(120) { (it * 3).toByte() }
        val pkt = AudioFramePacket(audioSeq = 65000, ptsUs = 1_234_567L, opusData = opus)

        val buf = ByteBuffer.allocate(LunaProtocolConstants.MAX_CIPHERTEXT_PAYLOAD_BYTES)
            .order(ByteOrder.BIG_ENDIAN)
        pkt.encodePayload(buf)
        assertEquals(LunaProtocolConstants.AUDIO_FRAME_HEADER_BYTES + opus.size, buf.position())

        buf.flip()
        assertEquals(pkt, AudioFramePacket.decodePayload(buf))

        val oversized = AudioFramePacket(
            audioSeq = 1,
            ptsUs = 1L,
            opusData = ByteArray(LunaProtocolConstants.MAX_CIPHERTEXT_PAYLOAD_BYTES),
        )
        try {
            oversized.encodePayload(ByteBuffer.allocate(2048))
            fail("expected MtuExceeded")
        } catch (e: ProtocolException.MtuExceeded) {
            assertTrue(e.actual > LunaProtocolConstants.MAX_UDP_PACKET_BYTES)
        }
    }

    @Test
    fun multiTouchThreeFingersAndOrphanRecovery() {
        val pkt = TouchBatchPacket(
            batchSeq = 512,
            action = TouchAction.Move,
            actionPointerId = 0,
            activePointersBitmask = 0b0000_0101,
            pointers = listOf(
                TouchPointer(
                    pointerId = 0,
                    toolType = LunaProtocolConstants.TOUCH_TOOL_TYPE_FINGER,
                    x = 340,
                    y = 820,
                    pressureU16 = 65535,
                ),
                TouchPointer(
                    pointerId = 2,
                    toolType = LunaProtocolConstants.TOUCH_TOOL_TYPE_FINGER,
                    x = 1980,
                    y = 740,
                    pressureU16 = 48000,
                ),
            ),
        )

        val buf = ByteBuffer.allocate(LunaProtocolConstants.MAX_TOUCH_BATCH_PAYLOAD_BYTES)
            .order(ByteOrder.BIG_ENDIAN)
        pkt.encodePayload(buf)
        assertEquals(24, buf.position())

        buf.flip()
        val decoded = TouchBatchPacket.decodePayload(buf)
        assertEquals(pkt, decoded)

        val orphaned = TouchBatchPacket.findOrphanedPointers(
            hostActiveMask = 0b0000_0111,
            packetActiveMask = decoded.activePointersBitmask,
        )
        assertEquals(listOf(1), orphaned)
    }

    @Test
    fun controlFrameFramingMatchesRustSerdeSnakeCase() {
        val hello = ClientControlMessage.Hello(
            capabilities = ClientCapabilities(
                deviceModel = "Galaxy Tab S9",
                androidSdkInt = 35,
                viewportWidth = 2560,
                viewportHeight = 1600,
                densityDpi = 320,
                maxRefreshHz = 120,
                supportedCodecs = listOf(VideoCodecId.H264, VideoCodecId.Hevc),
                supportsLowLatencyMediacodec = true,
            ),
        )

        val frame = LunaControlCodec.encodeClientFrame(hello)
        val lenPrefix = ByteBuffer.wrap(frame, 0, 4).order(ByteOrder.BIG_ENDIAN).getInt()
        assertEquals(frame.size - 4, lenPrefix)

        val jsonText = frame.decodeToString(startIndex = 4, endIndex = frame.size)
        assertTrue(jsonText.contains("\"type\":\"hello\""))
        assertTrue(jsonText.contains("\"viewport_width\":2560"))
        assertTrue(jsonText.contains("\"supported_codecs\":[\"h264\",\"hevc\"]"))
        assertTrue(jsonText.contains("\"supports_low_latency_mediacodec\":true"))
        assertEquals(hello, LunaControlCodec.decodeClientFrame(frame))

        val idrJson = LunaControlCodec.encodeClientJson(ClientControlMessage.RequestKeyframe)
        assertEquals("{\"type\":\"request_keyframe\"}", idrJson)
        assertEquals(
            ClientControlMessage.RequestKeyframe,
            LunaControlCodec.decodeClientJson(idrJson),
        )

        val sampleKeyHex = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff"
        val sessionReady = HostControlMessage.SessionReady(
            sessionId = 0x00AB_CDEF,
            udpPort = LunaProtocolConstants.DEFAULT_MEDIA_UDP_PORT,
            actualWidth = 2560,
            actualHeight = 1600,
            codec = VideoCodecId.Hevc,
            udpKeyHex = sampleKeyHex,
        )
        val readyFrame = LunaControlCodec.encodeHostFrame(sessionReady)
        val readyJson = readyFrame.decodeToString(startIndex = 4, endIndex = readyFrame.size)
        assertTrue(readyJson.contains("\"type\":\"session_ready\""))
        assertTrue(readyJson.contains("\"codec\":\"hevc\""))
        assertTrue(readyJson.contains("\"udp_key_hex\":\"$sampleKeyHex\""))
        assertEquals(sessionReady, LunaControlCodec.decodeHostFrame(readyFrame))

        val legacyReadyJson =
            """{"type":"session_ready","session_id":7,"udp_port":47998,"actual_width":1920,"actual_height":1080,"codec":"h264"}"""
        val decodedLegacy = LunaControlCodec.decodeHostJson(legacyReadyJson) as HostControlMessage.SessionReady
        assertEquals("", decodedLegacy.udpKeyHex)
        assertEquals(VideoCodecId.H264, decodedLegacy.codec)

        val pairRejected = HostControlMessage.PairResponse(accepted = false, reason = null)
        val pairJson = LunaControlCodec.encodeHostJson(pairRejected)
        assertTrue(pairJson.contains("\"reason\":null"))
        assertEquals(pairRejected, LunaControlCodec.decodeHostJson(pairJson))

        val stateJson = LunaControlCodec.encodeHostJson(
            HostControlMessage.Telemetry(
                vmState = VmRuntimeState.RunningVirtualDisplay,
                hostRamPct = 52,
                encodeFps = 120,
                isTailscaleDirect = true,
            ),
        )
        assertTrue(stateJson.contains("\"vm_state\":\"running_virtual_display\""))
        assertTrue(stateJson.contains("\"is_tailscale_direct\":true"))
    }
}
