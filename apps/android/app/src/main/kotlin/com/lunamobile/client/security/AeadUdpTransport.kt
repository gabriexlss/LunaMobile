package com.lunamobile.client.security

import com.lunamobile.client.protocol.AudioFramePacket
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.PacketType
import com.lunamobile.client.protocol.ProtocolException
import com.lunamobile.client.protocol.TouchAction
import com.lunamobile.client.protocol.TouchBatchPacket
import com.lunamobile.client.protocol.UdpPacketHeader
import com.lunamobile.client.protocol.VideoFragment
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.io.IOException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.SocketException
import java.net.SocketTimeoutException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.GeneralSecurityException
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.spec.IvParameterSpec
import javax.crypto.spec.SecretKeySpec

/**
 * Erros de segurança e integridade no transporte UDP AEAD (`ChaCha20-Poly1305`).
 */
sealed class AeadSecurityException(message: String, cause: Throwable? = null) :
    SecurityException(message, cause) {
    class AuthenticationFailed(cause: Throwable? = null) :
        AeadSecurityException("falha na verificação AEAD ChaCha20-Poly1305 (pacote adulterado ou chave inválida)", cause)

    class ReplayRejected(val packetSeq: Long) :
        AeadSecurityException("pacote UDP rejeitado pela janela anti-replay (packetSeq=$packetSeq)")

    class SessionMismatch(val expectedSessionId: Int, val actualSessionId: Int) :
        AeadSecurityException(
            "sessionId incompatível no datagrama UDP: esperado=$expectedSessionId, recebido=$actualSessionId",
        )
}

/**
 * Pacote UDP já autenticado e descriptografado com sucesso.
 */
data class DecryptedUdpPacket(
    val header: UdpPacketHeader,
    val plaintext: ByteArray,
) {
    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is DecryptedUdpPacket) return false
        return header == other.header && plaintext.contentEquals(other.plaintext)
    }

    override fun hashCode(): Int {
        var result = header.hashCode()
        result = 31 * result + plaintext.contentHashCode()
        return result
    }
}

/**
 * Codificador/decodificador AEAD `ChaCha20-Poly1305` compatível byte-a-byte com `crates/host-core`.
 *
 * Layout na rede (`<= 1200` bytes):
 * `[UdpPacketHeader (12B AAD em claro)][Ciphertext (N bytes)][Poly1305 Tag (16B)]`
 *
 * Nonce de 12 bytes (Big-Endian):
 * - Bytes `0..3`: `sessionId` (24-bit zero-extended em 4 bytes Big-Endian)
 * - Bytes `4..11`: `packetSeq` (8 bytes Big-Endian)
 */
class AeadUdpCipher(
    sessionKey: ByteArray,
) {
    private val keySpec: SecretKeySpec
    private val encryptLock = Any()
    private val decryptLock = Any()

    init {
        require(sessionKey.size == KEY_SIZE_BYTES) {
            "chave ChaCha20-Poly1305 deve ter exatamente $KEY_SIZE_BYTES bytes (recebido ${sessionKey.size})"
        }
        keySpec = SecretKeySpec(sessionKey.copyOf(), KEY_ALGORITHM)
    }

    /**
     * Cifra `plaintext` autenticando o [UdpPacketHeader] de 12 bytes como AAD.
     */
    fun seal(
        header: UdpPacketHeader,
        plaintext: ByteArray,
        offset: Int = 0,
        length: Int = plaintext.size,
    ): ByteArray {
        require(offset >= 0 && length >= 0 && offset + length <= plaintext.size) {
            "intervalo inválido de plaintext: offset=$offset, length=$length, size=${plaintext.size}"
        }
        val wireSize = LunaProtocolConstants.UDP_HEADER_AAD_BYTES +
            length +
            LunaProtocolConstants.AEAD_TAG_BYTES
        if (wireSize > LunaProtocolConstants.MAX_UDP_PACKET_BYTES) {
            throw ProtocolException.MtuExceeded(wireSize)
        }

        val headerBytes = ByteArray(LunaProtocolConstants.UDP_HEADER_AAD_BYTES)
        header.encode(ByteBuffer.wrap(headerBytes).order(ByteOrder.BIG_ENDIAN))
        val nonce = buildNonce(header.sessionId, header.packetSeq)

        val ciphertextAndTag = synchronized(encryptLock) {
            val cipher = Cipher.getInstance(CIPHER_TRANSFORMATION)
            cipher.init(Cipher.ENCRYPT_MODE, keySpec, IvParameterSpec(nonce))
            cipher.updateAAD(headerBytes)
            cipher.doFinal(plaintext, offset, length)
        }

        val out = ByteArray(LunaProtocolConstants.UDP_HEADER_AAD_BYTES + ciphertextAndTag.size)
        System.arraycopy(headerBytes, 0, out, 0, LunaProtocolConstants.UDP_HEADER_AAD_BYTES)
        System.arraycopy(
            ciphertextAndTag,
            0,
            out,
            LunaProtocolConstants.UDP_HEADER_AAD_BYTES,
            ciphertextAndTag.size,
        )
        return out
    }

    /**
     * Autentica o AAD de 12 bytes e descriptografa um datagrama UDP recebido.
     */
    fun open(
        datagram: ByteArray,
        offset: Int = 0,
        length: Int = datagram.size,
        expectedSessionId: Int? = null,
    ): DecryptedUdpPacket {
        require(offset >= 0 && length >= 0 && offset + length <= datagram.size) {
            "intervalo inválido de datagrama: offset=$offset, length=$length, size=${datagram.size}"
        }
        if (length > LunaProtocolConstants.MAX_UDP_PACKET_BYTES) {
            throw ProtocolException.MtuExceeded(length)
        }
        val minBytes = LunaProtocolConstants.UDP_HEADER_AAD_BYTES + LunaProtocolConstants.AEAD_TAG_BYTES
        if (length < minBytes) {
            throw ProtocolException.TruncatedPacket(expected = minBytes, actual = length)
        }

        val header = UdpPacketHeader.decode(
            ByteBuffer.wrap(datagram, offset, LunaProtocolConstants.UDP_HEADER_AAD_BYTES)
                .order(ByteOrder.BIG_ENDIAN),
        )
        if (expectedSessionId != null) {
            val maskedExpected = expectedSessionId and SESSION_ID_MASK
            if (header.sessionId != maskedExpected) {
                throw AeadSecurityException.SessionMismatch(
                    expectedSessionId = maskedExpected,
                    actualSessionId = header.sessionId,
                )
            }
        }

        val nonce = buildNonce(header.sessionId, header.packetSeq)
        val ciphertextOffset = offset + LunaProtocolConstants.UDP_HEADER_AAD_BYTES
        val ciphertextLength = length - LunaProtocolConstants.UDP_HEADER_AAD_BYTES

        val plaintext = try {
            synchronized(decryptLock) {
                val cipher = Cipher.getInstance(CIPHER_TRANSFORMATION)
                cipher.init(Cipher.DECRYPT_MODE, keySpec, IvParameterSpec(nonce))
                cipher.updateAAD(datagram, offset, LunaProtocolConstants.UDP_HEADER_AAD_BYTES)
                cipher.doFinal(datagram, ciphertextOffset, ciphertextLength)
            }
        } catch (e: AEADBadTagException) {
            throw AeadSecurityException.AuthenticationFailed(e)
        } catch (e: GeneralSecurityException) {
            throw AeadSecurityException.AuthenticationFailed(e)
        }

        return DecryptedUdpPacket(header = header, plaintext = plaintext)
    }

    companion object {
        const val KEY_SIZE_BYTES: Int = 32
        const val NONCE_SIZE_BYTES: Int = 12
        const val CIPHER_TRANSFORMATION: String = "ChaCha20-Poly1305"
        const val KEY_ALGORITHM: String = "ChaCha20"
        private const val SESSION_ID_MASK: Int = 0x00FF_FFFF

        /**
         * Constrói o nonce AEAD de 12 bytes: `sessionId` (4B Big-Endian) + `packetSeq` (8B Big-Endian).
         */
        fun buildNonce(sessionId: Int, packetSeq: Long): ByteArray {
            val buf = ByteBuffer.allocate(NONCE_SIZE_BYTES).order(ByteOrder.BIG_ENDIAN)
            buf.putInt(sessionId and SESSION_ID_MASK)
            buf.putLong(packetSeq)
            return buf.array()
        }
    }
}

/**
 * Janela deslizante anti-replay de 64 pacotes (RFC 6479) sobre `packetSeq` unsigned de 64 bits.
 *
 * Aceita pacotes fora de ordem dentro dos últimos 64 números de sequência e rejeita
 * duplicatas ou pacotes mais antigos que `highestSeq - 63`.
 */
class ReplayWindow {
    private var initialized: Boolean = false
    private var highestSeq: ULong = 0uL
    private var bitmap: ULong = 0uL

    /**
     * Verifica sem mutar estado se `seq` seria aceito pela janela (útil antes da descriptografia).
     */
    @Synchronized
    fun canAccept(seq: Long): Boolean {
        if (!initialized) return true
        val uSeq = seq.toULong()
        if (uSeq > highestSeq) return true
        val diff = highestSeq - uSeq
        if (diff >= WINDOW_SIZE.toULong()) return false
        val mask = 1uL shl diff.toInt()
        return (bitmap and mask) == 0uL
    }

    /**
     * Registra `seq` na janela após autenticação AEAD bem-sucedida.
     * Retorna `true` se aceito e `false` se for replay ou antigo demais.
     */
    @Synchronized
    fun checkAndAccept(seq: Long): Boolean {
        val uSeq = seq.toULong()
        if (!initialized) {
            initialized = true
            highestSeq = uSeq
            bitmap = 1uL
            return true
        }

        if (uSeq > highestSeq) {
            val shift = uSeq - highestSeq
            bitmap = if (shift >= WINDOW_SIZE.toULong()) {
                1uL
            } else {
                (bitmap shl shift.toInt()) or 1uL
            }
            highestSeq = uSeq
            return true
        }

        val diff = highestSeq - uSeq
        if (diff >= WINDOW_SIZE.toULong()) {
            return false
        }
        val mask = 1uL shl diff.toInt()
        if ((bitmap and mask) != 0uL) {
            return false
        }
        bitmap = bitmap or mask
        return true
    }

    @Synchronized
    fun highestSequence(): Long? = if (initialized) highestSeq.toLong() else null

    @Synchronized
    fun reset() {
        initialized = false
        highestSeq = 0uL
        bitmap = 0uL
    }

    companion object {
        const val WINDOW_SIZE: Int = 64
    }
}

/**
 * Motivo detalhado pelo qual o [VideoFrameReassembler] solicitou keyframe (PLI).
 */
sealed class VideoPacketLossReason {
    data class FrameIdGap(val expectedFrameId: Int, val receivedFrameId: Int) : VideoPacketLossReason()
    data class FragmentTimeout(val frameId: Int, val receivedFragments: Int, val expectedFragments: Int) :
        VideoPacketLossReason()

    data class IncompleteFrameDropped(
        val frameId: Int,
        val receivedFragments: Int,
        val expectedFragments: Int,
    ) : VideoPacketLossReason()
}

/**
 * Quadro de vídeo H.264/HEVC completo remontado a partir das fatias [VideoFragment].
 */
data class ReassembledVideoFrame(
    val frameId: Int,
    val ptsUs: Long,
    val isKeyframe: Boolean,
    val isCodecConfig: Boolean,
    val data: ByteArray,
) {
    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is ReassembledVideoFrame) return false
        return frameId == other.frameId &&
            ptsUs == other.ptsUs &&
            isKeyframe == other.isKeyframe &&
            isCodecConfig == other.isCodecConfig &&
            data.contentEquals(other.data)
    }

    override fun hashCode(): Int {
        var result = frameId
        result = 31 * result + ptsUs.hashCode()
        result = 31 * result + isKeyframe.hashCode()
        result = 31 * result + isCodecConfig.hashCode()
        result = 31 * result + data.contentHashCode()
        return result
    }
}

/**
 * Remontador de quadros de vídeo por `frameId` até `VIDEO_FLAG_END_OF_FRAME`.
 *
 * Detecta imediatamente gaps de `frameId`, frames incompletos superados por frames mais novos
 * e timeouts de fragmentos perdidos, acionando [onPacketLossDetected] para disparar
 * `ClientControlMessage.RequestKeyframe` (PLI).
 */
class VideoFrameReassembler(
    private val fragmentTimeoutMs: Long = DEFAULT_FRAGMENT_TIMEOUT_MS,
    private val maxBufferedFrames: Int = DEFAULT_MAX_BUFFERED_FRAMES,
    private val pliCooldownMs: Long = 0L,
    private val clockMs: () -> Long = { System.nanoTime() / 1_000_000L },
    private val onPacketLossDetected: () -> Unit = {},
    private val onPacketLossReason: ((VideoPacketLossReason) -> Unit)? = null,
) {
    private class PendingFrame(
        val frameId: Int,
        val ptsUs: Long,
        val fragCount: Int,
        val firstReceivedMs: Long,
    ) {
        val chunks: Array<ByteArray?> = arrayOfNulls(fragCount)
        var receivedCount: Int = 0
        var totalBytes: Int = 0
        var isKeyframe: Boolean = false
        var isCodecConfig: Boolean = false
        var sawEndOfFrame: Boolean = false
    }

    private val pendingFrames = LinkedHashMap<Int, PendingFrame>()
    private var hasSeenFrame: Boolean = false
    private var highestSeenFrameId: Int = 0
    private var hasCompletedFrame: Boolean = false
    private var lastCompletedFrameId: Int = 0
    private var lastPliSentMs: Long = Long.MIN_VALUE

    @Synchronized
    fun onFragment(fragment: VideoFragment): ReassembledVideoFrame? {
        if (fragment.fragCount <= 0 || fragment.fragCount > 0xFF) return null
        if (fragment.fragIndex < 0 || fragment.fragIndex >= fragment.fragCount) return null

        val nowMs = clockMs()
        expireTimedOutFramesLocked(nowMs)

        // Descarta fragmentos atrasados de frames já concluídos (exceto codec config SPS/PPS).
        if (hasCompletedFrame && !fragment.isCodecConfig && !isNewerFrameId(fragment.frameId, lastCompletedFrameId)) {
            return null
        }

        val existing = pendingFrames[fragment.frameId]
        val entry = if (existing != null) {
            if (existing.fragCount != fragment.fragCount) {
                pendingFrames.remove(fragment.frameId)
                notifyPacketLossLocked(
                    nowMs,
                    VideoPacketLossReason.IncompleteFrameDropped(
                        frameId = fragment.frameId,
                        receivedFragments = existing.receivedCount,
                        expectedFragments = existing.fragCount,
                    ),
                )
                return null
            }
            existing
        } else {
            if (hasSeenFrame && isNewerFrameId(fragment.frameId, highestSeenFrameId)) {
                val delta = fragment.frameId - highestSeenFrameId
                if (delta > 1) {
                    dropOlderPendingFramesLocked(
                        cutoffFrameId = fragment.frameId,
                        nowMs = nowMs,
                        emitIndividualDrops = false,
                    )
                    notifyPacketLossLocked(
                        nowMs,
                        VideoPacketLossReason.FrameIdGap(
                            expectedFrameId = highestSeenFrameId + 1,
                            receivedFrameId = fragment.frameId,
                        ),
                    )
                } else {
                    // Novo frame consecutivo começou: qualquer frame anterior que já recebeu END_OF_FRAME
                    // mas ainda está incompleto certamente perdeu algum fragmento intermediário.
                    dropOlderEndedIncompleteFramesLocked(fragment.frameId, nowMs)
                }
                highestSeenFrameId = fragment.frameId
            } else if (!hasSeenFrame) {
                hasSeenFrame = true
                highestSeenFrameId = fragment.frameId
            }

            while (pendingFrames.size >= maxBufferedFrames) {
                val oldestKey = pendingFrames.keys.firstOrNull() ?: break
                val evicted = pendingFrames.remove(oldestKey) ?: break
                notifyPacketLossLocked(
                    nowMs,
                    VideoPacketLossReason.IncompleteFrameDropped(
                        frameId = evicted.frameId,
                        receivedFragments = evicted.receivedCount,
                        expectedFragments = evicted.fragCount,
                    ),
                )
            }

            PendingFrame(
                frameId = fragment.frameId,
                ptsUs = fragment.ptsUs,
                fragCount = fragment.fragCount,
                firstReceivedMs = nowMs,
            ).also { pendingFrames[fragment.frameId] = it }
        }

        if (entry.chunks[fragment.fragIndex] == null) {
            entry.chunks[fragment.fragIndex] = fragment.payload
            entry.receivedCount += 1
            entry.totalBytes += fragment.payload.size
        }
        if (fragment.isKeyframe) entry.isKeyframe = true
        if (fragment.isCodecConfig) entry.isCodecConfig = true
        if (fragment.isEndOfFrame) entry.sawEndOfFrame = true

        if (entry.receivedCount == entry.fragCount && entry.sawEndOfFrame) {
            pendingFrames.remove(entry.frameId)
            val assembled = ByteArray(entry.totalBytes)
            var cursor = 0
            for (i in 0 until entry.fragCount) {
                val chunk = entry.chunks[i] ?: continue
                System.arraycopy(chunk, 0, assembled, cursor, chunk.size)
                cursor += chunk.size
            }

            // Se ainda havia frames mais antigos pendentes quando este completou, houve perda.
            dropOlderPendingFramesLocked(
                cutoffFrameId = entry.frameId,
                nowMs = nowMs,
                emitIndividualDrops = true,
            )

            if (!hasCompletedFrame || isNewerFrameId(entry.frameId, lastCompletedFrameId)) {
                hasCompletedFrame = true
                lastCompletedFrameId = entry.frameId
            }

            return ReassembledVideoFrame(
                frameId = entry.frameId,
                ptsUs = entry.ptsUs,
                isKeyframe = entry.isKeyframe,
                isCodecConfig = entry.isCodecConfig,
                data = assembled,
            )
        }

        return null
    }

    /**
     * Verifica timeouts de fragmentos perdidos no buffer pendente.
     * Retorna a quantidade de frames expirados e descartados.
     */
    @Synchronized
    fun checkTimeouts(): Int = expireTimedOutFramesLocked(clockMs())

    @Synchronized
    fun pendingFrameCount(): Int = pendingFrames.size

    @Synchronized
    fun reset() {
        pendingFrames.clear()
        hasSeenFrame = false
        highestSeenFrameId = 0
        hasCompletedFrame = false
        lastCompletedFrameId = 0
        lastPliSentMs = Long.MIN_VALUE
    }

    private fun expireTimedOutFramesLocked(nowMs: Long): Int {
        if (pendingFrames.isEmpty()) return 0
        val iterator = pendingFrames.entries.iterator()
        var expiredCount = 0
        while (iterator.hasNext()) {
            val entry = iterator.next().value
            if (nowMs - entry.firstReceivedMs >= fragmentTimeoutMs) {
                iterator.remove()
                expiredCount += 1
                notifyPacketLossLocked(
                    nowMs,
                    VideoPacketLossReason.FragmentTimeout(
                        frameId = entry.frameId,
                        receivedFragments = entry.receivedCount,
                        expectedFragments = entry.fragCount,
                    ),
                )
            }
        }
        return expiredCount
    }

    private fun dropOlderEndedIncompleteFramesLocked(newerFrameId: Int, nowMs: Long) {
        val iterator = pendingFrames.entries.iterator()
        while (iterator.hasNext()) {
            val entry = iterator.next().value
            if (isNewerFrameId(newerFrameId, entry.frameId) && entry.sawEndOfFrame) {
                iterator.remove()
                notifyPacketLossLocked(
                    nowMs,
                    VideoPacketLossReason.IncompleteFrameDropped(
                        frameId = entry.frameId,
                        receivedFragments = entry.receivedCount,
                        expectedFragments = entry.fragCount,
                    ),
                )
            }
        }
    }

    private fun dropOlderPendingFramesLocked(
        cutoffFrameId: Int,
        nowMs: Long,
        emitIndividualDrops: Boolean,
    ) {
        val iterator = pendingFrames.entries.iterator()
        while (iterator.hasNext()) {
            val entry = iterator.next().value
            if (isNewerFrameId(cutoffFrameId, entry.frameId)) {
                iterator.remove()
                if (emitIndividualDrops) {
                    notifyPacketLossLocked(
                        nowMs,
                        VideoPacketLossReason.IncompleteFrameDropped(
                            frameId = entry.frameId,
                            receivedFragments = entry.receivedCount,
                            expectedFragments = entry.fragCount,
                        ),
                    )
                }
            }
        }
    }

    private fun notifyPacketLossLocked(nowMs: Long, reason: VideoPacketLossReason) {
        if (pliCooldownMs > 0L && lastPliSentMs != Long.MIN_VALUE && (nowMs - lastPliSentMs) < pliCooldownMs) {
            return
        }
        lastPliSentMs = nowMs
        onPacketLossReason?.invoke(reason)
        onPacketLossDetected()
    }

    private fun isNewerFrameId(candidate: Int, reference: Int): Boolean =
        (candidate - reference) > 0

    companion object {
        const val DEFAULT_FRAGMENT_TIMEOUT_MS: Long = 40L
        const val DEFAULT_MAX_BUFFERED_FRAMES: Int = 4
    }
}

/**
 * Callbacks de recepção de mídia do [AeadUdpTransport].
 */
interface AeadUdpMediaListener {
    fun onVideoFrame(frame: ReassembledVideoFrame)
    fun onAudioFrame(packet: AudioFramePacket)
    fun onFastFeedback(payload: ByteArray) {}
    fun onPacketLossDetected()
    fun onSecurityDrop(reason: AeadSecurityException) {}
}

/**
 * Estatísticas em tempo real do canal UDP criptografado.
 */
data class UdpTransportStats(
    val packetsSent: Long,
    val packetsReceived: Long,
    val replayDrops: Long,
    val authDrops: Long,
    val videoFramesAssembled: Long,
    val pliRequestsTriggered: Long,
)

/**
 * Transporte UDP assíncrono em Coroutines protegido por `ChaCha20-Poly1305` (AAD 12B),
 * janela anti-replay de 64 pacotes, priorização DSCP EF (`0xB8` Wi-Fi WMM),
 * remontagem de vídeo com disparo imediato de PLI e envio micro-burst para toques críticos.
 */
class AeadUdpTransport(
    val sessionId: Int,
    sessionKey: ByteArray,
    private val remoteAddress: InetSocketAddress,
    private val localPort: Int = 0,
    private val fragmentTimeoutMs: Long = VideoFrameReassembler.DEFAULT_FRAGMENT_TIMEOUT_MS,
    private val microBurstDelayMs: Long = DEFAULT_MICRO_BURST_DELAY_MS,
    private val ioDispatcher: CoroutineDispatcher = Dispatchers.IO,
    private val onPacketLossDetected: () -> Unit = {},
) : AutoCloseable {
    private val cipher = AeadUdpCipher(sessionKey)
    private val replayWindow = ReplayWindow()
    private val sendMutex = Mutex()
    private val txSeq = AtomicLong(0L)
    private val closed = AtomicBoolean(false)

    private val packetsSentCount = AtomicLong(0L)
    private val packetsReceivedCount = AtomicLong(0L)
    private val replayDropsCount = AtomicLong(0L)
    private val authDropsCount = AtomicLong(0L)
    private val videoFramesCount = AtomicLong(0L)
    private val pliTriggersCount = AtomicLong(0L)

    @Volatile
    private var socket: DatagramSocket? = null

    @Volatile
    private var receiveJob: Job? = null

    val boundLocalPort: Int
        get() = socket?.localPort ?: -1

    /**
     * Abre o socket UDP configurando DSCP EF (`0xB8`) para fila Wi-Fi WMM de baixa latência
     * e buffers de recepção/envio amplos.
     */
    @Synchronized
    fun open(): Int = openSocket().localPort

    @Synchronized
    private fun openSocket(): DatagramSocket {
        check(!closed.get()) { "AeadUdpTransport já foi encerrado" }
        socket?.let { return it }

        val sock = if (localPort > 0) {
            DatagramSocket(localPort)
        } else {
            DatagramSocket()
        }
        configureSocket(sock)
        socket = sock
        return sock
    }

    /**
     * Inicia o loop assíncrono de recepção, descriptografia AEAD, filtro anti-replay e
     * remontagem de quadros de vídeo / áudio.
     */
    fun startReceiving(
        scope: CoroutineScope,
        listener: AeadUdpMediaListener,
    ): Job {
        open()
        val reassembler = VideoFrameReassembler(
            fragmentTimeoutMs = fragmentTimeoutMs,
            onPacketLossDetected = {
                pliTriggersCount.incrementAndGet()
                onPacketLossDetected()
                listener.onPacketLossDetected()
            },
        )

        val job = scope.launch(ioDispatcher) {
            val rxBuffer = ByteArray(LunaProtocolConstants.MAX_UDP_PACKET_BYTES)
            val datagram = DatagramPacket(rxBuffer, rxBuffer.size)

            while (currentCoroutineContext().isActive && !closed.get()) {
                val activeSocket = socket ?: break
                datagram.setData(rxBuffer, 0, rxBuffer.size)
                try {
                    activeSocket.receive(datagram)
                } catch (_: SocketTimeoutException) {
                    reassembler.checkTimeouts()
                    continue
                } catch (_: SocketException) {
                    if (closed.get()) break
                    continue
                } catch (_: IOException) {
                    if (closed.get()) break
                    continue
                }

                val packetLength = datagram.length
                val decrypted = try {
                    decryptAndValidateIncoming(rxBuffer, packetLength)
                } catch (sec: AeadSecurityException) {
                    listener.onSecurityDrop(sec)
                    continue
                } catch (_: ProtocolException) {
                    continue
                }

                packetsReceivedCount.incrementAndGet()
                val payloadBuf = ByteBuffer.wrap(decrypted.plaintext).order(ByteOrder.BIG_ENDIAN)
                when (decrypted.header.packetType) {
                    PacketType.VideoFrag -> {
                        val frag = runCatching { VideoFragment.decodePayload(payloadBuf) }.getOrNull()
                            ?: continue
                        val completeFrame = reassembler.onFragment(frag)
                        if (completeFrame != null) {
                            videoFramesCount.incrementAndGet()
                            listener.onVideoFrame(completeFrame)
                        }
                    }

                    PacketType.AudioFrame -> {
                        val audio = runCatching { AudioFramePacket.decodePayload(payloadBuf) }.getOrNull()
                            ?: continue
                        listener.onAudioFrame(audio)
                    }

                    PacketType.FastFeedback -> {
                        listener.onFastFeedback(decrypted.plaintext)
                    }

                    PacketType.TouchBatch -> {
                        // Cliente não consome TouchBatch de entrada; reservado ao host.
                    }
                }
            }
        }
        receiveJob = job
        return job
    }

    /**
     * Descriptografa um datagrama recebido validando `sessionId`, tag `Poly1305` e
     * atualizando a janela anti-replay de 64 pacotes somente após autenticação AEAD.
     */
    internal fun decryptAndValidateIncoming(
        datagram: ByteArray,
        length: Int = datagram.size,
    ): DecryptedUdpPacket {
        val decrypted = try {
            cipher.open(
                datagram = datagram,
                offset = 0,
                length = length,
                expectedSessionId = sessionId,
            )
        } catch (e: AeadSecurityException) {
            authDropsCount.incrementAndGet()
            throw e
        }

        if (!replayWindow.checkAndAccept(decrypted.header.packetSeq)) {
            replayDropsCount.incrementAndGet()
            throw AeadSecurityException.ReplayRejected(decrypted.header.packetSeq)
        }
        return decrypted
    }

    /**
     * Envia um [TouchBatchPacket] cifrado com `ChaCha20-Poly1305`.
     *
     * Ações de transição (`Down`, `Up`, `PointerDown`, `PointerUp`) usam envio *micro-burst*
     * (2 transmissões do mesmo datagrama selado com intervalo de 2 ms) para mitigar perda em Wi-Fi
     * sem duplicar o toque no host (deduplicado pela janela anti-replay).
     */
    suspend fun sendTouchBatch(batch: TouchBatchPacket): Int {
        val payloadBuf = ByteBuffer.allocate(LunaProtocolConstants.MAX_TOUCH_BATCH_PAYLOAD_BYTES)
            .order(ByteOrder.BIG_ENDIAN)
        batch.encodePayload(payloadBuf)
        val payload = ByteArray(payloadBuf.position())
        payloadBuf.flip()
        payloadBuf.get(payload)

        val repeatCount = if (isTransitionTouchAction(batch.action)) {
            MICRO_BURST_SEND_COUNT
        } else {
            1
        }
        return sendEncryptedPayload(
            packetType = PacketType.TouchBatch,
            plaintext = payload,
            repeatCount = repeatCount,
        )
    }

    /**
     * Envia um pacote arbitrário cifrado (ex.: `FastFeedback` ou `VideoFrag` em testes loopback).
     */
    suspend fun sendEncryptedPayload(
        packetType: PacketType,
        plaintext: ByteArray,
        repeatCount: Int = 1,
    ): Int {
        require(repeatCount >= 1) { "repeatCount deve ser >= 1" }
        val activeSocket = socket ?: openSocket()

        val seq = txSeq.getAndIncrement()
        val header = UdpPacketHeader(
            packetType = packetType,
            sessionId = sessionId,
            packetSeq = seq,
        )
        val wireBytes = cipher.seal(header = header, plaintext = plaintext)

        withContext(ioDispatcher) {
            sendMutex.withLock {
                val packet = DatagramPacket(wireBytes, wireBytes.size, remoteAddress)
                for (attempt in 0 until repeatCount) {
                    if (attempt > 0 && microBurstDelayMs > 0L) {
                        delay(microBurstDelayMs)
                    }
                    activeSocket.send(packet)
                    packetsSentCount.incrementAndGet()
                }
            }
        }
        return repeatCount
    }

    fun statsSnapshot(): UdpTransportStats = UdpTransportStats(
        packetsSent = packetsSentCount.get(),
        packetsReceived = packetsReceivedCount.get(),
        replayDrops = replayDropsCount.get(),
        authDrops = authDropsCount.get(),
        videoFramesAssembled = videoFramesCount.get(),
        pliRequestsTriggered = pliTriggersCount.get(),
    )

    @Synchronized
    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        receiveJob?.cancel()
        receiveJob = null
        runCatching { socket?.close() }
        socket = null
    }

    private fun configureSocket(sock: DatagramSocket) {
        runCatching { sock.trafficClass = DSCP_EF_TRAFFIC_CLASS }
        runCatching { sock.receiveBufferSize = DEFAULT_RECV_BUFFER_BYTES }
        runCatching { sock.sendBufferSize = DEFAULT_SEND_BUFFER_BYTES }
        runCatching { sock.soTimeout = DEFAULT_SOCKET_POLL_TIMEOUT_MS }
    }

    companion object {
        /** DSCP 46 (Expedited Forwarding) << 2 = 0xB8 para priorização Wi-Fi WMM. */
        const val DSCP_EF_TRAFFIC_CLASS: Int = 0xB8
        const val DEFAULT_RECV_BUFFER_BYTES: Int = 2 * 1024 * 1024
        const val DEFAULT_SEND_BUFFER_BYTES: Int = 512 * 1024
        const val DEFAULT_SOCKET_POLL_TIMEOUT_MS: Int = 25
        const val MICRO_BURST_SEND_COUNT: Int = 2
        const val DEFAULT_MICRO_BURST_DELAY_MS: Long = 2L

        fun isTransitionTouchAction(action: TouchAction): Boolean = when (action) {
            TouchAction.Down,
            TouchAction.Up,
            TouchAction.PointerDown,
            TouchAction.PointerUp,
            -> true

            TouchAction.Move,
            TouchAction.Cancel,
            -> false
        }

        fun resolveRemoteAddress(host: String, port: Int): InetSocketAddress =
            InetSocketAddress(InetAddress.getByName(host), port)
    }
}
