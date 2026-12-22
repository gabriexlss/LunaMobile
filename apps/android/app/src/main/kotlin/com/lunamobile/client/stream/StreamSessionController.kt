package com.lunamobile.client.stream

import android.content.Context
import android.view.Surface
import com.lunamobile.client.capabilities.ClientCapabilitiesDetector
import com.lunamobile.client.protocol.AudioFramePacket
import com.lunamobile.client.protocol.HostControlMessage
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.PacketType
import com.lunamobile.client.protocol.StreamRequestConfig
import com.lunamobile.client.protocol.TouchBatchPacket
import com.lunamobile.client.protocol.VideoCodecId
import com.lunamobile.client.security.AeadUdpMediaListener
import com.lunamobile.client.security.AeadUdpTransport
import com.lunamobile.client.security.CertificateFingerprint
import com.lunamobile.client.security.ControlConnectionState
import com.lunamobile.client.security.PairedHostRecord
import com.lunamobile.client.security.ReassembledVideoFrame
import com.lunamobile.client.security.TlsControlSession
import com.lunamobile.client.security.TlsPairingClient
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Utilitário puro de conversão hexadecimal para a chave efêmera AEAD `udp_key_hex` (32 bytes / 64 chars).
 */
object SessionKeyHexCodec {
    const val KEY_BYTES = 32
    const val KEY_HEX_LENGTH = KEY_BYTES * 2

    fun decodeKey32(hex: String): ByteArray {
        val clean = hex.trim()
        require(clean.length == KEY_HEX_LENGTH) {
            "udp_key_hex inválido: esperados $KEY_HEX_LENGTH chars hex (32 bytes), recebidos ${clean.length}"
        }
        val out = ByteArray(KEY_BYTES)
        for (i in 0 until KEY_BYTES) {
            val hi = hexDigit(clean[i * 2])
            val lo = hexDigit(clean[i * 2 + 1])
            require(hi >= 0 && lo >= 0) {
                "udp_key_hex contém caractere hexadecimal inválido na posição ${i * 2}"
            }
            out[i] = ((hi shl 4) or lo).toByte()
        }
        return out
    }

    private fun hexDigit(ch: Char): Int = when (ch) {
        in '0'..'9' -> ch - '0'
        in 'a'..'f' -> 10 + (ch - 'a')
        in 'A'..'F' -> 10 + (ch - 'A')
        else -> -1
    }
}

/**
 * Estado observável do controlador ponta-a-ponta da sessão de streaming.
 */
sealed class StreamSessionStatus {
    data object Idle : StreamSessionStatus()
    data object ConnectingControl : StreamSessionStatus()
    data object Negotiating : StreamSessionStatus()
    data class Streaming(
        val sessionId: Int,
        val udpPort: Int,
        val actualWidth: Int,
        val actualHeight: Int,
        val codec: VideoCodecId,
    ) : StreamSessionStatus()

    data class ReconnectingGraceHold(
        val attempt: Int,
        val maxAttempts: Int,
    ) : StreamSessionStatus()

    data class Failed(val message: String) : StreamSessionStatus()
    data object Stopped : StreamSessionStatus()
}

/**
 * Costura ponta-a-ponta da sessão Android na Onda 2:
 * 1. `TlsControlSession` (TLS 1.3 com pinning SHA-256) -> `Hello` -> `StartSession` -> `SessionReady` (`udp_key_hex`).
 * 2. `AeadUdpTransport` (`ChaCha20-Poly1305`) alimentando `HardwareVideoDecoder` e `LowLatencyAudioPlayer` (`LA1` + Opus).
 * 3. `MultiTouchCapturer` -> `sendTouchBatch` (micro-burst em transições) + PLI automático (`RequestKeyframe`).
 * 4. Controles de HUD (`Voltar=4`, `Home=3`, `Recentes=187`, `Pedir Keyframe`, `Desconectar` / `Desligar VM`) e RTT (`Ping`/`Pong`).
 */
class StreamSessionController(
    private val context: Context,
    private val args: StreamLaunchArgs,
    private val videoDecoder: HardwareVideoDecoder,
    private val audioPlayer: LowLatencyAudioPlayer,
    private val pairingClient: TlsPairingClient = TlsPairingClient(),
    private val ioDispatcher: CoroutineDispatcher = Dispatchers.IO,
    private val onStatusChanged: (StreamSessionStatus) -> Unit = {},
    private val onStatsUpdated: (StreamOverlayStats) -> Unit = {},
    private val onViewportChanged: (Int, Int) -> Unit = { _, _ -> },
) : AutoCloseable {

    private val scope = CoroutineScope(SupervisorJob() + ioDispatcher)
    private val started = AtomicBoolean(false)
    private val closed = AtomicBoolean(false)
    private val disconnecting = AtomicBoolean(false)
    private val lastPliMs = AtomicLong(0L)

    // Fila ordenada e não-bloqueante para que o thread de UI nunca aguarde I/O UDP.
    private val touchChannel = Channel<TouchBatchPacket>(
        capacity = TOUCH_QUEUE_CAPACITY,
        onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )

    @Volatile
    private var activeSurface: Surface? = null

    @Volatile
    private var controlSession: TlsControlSession? = null

    @Volatile
    private var udpTransport: AeadUdpTransport? = null

    @Volatile
    private var currentPeerAddress: String = args.hostAddress

    @Volatile
    private var currentCodec: VideoCodecId = args.codec

    @Volatile
    private var lastStatus: StreamSessionStatus = StreamSessionStatus.Idle

    private var controlLoopJob: Job? = null
    private var connectionWatchJob: Job? = null
    private var pingLoopJob: Job? = null
    private var statsLoopJob: Job? = null
    private var touchLoopJob: Job? = null

    /**
     * Retorna uma implementação de [StreamSessionCallbacks] pronta para plugar em `StreamActivity`.
     */
    fun asCallbacks(): StreamSessionCallbacks = object : StreamSessionCallbacks {
        override fun onSurfaceReady(surface: Surface, width: Int, height: Int, args: StreamLaunchArgs) {
            handleSurfaceReady(surface, width, height)
        }

        override fun onSurfaceDestroyed() {
            activeSurface = null
            videoDecoder.stop()
        }

        override fun onTouchBatch(batch: TouchBatchPacket) {
            enqueueTouchBatch(batch)
        }

        override fun onAndroidNavKey(keycode: Int) {
            sendAndroidNavKey(keycode)
        }

        override fun onRequestKeyframe() {
            requestKeyframe(force = true)
        }

        override fun onDisconnectRequested(shutdownVm: Boolean) {
            disconnectAsync(shutdownVm = shutdownVm)
        }
    }

    /**
     * Inicia a sessão uma única vez ao receber a primeira `Surface` válida; em eventos
     * subsequentes (`surfaceChanged`), apenas reanexa a `Surface` ao `HardwareVideoDecoder`.
     */
    fun handleSurfaceReady(surface: Surface, width: Int, height: Int) {
        if (closed.get() || disconnecting.get()) return
        activeSurface = surface

        if (!started.compareAndSet(false, true)) {
            if (videoDecoder.isRunning) {
                videoDecoder.updateSurface(surface, width, height)
            }
            return
        }

        scope.launch {
            runCatching {
                establishSession(surface)
            }.onFailure { err ->
                if (!closed.get() && !disconnecting.get()) {
                    emitStatus(
                        StreamSessionStatus.Failed(
                            err.message ?: "Falha ao conectar à sessão de streaming",
                        ),
                    )
                }
            }
        }
    }

    fun enqueueTouchBatch(batch: TouchBatchPacket) {
        if (closed.get() || disconnecting.get()) return
        touchChannel.trySend(batch)
    }

    fun sendAndroidNavKey(keycode: Int) {
        val session = controlSession ?: return
        scope.launch {
            runCatching { session.sendAndroidNavKey(keycode) }
        }
    }

    fun requestKeyframe(force: Boolean = false) {
        val session = controlSession ?: return
        val nowMs = System.nanoTime() / 1_000_000L
        if (!force) {
            val prev = lastPliMs.get()
            if (prev > 0L && nowMs - prev < PLI_COOLDOWN_MS) {
                return
            }
            if (!lastPliMs.compareAndSet(prev, nowMs)) {
                return
            }
        } else {
            lastPliMs.set(nowMs)
        }
        scope.launch {
            runCatching { session.sendRequestKeyframe() }
        }
    }

    /**
     * Envia `StopSession(shutdownVm)` em background antes de encerrar sockets e pipelines.
     */
    fun disconnectAsync(shutdownVm: Boolean) {
        if (!disconnecting.compareAndSet(false, true)) return
        val session = controlSession
        val transport = udpTransport
        CoroutineScope(Dispatchers.IO).launch {
            if (session != null) {
                withTimeoutOrNull(STOP_SESSION_TIMEOUT_MS) {
                    runCatching { session.sendStopSession(shutdownVm = shutdownVm) }
                }
            }
            runCatching { transport?.close() }
            runCatching { session?.close() }
            close()
        }
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        touchChannel.close()
        controlLoopJob?.cancel()
        connectionWatchJob?.cancel()
        pingLoopJob?.cancel()
        statsLoopJob?.cancel()
        touchLoopJob?.cancel()

        runCatching { udpTransport?.close() }
        udpTransport = null
        runCatching { controlSession?.close() }
        controlSession = null

        videoDecoder.stop()
        audioPlayer.stop()
        emitStatus(StreamSessionStatus.Stopped)
        scope.cancel()
    }

    private suspend fun establishSession(surface: Surface) {
        if (!CertificateFingerprint.isValidSha256Hex(args.certFingerprintSha256)) {
            emitStatus(
                StreamSessionStatus.Failed(
                    "Host não pareado (fingerprint SHA-256 ausente). Pareie o PC no lobby.",
                ),
            )
            return
        }

        emitStatus(StreamSessionStatus.ConnectingControl)
        val pairedRecord = PairedHostRecord(
            id = "host-${args.certFingerprintSha256.take(12)}",
            hostName = args.hostName,
            lanIp = args.hostAddress,
            tailscaleIp = args.tailscaleAddress,
            controlPort = args.controlPort,
            certFingerprintSha256 = args.certFingerprintSha256,
        )

        val session = pairingClient.connectManagedControlSession(pairedRecord)
        controlSession = session

        val initialConn = session.connectionState.value
        if (initialConn is ControlConnectionState.Connected) {
            currentPeerAddress = initialConn.peerAddress
        }

        emitStatus(StreamSessionStatus.Negotiating)
        val caps = ClientCapabilitiesDetector.detect(context)
        session.sendHello(caps)

        val requestConfig = StreamRequestConfig(
            targetWidth = args.targetWidth,
            targetHeight = args.targetHeight,
            targetDpi = args.targetDpi.takeIf { it > 0 } ?: caps.densityDpi,
            targetFps = args.targetFps,
            codec = args.codec,
            bitrateKbps = args.bitrateKbps,
            muteHostSpeakers = args.muteHostSpeakers,
            launchPackage = args.launchPackage,
        )
        session.sendStartSession(requestConfig)

        val ready = withTimeout(SESSION_READY_TIMEOUT_MS) {
            awaitSessionReady(session)
        }

        activateMediaSession(ready, surface)
        startTouchSenderLoop()
        startControlEventLoop(session)
        startConnectionWatcher(session)
        startPeriodicPingLoop(session)
        startStatsLoop(session)
    }

    private suspend fun awaitSessionReady(
        session: TlsControlSession,
    ): HostControlMessage.SessionReady {
        while (true) {
            when (val msg = session.receive()) {
                is HostControlMessage.SessionReady -> return msg
                is HostControlMessage.Error -> throw IllegalStateException(msg.message)
                is HostControlMessage.ViewportChanged -> onViewportChanged(msg.width, msg.height)
                else -> Unit
            }
        }
    }

    private suspend fun activateMediaSession(
        ready: HostControlMessage.SessionReady,
        surface: Surface,
    ) {
        val udpKey = SessionKeyHexCodec.decodeKey32(ready.udpKeyHex)
        currentCodec = ready.codec
        onViewportChanged(ready.actualWidth, ready.actualHeight)

        if (surface.isValid) {
            videoDecoder.start(
                surface = surface,
                width = ready.actualWidth,
                height = ready.actualHeight,
                targetFps = args.targetFps,
                codec = ready.codec,
            )
        }
        if (!audioPlayer.isRunning) {
            audioPlayer.start()
        }

        udpTransport?.close()
        val remoteAddr = AeadUdpTransport.resolveRemoteAddress(currentPeerAddress, ready.udpPort)
        val transport = AeadUdpTransport(
            sessionId = ready.sessionId,
            sessionKey = udpKey,
            remoteAddress = remoteAddr,
            ioDispatcher = ioDispatcher,
            onPacketLossDetected = { requestKeyframe(force = false) },
        )
        udpTransport = transport

        transport.startReceiving(
            scope = scope,
            listener = object : AeadUdpMediaListener {
                override fun onVideoFrame(frame: ReassembledVideoFrame) {
                    val flags =
                        (if (frame.isKeyframe) LunaProtocolConstants.VIDEO_FLAG_KEYFRAME else 0) or
                            (if (frame.isCodecConfig) LunaProtocolConstants.VIDEO_FLAG_CODEC_CONFIG else 0)
                    videoDecoder.submitAccessUnit(
                        data = frame.data,
                        ptsUs = frame.ptsUs,
                        flags = flags,
                    )
                }

                override fun onAudioFrame(packet: AudioFramePacket) {
                    audioPlayer.submitAudioPacket(packet)
                }

                override fun onPacketLossDetected() {
                    requestKeyframe(force = false)
                }
            },
        )

        // Envia punch/keepalive cifrado para que o host e o túnel NAT/Tailscale conheçam nossa porta UDP local.
        runCatching {
            transport.sendEncryptedPayload(
                packetType = PacketType.FastFeedback,
                plaintext = byteArrayOf(0x00),
            )
        }

        emitStatus(
            StreamSessionStatus.Streaming(
                sessionId = ready.sessionId,
                udpPort = ready.udpPort,
                actualWidth = ready.actualWidth,
                actualHeight = ready.actualHeight,
                codec = ready.codec,
            ),
        )
    }

    private fun startTouchSenderLoop() {
        touchLoopJob?.cancel()
        touchLoopJob = scope.launch {
            for (batch in touchChannel) {
                val activeTransport = udpTransport ?: continue
                runCatching {
                    activeTransport.sendTouchBatch(batch)
                }
            }
        }
    }

    private fun startControlEventLoop(session: TlsControlSession) {
        controlLoopJob?.cancel()
        controlLoopJob = session.startReceivingLoop(
            scope = scope,
            onMessage = { msg ->
                when (msg) {
                    is HostControlMessage.SessionReady -> {
                        val surface = activeSurface
                        if (surface != null && surface.isValid) {
                            activateMediaSession(msg, surface)
                        }
                    }

                    is HostControlMessage.ViewportChanged -> {
                        onViewportChanged(msg.width, msg.height)
                    }

                    is HostControlMessage.Error -> {
                        emitStatus(StreamSessionStatus.Failed(msg.message))
                    }

                    else -> Unit
                }
            },
            onReconnected = { reconnectedSession ->
                val state = reconnectedSession.connectionState.value
                if (state is ControlConnectionState.Connected) {
                    currentPeerAddress = state.peerAddress
                }
            },
            onPermanentDisconnect = { err ->
                if (!closed.get() && !disconnecting.get()) {
                    emitStatus(
                        StreamSessionStatus.Failed(
                            "Conexão encerrada: ${err.message ?: "host inacessível"}",
                        ),
                    )
                }
            },
        )
    }

    private fun startConnectionWatcher(session: TlsControlSession) {
        connectionWatchJob?.cancel()
        connectionWatchJob = scope.launch {
            session.connectionState.collect { state ->
                when (state) {
                    is ControlConnectionState.Connected -> {
                        currentPeerAddress = state.peerAddress
                    }

                    is ControlConnectionState.ReconnectingGraceHold -> {
                        emitStatus(
                            StreamSessionStatus.ReconnectingGraceHold(
                                attempt = state.attempt,
                                maxAttempts = state.maxAttempts,
                            ),
                        )
                    }

                    else -> Unit
                }
            }
        }
    }

    private fun startPeriodicPingLoop(session: TlsControlSession) {
        pingLoopJob?.cancel()
        pingLoopJob = scope.launch {
            while (isActive && !closed.get() && !disconnecting.get()) {
                delay(PING_INTERVAL_MS)
                if (session.isConnected) {
                    // Apenas envia Ping; o Pong é consumido por `startReceivingLoop` evitando contenção no readMutex.
                    runCatching { session.sendPing() }
                }
            }
        }
    }

    private fun startStatsLoop(session: TlsControlSession) {
        statsLoopJob?.cancel()
        statsLoopJob = scope.launch {
            while (isActive && !closed.get()) {
                val decoderStats = videoDecoder.snapshotStats()
                val statusLabel = when (val st = lastStatus) {
                    is StreamSessionStatus.ReconnectingGraceHold ->
                        "GraceHold (${st.attempt}/${st.maxAttempts})"
                    is StreamSessionStatus.ConnectingControl -> "Conectando TLS..."
                    is StreamSessionStatus.Negotiating -> "Negociando..."
                    else -> null
                }
                onStatsUpdated(
                    StreamOverlayStats(
                        renderedFps = decoderStats.renderedFps,
                        decodeLatencyMs = decoderStats.decodeLatencyMs,
                        bitrateKbps = decoderStats.bitrateKbps,
                        codec = if (decoderStats.isRunning) decoderStats.codec else currentCodec,
                        lowLatencyEnabled = decoderStats.lowLatencyEnabled,
                        rttMs = session.rttMs.value?.toFloat(),
                        statusNote = statusLabel,
                    ),
                )
                delay(STATS_UPDATE_MS)
            }
        }
    }

    private fun emitStatus(status: StreamSessionStatus) {
        lastStatus = status
        onStatusChanged(status)
    }

    companion object {
        private const val SESSION_READY_TIMEOUT_MS = 15_000L
        private const val STOP_SESSION_TIMEOUT_MS = 900L
        private const val PING_INTERVAL_MS = 2_000L
        private const val STATS_UPDATE_MS = 500L
        private const val PLI_COOLDOWN_MS = 150L
        private const val TOUCH_QUEUE_CAPACITY = 128
    }
}
