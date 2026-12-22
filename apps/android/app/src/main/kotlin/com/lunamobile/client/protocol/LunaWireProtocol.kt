package com.lunamobile.client.protocol

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.decodeFromString
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.EOFException
import java.io.InputStream
import java.io.OutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Contrato de protocolo binário e plano de controle do LunaMobile.
 *
 * Compatível byte-a-byte com `crates/protocol/src/lib.rs` (Big-Endian / Network Byte Order),
 * dimensionado para zero-allocation nos hot-paths de vídeo, áudio e multi-touch e MTU estrito
 * `<= 1200` bytes (seguro para Wi-Fi local e túneis WireGuard/Tailscale de MTU 1280).
 */
object LunaProtocolConstants {
    const val PROTOCOL_VERSION: Int = 1
    const val MAX_UDP_PACKET_BYTES: Int = 1200
    const val UDP_HEADER_AAD_BYTES: Int = 12
    const val AEAD_TAG_BYTES: Int = 16
    const val MAX_CIPHERTEXT_PAYLOAD_BYTES: Int =
        MAX_UDP_PACKET_BYTES - UDP_HEADER_AAD_BYTES - AEAD_TAG_BYTES
    const val VIDEO_FRAG_HEADER_BYTES: Int = 15
    const val MAX_VIDEO_NAL_CHUNK_BYTES: Int =
        MAX_CIPHERTEXT_PAYLOAD_BYTES - VIDEO_FRAG_HEADER_BYTES
    const val AUDIO_FRAME_HEADER_BYTES: Int = 10
    const val TOUCH_BATCH_HEADER_BYTES: Int = 8
    const val TOUCH_POINTER_BYTES: Int = 8
    const val MAX_TOUCH_POINTERS: Int = 10
    const val MAX_TOUCH_BATCH_PAYLOAD_BYTES: Int =
        TOUCH_BATCH_HEADER_BYTES + (MAX_TOUCH_POINTERS * TOUCH_POINTER_BYTES)

    const val VIDEO_FLAG_KEYFRAME: Int = 0x01
    const val VIDEO_FLAG_CODEC_CONFIG: Int = 0x02
    const val VIDEO_FLAG_END_OF_FRAME: Int = 0x04

    const val TOUCH_TOOL_TYPE_FINGER: Int = 1

    const val DEFAULT_CONTROL_PORT: Int = 47984
    const val DEFAULT_MEDIA_UDP_PORT: Int = 47998

    const val MAX_CONTROL_FRAME_BYTES: Int = 1024 * 1024
}

/**
 * Erros de protocolo espelhando `ProtocolError` em `crates/protocol/src/lib.rs`.
 */
sealed class ProtocolException(message: String, cause: Throwable? = null) :
    Exception(message, cause) {
    class UnsupportedVersion(val version: Int) :
        ProtocolException(
            "versão de protocolo inválida: esperada ${LunaProtocolConstants.PROTOCOL_VERSION}, recebida $version",
        )

    class UnknownPacketType(val rawType: Int) :
        ProtocolException("tipo de pacote desconhecido: $rawType")

    class TruncatedPacket(val expected: Int, val actual: Int) :
        ProtocolException("pacote truncado: esperados ao menos $expected bytes, recebidos $actual")

    class MtuExceeded(val actual: Int) :
        ProtocolException(
            "pacote excede o MTU seguro ($actual > ${LunaProtocolConstants.MAX_UDP_PACKET_BYTES})",
        )

    class InvalidPointerCount(val count: Int) :
        ProtocolException("quantidade inválida de ponteiros touch: $count")

    class InvalidTouchAction(val rawAction: Int) :
        ProtocolException("ação de touch inválida: $rawAction")

    class TooManyFragments(val fragmentCount: Int) :
        ProtocolException("frame de vídeo grande demais para fragmentar ($fragmentCount fragmentos > 255)")

    class ControlJson(val detail: String, cause: Throwable? = null) :
        ProtocolException("erro de serialização JSON no plano de controle: $detail", cause)
}

enum class PacketType(val wireValue: Int) {
    VideoFrag(1),
    AudioFrame(2),
    TouchBatch(3),
    FastFeedback(4),
    ;

    companion object {
        fun fromWireValue(value: Int): PacketType = when (value) {
            1 -> VideoFrag
            2 -> AudioFrame
            3 -> TouchBatch
            4 -> FastFeedback
            else -> throw ProtocolException.UnknownPacketType(value)
        }
    }
}

private inline fun <R> withBigEndian(buffer: ByteBuffer, block: (ByteBuffer) -> R): R {
    val originalOrder = buffer.order()
    if (originalOrder === ByteOrder.BIG_ENDIAN) {
        return block(buffer)
    }
    buffer.order(ByteOrder.BIG_ENDIAN)
    return try {
        block(buffer)
    } finally {
        buffer.order(originalOrder)
    }
}

/**
 * Cabeçalho AAD (12 bytes em claro) de todo datagrama UDP.
 *
 * Layout Big-Endian:
 * - Offset 0 (`u8`): `(version << 4) | (packetType & 0x0F)`
 * - Offset 1..3 (`u24`): 24 bits inferiores de `sessionId`
 * - Offset 4..11 (`u64`): `packetSeq`
 */
data class UdpPacketHeader(
    val packetType: PacketType,
    val sessionId: Int,
    val packetSeq: Long,
) {
    fun encode(dst: ByteBuffer) {
        require(dst.remaining() >= LunaProtocolConstants.UDP_HEADER_AAD_BYTES) {
            "buffer insuficiente para cabeçalho UDP: restante=${dst.remaining()}"
        }
        withBigEndian(dst) { buf ->
            val verType = ((LunaProtocolConstants.PROTOCOL_VERSION and 0x0F) shl 4) or
                (packetType.wireValue and 0x0F)
            buf.put(verType.toByte())
            buf.put(((sessionId ushr 16) and 0xFF).toByte())
            buf.put(((sessionId ushr 8) and 0xFF).toByte())
            buf.put((sessionId and 0xFF).toByte())
            buf.putLong(packetSeq)
        }
    }

    companion object {
        fun decode(src: ByteBuffer): UdpPacketHeader {
            if (src.remaining() < LunaProtocolConstants.UDP_HEADER_AAD_BYTES) {
                throw ProtocolException.TruncatedPacket(
                    expected = LunaProtocolConstants.UDP_HEADER_AAD_BYTES,
                    actual = src.remaining(),
                )
            }
            return withBigEndian(src) { buf ->
                val verType = buf.get().toInt() and 0xFF
                val version = verType ushr 4
                if (version != LunaProtocolConstants.PROTOCOL_VERSION) {
                    throw ProtocolException.UnsupportedVersion(version)
                }
                val packetType = PacketType.fromWireValue(verType and 0x0F)
                val b2 = buf.get().toInt() and 0xFF
                val b1 = buf.get().toInt() and 0xFF
                val b0 = buf.get().toInt() and 0xFF
                val sessionId = (b2 shl 16) or (b1 shl 8) or b0
                val packetSeq = buf.getLong()
                UdpPacketHeader(
                    packetType = packetType,
                    sessionId = sessionId,
                    packetSeq = packetSeq,
                )
            }
        }
    }
}

/**
 * Fatia de um quadro de vídeo H.264 ou HEVC dimensionada para MTU `<= 1200 B`.
 */
data class VideoFragment(
    val frameId: Int,
    val ptsUs: Long,
    val flags: Int,
    val fragIndex: Int,
    val fragCount: Int,
    val payload: ByteArray,
) {
    val isKeyframe: Boolean
        get() = (flags and LunaProtocolConstants.VIDEO_FLAG_KEYFRAME) != 0

    val isCodecConfig: Boolean
        get() = (flags and LunaProtocolConstants.VIDEO_FLAG_CODEC_CONFIG) != 0

    val isEndOfFrame: Boolean
        get() = (flags and LunaProtocolConstants.VIDEO_FLAG_END_OF_FRAME) != 0

    fun encodePayload(dst: ByteBuffer) {
        val total = LunaProtocolConstants.VIDEO_FRAG_HEADER_BYTES + payload.size
        if (total > LunaProtocolConstants.MAX_CIPHERTEXT_PAYLOAD_BYTES) {
            throw ProtocolException.MtuExceeded(
                actual = LunaProtocolConstants.UDP_HEADER_AAD_BYTES + total +
                    LunaProtocolConstants.AEAD_TAG_BYTES,
            )
        }
        require(dst.remaining() >= total) {
            "buffer insuficiente para VideoFragment: necessario=$total, restante=${dst.remaining()}"
        }
        withBigEndian(dst) { buf ->
            buf.putInt(frameId)
            buf.putLong(ptsUs)
            buf.put((flags and 0xFF).toByte())
            buf.put((fragIndex and 0xFF).toByte())
            buf.put((fragCount and 0xFF).toByte())
            buf.put(payload)
        }
    }

    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is VideoFragment) return false
        return frameId == other.frameId &&
            ptsUs == other.ptsUs &&
            (flags and 0xFF) == (other.flags and 0xFF) &&
            (fragIndex and 0xFF) == (other.fragIndex and 0xFF) &&
            (fragCount and 0xFF) == (other.fragCount and 0xFF) &&
            payload.contentEquals(other.payload)
    }

    override fun hashCode(): Int {
        var result = frameId
        result = 31 * result + ptsUs.hashCode()
        result = 31 * result + (flags and 0xFF)
        result = 31 * result + (fragIndex and 0xFF)
        result = 31 * result + (fragCount and 0xFF)
        result = 31 * result + payload.contentHashCode()
        return result
    }

    companion object {
        fun decodePayload(src: ByteBuffer): VideoFragment {
            if (src.remaining() < LunaProtocolConstants.VIDEO_FRAG_HEADER_BYTES) {
                throw ProtocolException.TruncatedPacket(
                    expected = LunaProtocolConstants.VIDEO_FRAG_HEADER_BYTES,
                    actual = src.remaining(),
                )
            }
            return withBigEndian(src) { buf ->
                val frameId = buf.getInt()
                val ptsUs = buf.getLong()
                val flags = buf.get().toInt() and 0xFF
                val fragIndex = buf.get().toInt() and 0xFF
                val fragCount = buf.get().toInt() and 0xFF
                val nalChunk = ByteArray(buf.remaining())
                buf.get(nalChunk)
                VideoFragment(
                    frameId = frameId,
                    ptsUs = ptsUs,
                    flags = flags,
                    fragIndex = fragIndex,
                    fragCount = fragCount,
                    payload = nalChunk,
                )
            }
        }

        /**
         * Variante zero-allocation de leitura do cabeçalho para o hot-path do decoder:
         * lê os 15 bytes de cabeçalho e deixa `src.position()` no início do `nal_chunk`.
         */
        fun readHeaderInto(src: ByteBuffer, out: MutableVideoFragmentHeader) {
            if (src.remaining() < LunaProtocolConstants.VIDEO_FRAG_HEADER_BYTES) {
                throw ProtocolException.TruncatedPacket(
                    expected = LunaProtocolConstants.VIDEO_FRAG_HEADER_BYTES,
                    actual = src.remaining(),
                )
            }
            withBigEndian(src) { buf ->
                out.frameId = buf.getInt()
                out.ptsUs = buf.getLong()
                out.flags = buf.get().toInt() and 0xFF
                out.fragIndex = buf.get().toInt() and 0xFF
                out.fragCount = buf.get().toInt() and 0xFF
                out.nalLength = buf.remaining()
            }
        }

        fun packetizeVideoFrame(
            frameId: Int,
            ptsUs: Long,
            isKeyframe: Boolean,
            isCodecConfig: Boolean,
            nalData: ByteArray,
        ): List<VideoFragment> {
            val baseFlags = (if (isKeyframe) LunaProtocolConstants.VIDEO_FLAG_KEYFRAME else 0) or
                (if (isCodecConfig) LunaProtocolConstants.VIDEO_FLAG_CODEC_CONFIG else 0)

            if (nalData.isEmpty()) {
                return listOf(
                    VideoFragment(
                        frameId = frameId,
                        ptsUs = ptsUs,
                        flags = baseFlags or LunaProtocolConstants.VIDEO_FLAG_END_OF_FRAME,
                        fragIndex = 0,
                        fragCount = 1,
                        payload = ByteArray(0),
                    ),
                )
            }

            val chunkSize = LunaProtocolConstants.MAX_VIDEO_NAL_CHUNK_BYTES
            val totalFrags = (nalData.size + chunkSize - 1) / chunkSize
            if (totalFrags > 0xFF) {
                throw ProtocolException.TooManyFragments(totalFrags)
            }

            val out = ArrayList<VideoFragment>(totalFrags)
            for (idx in 0 until totalFrags) {
                val start = idx * chunkSize
                val end = minOf((idx + 1) * chunkSize, nalData.size)
                val isLast = idx + 1 == totalFrags
                val flags = if (isLast) {
                    baseFlags or LunaProtocolConstants.VIDEO_FLAG_END_OF_FRAME
                } else {
                    baseFlags
                }
                out.add(
                    VideoFragment(
                        frameId = frameId,
                        ptsUs = ptsUs,
                        flags = flags,
                        fragIndex = idx,
                        fragCount = totalFrags,
                        payload = nalData.copyOfRange(start, end),
                    ),
                )
            }
            return out
        }
    }
}

/**
 * Cabeçalho reutilizável para evitar alocações ao remontar fragmentos no loop de vídeo.
 */
class MutableVideoFragmentHeader(
    var frameId: Int = 0,
    var ptsUs: Long = 0L,
    var flags: Int = 0,
    var fragIndex: Int = 0,
    var fragCount: Int = 0,
    var nalLength: Int = 0,
)

/**
 * Quadro atômico de áudio Opus (tipicamente 10 ms ou 20 ms @ 48 kHz estéreo).
 */
data class AudioFramePacket(
    val audioSeq: Int,
    val ptsUs: Long,
    val opusData: ByteArray,
) {
    fun encodePayload(dst: ByteBuffer) {
        val total = LunaProtocolConstants.AUDIO_FRAME_HEADER_BYTES + opusData.size
        if (total > LunaProtocolConstants.MAX_CIPHERTEXT_PAYLOAD_BYTES) {
            throw ProtocolException.MtuExceeded(
                actual = LunaProtocolConstants.UDP_HEADER_AAD_BYTES + total +
                    LunaProtocolConstants.AEAD_TAG_BYTES,
            )
        }
        require(dst.remaining() >= total) {
            "buffer insuficiente para AudioFramePacket: necessario=$total, restante=${dst.remaining()}"
        }
        withBigEndian(dst) { buf ->
            buf.putShort((audioSeq and 0xFFFF).toShort())
            buf.putLong(ptsUs)
            buf.put(opusData)
        }
    }

    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is AudioFramePacket) return false
        return (audioSeq and 0xFFFF) == (other.audioSeq and 0xFFFF) &&
            ptsUs == other.ptsUs &&
            opusData.contentEquals(other.opusData)
    }

    override fun hashCode(): Int {
        var result = audioSeq and 0xFFFF
        result = 31 * result + ptsUs.hashCode()
        result = 31 * result + opusData.contentHashCode()
        return result
    }

    companion object {
        fun decodePayload(src: ByteBuffer): AudioFramePacket {
            if (src.remaining() < LunaProtocolConstants.AUDIO_FRAME_HEADER_BYTES) {
                throw ProtocolException.TruncatedPacket(
                    expected = LunaProtocolConstants.AUDIO_FRAME_HEADER_BYTES,
                    actual = src.remaining(),
                )
            }
            return withBigEndian(src) { buf ->
                val audioSeq = buf.getShort().toInt() and 0xFFFF
                val ptsUs = buf.getLong()
                val opusBytes = ByteArray(buf.remaining())
                buf.get(opusBytes)
                AudioFramePacket(
                    audioSeq = audioSeq,
                    ptsUs = ptsUs,
                    opusData = opusBytes,
                )
            }
        }
    }
}

/**
 * Ações de toque espelhando `android.view.MotionEvent` e `TouchAction` em Rust.
 */
enum class TouchAction(val wireValue: Int) {
    Down(0),
    Up(1),
    Move(2),
    Cancel(3),
    PointerDown(5),
    PointerUp(6),
    ;

    companion object {
        fun fromWireValue(value: Int): TouchAction = when (value) {
            0 -> Down
            1 -> Up
            2 -> Move
            3 -> Cancel
            5 -> PointerDown
            6 -> PointerUp
            else -> throw ProtocolException.InvalidTouchAction(value)
        }
    }
}

@Serializable
data class TouchPointer(
    @SerialName("pointer_id") val pointerId: Int,
    @SerialName("tool_type") val toolType: Int,
    val x: Int,
    val y: Int,
    @SerialName("pressure_u16") val pressureU16: Int,
)

/**
 * Lote compacto de multi-touch (`8 + 8 * pointerCount` bytes, 16..88 bytes)
 * com `activePointersBitmask` de 16 bits para recuperação anti-dedo-preso.
 */
data class TouchBatchPacket(
    val batchSeq: Int,
    val action: TouchAction,
    val actionPointerId: Int,
    val activePointersBitmask: Int,
    val pointers: List<TouchPointer>,
) {
    fun encodePayload(dst: ByteBuffer) {
        if (pointers.isEmpty() || pointers.size > LunaProtocolConstants.MAX_TOUCH_POINTERS) {
            throw ProtocolException.InvalidPointerCount(pointers.size)
        }
        val needed = LunaProtocolConstants.TOUCH_BATCH_HEADER_BYTES +
            (pointers.size * LunaProtocolConstants.TOUCH_POINTER_BYTES)
        require(dst.remaining() >= needed) {
            "buffer insuficiente para TouchBatchPacket: necessario=$needed, restante=${dst.remaining()}"
        }
        withBigEndian(dst) { buf ->
            writeHeader(
                dst = buf,
                batchSeq = batchSeq,
                action = action,
                actionPointerId = actionPointerId,
                pointerCount = pointers.size,
                activePointersBitmask = activePointersBitmask,
            )
            for (i in pointers.indices) {
                val p = pointers[i]
                writePointer(
                    dst = buf,
                    pointerId = p.pointerId,
                    toolType = p.toolType,
                    x = p.x,
                    y = p.y,
                    pressureU16 = p.pressureU16,
                )
            }
        }
    }

    companion object {
        /**
         * Escreve o cabeçalho de 8 bytes sem alocação para uso direto no hot-path de input.
         */
        fun writeHeader(
            dst: ByteBuffer,
            batchSeq: Int,
            action: TouchAction,
            actionPointerId: Int,
            pointerCount: Int,
            activePointersBitmask: Int,
        ) {
            if (pointerCount <= 0 || pointerCount > LunaProtocolConstants.MAX_TOUCH_POINTERS) {
                throw ProtocolException.InvalidPointerCount(pointerCount)
            }
            require(dst.remaining() >= LunaProtocolConstants.TOUCH_BATCH_HEADER_BYTES) {
                "buffer insuficiente para cabeçalho TouchBatch: restante=${dst.remaining()}"
            }
            withBigEndian(dst) { buf ->
                buf.putShort((batchSeq and 0xFFFF).toShort())
                buf.put((action.wireValue and 0xFF).toByte())
                buf.put((actionPointerId and 0xFF).toByte())
                buf.put((pointerCount and 0xFF).toByte())
                buf.put(0.toByte()) // reservado
                buf.putShort((activePointersBitmask and 0xFFFF).toShort())
            }
        }

        /**
         * Escreve uma entrada de ponteiro de 8 bytes sem alocação.
         */
        fun writePointer(
            dst: ByteBuffer,
            pointerId: Int,
            toolType: Int,
            x: Int,
            y: Int,
            pressureU16: Int,
        ) {
            require(dst.remaining() >= LunaProtocolConstants.TOUCH_POINTER_BYTES) {
                "buffer insuficiente para TouchPointer: restante=${dst.remaining()}"
            }
            withBigEndian(dst) { buf ->
                buf.put((pointerId and 0xFF).toByte())
                buf.put((toolType and 0xFF).toByte())
                buf.putShort((x and 0xFFFF).toShort())
                buf.putShort((y and 0xFFFF).toShort())
                buf.putShort((pressureU16 and 0xFFFF).toShort())
            }
        }

        fun decodePayload(src: ByteBuffer): TouchBatchPacket {
            if (src.remaining() < LunaProtocolConstants.TOUCH_BATCH_HEADER_BYTES) {
                throw ProtocolException.TruncatedPacket(
                    expected = LunaProtocolConstants.TOUCH_BATCH_HEADER_BYTES,
                    actual = src.remaining(),
                )
            }
            return withBigEndian(src) { buf ->
                val batchSeq = buf.getShort().toInt() and 0xFFFF
                val action = TouchAction.fromWireValue(buf.get().toInt() and 0xFF)
                val actionPointerId = buf.get().toInt() and 0xFF
                val pointerCount = buf.get().toInt() and 0xFF
                buf.get() // reservado
                val activePointersBitmask = buf.getShort().toInt() and 0xFFFF

                if (pointerCount == 0 || pointerCount > LunaProtocolConstants.MAX_TOUCH_POINTERS) {
                    throw ProtocolException.InvalidPointerCount(pointerCount)
                }
                val needed = pointerCount * LunaProtocolConstants.TOUCH_POINTER_BYTES
                if (buf.remaining() < needed) {
                    throw ProtocolException.TruncatedPacket(
                        expected = LunaProtocolConstants.TOUCH_BATCH_HEADER_BYTES + needed,
                        actual = LunaProtocolConstants.TOUCH_BATCH_HEADER_BYTES + buf.remaining(),
                    )
                }

                val pointers = ArrayList<TouchPointer>(pointerCount)
                repeat(pointerCount) {
                    pointers.add(
                        TouchPointer(
                            pointerId = buf.get().toInt() and 0xFF,
                            toolType = buf.get().toInt() and 0xFF,
                            x = buf.getShort().toInt() and 0xFFFF,
                            y = buf.getShort().toInt() and 0xFFFF,
                            pressureU16 = buf.getShort().toInt() and 0xFFFF,
                        ),
                    )
                }
                TouchBatchPacket(
                    batchSeq = batchSeq,
                    action = action,
                    actionPointerId = actionPointerId,
                    activePointersBitmask = activePointersBitmask,
                    pointers = pointers,
                )
            }
        }

        /**
         * Detecta ponteiros órfãos causados por perda de pacote `Up`/`PointerUp` no UDP.
         */
        fun findOrphanedPointers(hostActiveMask: Int, packetActiveMask: Int): List<Int> {
            val orphanedBits = (hostActiveMask and 0xFFFF) and (packetActiveMask and 0xFFFF).inv()
            val released = ArrayList<Int>()
            for (id in 0 until LunaProtocolConstants.MAX_TOUCH_POINTERS) {
                if ((orphanedBits and (1 shl id)) != 0) {
                    released.add(id)
                }
            }
            return released
        }
    }
}

// ============================================================================
// Plano de Controle (TCP + mTLS 1.3) — Compatibilidade JSON snake_case / serde
// ============================================================================

@Serializable
enum class VideoCodecId {
    @SerialName("h264")
    H264,

    @SerialName("hevc")
    Hevc,
}

@Serializable
data class ClientCapabilities(
    @SerialName("device_model") val deviceModel: String,
    @SerialName("android_sdk_int") val androidSdkInt: Int,
    @SerialName("viewport_width") val viewportWidth: Int,
    @SerialName("viewport_height") val viewportHeight: Int,
    @SerialName("density_dpi") val densityDpi: Int,
    @SerialName("max_refresh_hz") val maxRefreshHz: Int,
    @SerialName("supported_codecs") val supportedCodecs: List<VideoCodecId>,
    @SerialName("supports_low_latency_mediacodec") val supportsLowLatencyMediacodec: Boolean,
)

@Serializable
data class StreamRequestConfig(
    @SerialName("target_width") val targetWidth: Int,
    @SerialName("target_height") val targetHeight: Int,
    @SerialName("target_dpi") val targetDpi: Int,
    @SerialName("target_fps") val targetFps: Int,
    val codec: VideoCodecId,
    @SerialName("bitrate_kbps") val bitrateKbps: Int,
    @SerialName("mute_host_speakers") val muteHostSpeakers: Boolean,
    @SerialName("launch_package") val launchPackage: String? = null,
)

@Serializable
enum class VmRuntimeState {
    @SerialName("stopped")
    Stopped,

    @SerialName("starting")
    Starting,

    @SerialName("running_virtual_display")
    RunningVirtualDisplay,

    @SerialName("streaming")
    Streaming,

    @SerialName("grace_hold")
    GraceHold,
}

@Serializable
sealed class ClientControlMessage {
    @Serializable
    @SerialName("pair_request")
    data class PairRequest(
        @SerialName("device_name") val deviceName: String,
        @SerialName("pin_hmac_hex") val pinHmacHex: String,
    ) : ClientControlMessage()

    @Serializable
    @SerialName("hello")
    data class Hello(
        val capabilities: ClientCapabilities,
    ) : ClientControlMessage()

    @Serializable
    @SerialName("start_session")
    data class StartSession(
        val config: StreamRequestConfig,
    ) : ClientControlMessage()

    @Serializable
    @SerialName("reconfigure_stream")
    data class ReconfigureStream(
        @SerialName("bitrate_kbps") val bitrateKbps: Int,
        @SerialName("target_fps") val targetFps: Int,
    ) : ClientControlMessage()

    @Serializable
    @SerialName("request_keyframe")
    data object RequestKeyframe : ClientControlMessage()

    @Serializable
    @SerialName("android_nav_key")
    data class AndroidNavKey(
        val keycode: Int,
    ) : ClientControlMessage()

    @Serializable
    @SerialName("stop_session")
    data class StopSession(
        @SerialName("shutdown_vm") val shutdownVm: Boolean,
    ) : ClientControlMessage()

    @Serializable
    @SerialName("ping")
    data class Ping(
        @SerialName("client_ts_us") val clientTsUs: Long,
    ) : ClientControlMessage()
}

@Serializable
sealed class HostControlMessage {
    @Serializable
    @SerialName("pair_response")
    data class PairResponse(
        val accepted: Boolean,
        val reason: String? = null,
    ) : HostControlMessage()

    @Serializable
    @SerialName("host_info")
    data class HostInfo(
        @SerialName("host_name") val hostName: String,
        @SerialName("gpu_name") val gpuName: String,
        @SerialName("encoder_backend") val encoderBackend: String,
        @SerialName("vm_state") val vmState: VmRuntimeState,
        @SerialName("installed_packages") val installedPackages: List<String>,
    ) : HostControlMessage()

    @Serializable
    @SerialName("session_ready")
    data class SessionReady(
        @SerialName("session_id") val sessionId: Int,
        @SerialName("udp_port") val udpPort: Int,
        @SerialName("actual_width") val actualWidth: Int,
        @SerialName("actual_height") val actualHeight: Int,
        val codec: VideoCodecId,
        @SerialName("udp_key_hex") val udpKeyHex: String = "",
    ) : HostControlMessage()

    @Serializable
    @SerialName("viewport_changed")
    data class ViewportChanged(
        val width: Int,
        val height: Int,
        @SerialName("rotation_degrees") val rotationDegrees: Int,
    ) : HostControlMessage()

    @Serializable
    @SerialName("telemetry")
    data class Telemetry(
        @SerialName("vm_state") val vmState: VmRuntimeState,
        @SerialName("host_ram_pct") val hostRamPct: Int,
        @SerialName("encode_fps") val encodeFps: Int,
        @SerialName("is_tailscale_direct") val isTailscaleDirect: Boolean? = null,
    ) : HostControlMessage()

    @Serializable
    @SerialName("pong")
    data class Pong(
        @SerialName("client_ts_us") val clientTsUs: Long,
        @SerialName("host_ts_us") val hostTsUs: Long,
    ) : HostControlMessage()

    @Serializable
    @SerialName("error")
    data class Error(
        val message: String,
    ) : HostControlMessage()
}

/**
 * Framing `u32` Big-Endian + UTF-8 JSON compatível com `serde(tag = "type", rename_all = "snake_case")`.
 */
object LunaControlCodec {
    val json: Json = Json {
        classDiscriminator = "type"
        ignoreUnknownKeys = true
        encodeDefaults = true
    }

    fun encodeClientFrame(message: ClientControlMessage): ByteArray =
        wrapJsonFrame(encodeClientJson(message))

    fun decodeClientFrame(frameWithLen: ByteArray): ClientControlMessage =
        decodeClientJson(unwrapJsonFrame(frameWithLen))

    fun encodeHostFrame(message: HostControlMessage): ByteArray =
        wrapJsonFrame(encodeHostJson(message))

    fun decodeHostFrame(frameWithLen: ByteArray): HostControlMessage =
        decodeHostJson(unwrapJsonFrame(frameWithLen))

    fun encodeClientJson(message: ClientControlMessage): String = try {
        json.encodeToString(message)
    } catch (e: Exception) {
        throw ProtocolException.ControlJson(e.message ?: "falha ao serializar mensagem do cliente", e)
    }

    fun decodeClientJson(rawJson: String): ClientControlMessage = try {
        json.decodeFromString(rawJson)
    } catch (e: Exception) {
        throw ProtocolException.ControlJson(e.message ?: "falha ao decodificar mensagem do cliente", e)
    }

    fun encodeHostJson(message: HostControlMessage): String = try {
        json.encodeToString(message)
    } catch (e: Exception) {
        throw ProtocolException.ControlJson(e.message ?: "falha ao serializar mensagem do host", e)
    }

    fun decodeHostJson(rawJson: String): HostControlMessage = try {
        json.decodeFromString(rawJson)
    } catch (e: Exception) {
        throw ProtocolException.ControlJson(e.message ?: "falha ao decodificar mensagem do host", e)
    }

    fun writeControlFrame(output: OutputStream, payloadJson: String) {
        val bytes = payloadJson.encodeToByteArray()
        if (bytes.size > LunaProtocolConstants.MAX_CONTROL_FRAME_BYTES) {
            throw ProtocolException.ControlJson(
                "frame de controle excede o limite (${bytes.size} > ${LunaProtocolConstants.MAX_CONTROL_FRAME_BYTES})",
            )
        }
        val dataOut = DataOutputStream(output)
        dataOut.writeInt(bytes.size)
        dataOut.write(bytes)
        dataOut.flush()
    }

    fun readControlFrameJson(input: InputStream): String {
        val dataIn = DataInputStream(input)
        val length = try {
            dataIn.readInt()
        } catch (e: EOFException) {
            throw ProtocolException.TruncatedPacket(expected = 4, actual = 0)
        }
        if (length < 0 || length > LunaProtocolConstants.MAX_CONTROL_FRAME_BYTES) {
            throw ProtocolException.ControlJson("tamanho de frame de controle inválido: $length")
        }
        val buf = ByteArray(length)
        try {
            dataIn.readFully(buf)
        } catch (e: EOFException) {
            throw ProtocolException.TruncatedPacket(expected = 4 + length, actual = 4)
        }
        return buf.decodeToString()
    }

    private fun wrapJsonFrame(rawJson: String): ByteArray {
        val payload = rawJson.encodeToByteArray()
        if (payload.size > LunaProtocolConstants.MAX_CONTROL_FRAME_BYTES) {
            throw ProtocolException.ControlJson(
                "frame de controle excede o limite (${payload.size} > ${LunaProtocolConstants.MAX_CONTROL_FRAME_BYTES})",
            )
        }
        val out = ByteBuffer.allocate(4 + payload.size).order(ByteOrder.BIG_ENDIAN)
        out.putInt(payload.size)
        out.put(payload)
        return out.array()
    }

    private fun unwrapJsonFrame(frameWithLen: ByteArray): String {
        if (frameWithLen.size < 4) {
            throw ProtocolException.TruncatedPacket(expected = 4, actual = frameWithLen.size)
        }
        val buf = ByteBuffer.wrap(frameWithLen).order(ByteOrder.BIG_ENDIAN)
        val rawLength = buf.getInt().toLong() and 0xFFFF_FFFFL
        if (rawLength > LunaProtocolConstants.MAX_CONTROL_FRAME_BYTES.toLong()) {
            throw ProtocolException.ControlJson("tamanho de frame de controle inválido: $rawLength")
        }
        val length = rawLength.toInt()
        val available = frameWithLen.size - 4
        if (available < length) {
            throw ProtocolException.TruncatedPacket(
                expected = 4 + length,
                actual = frameWithLen.size,
            )
        }
        return frameWithLen.decodeToString(startIndex = 4, endIndex = 4 + length)
    }
}
