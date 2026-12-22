package com.lunamobile.client.security

import com.lunamobile.client.protocol.ClientCapabilities
import com.lunamobile.client.protocol.ClientControlMessage
import com.lunamobile.client.protocol.HostControlMessage
import com.lunamobile.client.protocol.LunaControlCodec
import com.lunamobile.client.protocol.StreamRequestConfig
import com.lunamobile.client.protocol.VmRuntimeState
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.InetSocketAddress
import java.security.KeyStore
import java.security.MessageDigest
import java.security.SecureRandom
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.concurrent.atomic.AtomicBoolean
import javax.net.ssl.KeyManager
import javax.net.ssl.KeyManagerFactory
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLSocket
import javax.net.ssl.TrustManager
import javax.net.ssl.X509TrustManager
import kotlin.math.min
import kotlin.math.roundToLong

/**
 * Utilitários de cálculo e comparação em tempo constante de fingerprints SHA-256 de certificados X.509.
 */
object CertificateFingerprint {
    const val SHA256_HEX_LENGTH: Int = 64

    fun sha256Hex(certificate: X509Certificate): String = sha256Hex(certificate.encoded)

    fun sha256Hex(bytes: ByteArray): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
        return buildString(digest.size * 2) {
            for (b in digest) {
                val hex = (b.toInt() and 0xFF).toString(16)
                if (hex.length == 1) append('0')
                append(hex)
            }
        }
    }

    fun normalize(fingerprint: String): String =
        fingerprint.trim()
            .replace(":", "")
            .replace("-", "")
            .replace(" ", "")
            .lowercase()

    fun isValidSha256Hex(fingerprint: String): Boolean {
        val normalized = normalize(fingerprint)
        if (normalized.length != SHA256_HEX_LENGTH) return false
        return normalized.all { ch -> ch in '0'..'9' || ch in 'a'..'f' }
    }

    fun constantTimeEquals(first: String, second: String): Boolean {
        val a = normalize(first).encodeToByteArray()
        val b = normalize(second).encodeToByteArray()
        return MessageDigest.isEqual(a, b)
    }
}

/**
 * `X509TrustManager` com suporte a pareamento TOFU (Trust-On-First-Use) e validação
 * estrita por pinning de fingerprint SHA-256 nas reconexões subsequentes.
 */
class TofuPinningTrustManager(
    expectedFingerprintSha256: String? = null,
) : X509TrustManager {
    private val pinnedFingerprint: String? = expectedFingerprintSha256?.let { raw ->
        val normalized = CertificateFingerprint.normalize(raw)
        require(CertificateFingerprint.isValidSha256Hex(normalized)) {
            "fingerprint SHA-256 inválido para pinning: '$raw'"
        }
        normalized
    }

    @Volatile
    var observedFingerprintSha256: String? = null
        private set

    @Volatile
    var observedCertificate: X509Certificate? = null
        private set

    val isTofuMode: Boolean
        get() = pinnedFingerprint == null

    override fun checkClientTrusted(chain: Array<out X509Certificate>?, authType: String?) {
        throw CertificateException("TofuPinningTrustManager é exclusivo para validação de servidor no cliente")
    }

    override fun checkServerTrusted(chain: Array<out X509Certificate>?, authType: String?) {
        if (chain.isNullOrEmpty()) {
            throw CertificateException("cadeia de certificados do host está vazia")
        }
        val leaf = chain[0]
        val fingerprint = CertificateFingerprint.sha256Hex(leaf)
        observedCertificate = leaf
        observedFingerprintSha256 = fingerprint

        val expected = pinnedFingerprint ?: return // Modo TOFU: captura e confia na primeira conexão (validada pelo PIN)
        if (!CertificateFingerprint.constantTimeEquals(expected, fingerprint)) {
            throw CertificateException(
                "pinning SHA-256 rejeitado: esperado=${expected.take(16)}..., recebido=${fingerprint.take(16)}...",
            )
        }
    }

    override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
}

/**
 * Estado do ciclo de vida do canal de controle TLS 1.3.
 */
sealed class ControlConnectionState {
    data object Disconnected : ControlConnectionState()
    data object Connecting : ControlConnectionState()
    data class Connected(
        val peerAddress: String,
        val peerPort: Int,
        val negotiatedProtocol: String,
    ) : ControlConnectionState()

    data class ReconnectingGraceHold(
        val attempt: Int,
        val maxAttempts: Int,
        val nextDelayMs: Long,
        val lastError: String? = null,
    ) : ControlConnectionState()

    data object Closed : ControlConnectionState()
}

/**
 * Política de reconexão automática quando a sessão cai e o host mantém a VM em `GraceHold`.
 */
data class GraceHoldReconnectConfig(
    val enabled: Boolean = true,
    val maxAttempts: Int = 8,
    val initialDelayMs: Long = 500L,
    val maxDelayMs: Long = 5_000L,
    val backoffMultiplier: Double = 1.6,
    val autoResumeSession: Boolean = true,
) {
    init {
        require(maxAttempts >= 0) { "maxAttempts deve ser >= 0" }
        require(initialDelayMs >= 0L) { "initialDelayMs deve ser >= 0" }
        require(maxDelayMs >= initialDelayMs) { "maxDelayMs deve ser >= initialDelayMs" }
        require(backoffMultiplier >= 1.0) { "backoffMultiplier deve ser >= 1.0" }
    }

    fun delayForAttemptMs(attempt: Int): Long {
        if (attempt <= 1 || initialDelayMs == 0L) return initialDelayMs
        var current = initialDelayMs.toDouble()
        repeat(attempt - 1) {
            current = min(current * backoffMultiplier, maxDelayMs.toDouble())
        }
        return current.roundToLong().coerceAtMost(maxDelayMs)
    }
}

/**
 * Abstração de transporte conectado (normalmente [SslSocketControlTransport] sobre `SSLSocket` TLS 1.3),
 * facilitando injeção determinística em testes unitários.
 */
interface ControlTransport : AutoCloseable {
    val inputStream: InputStream
    val outputStream: OutputStream
    val peerAddress: String
    val peerPort: Int
    val negotiatedProtocol: String
    val peerCertFingerprintSha256: String?
    val isOpen: Boolean
}

/**
 * Implementação real baseada em `SSLSocket` TLS 1.3 com `tcpNoDelay = true`.
 */
class SslSocketControlTransport(
    private val socket: SSLSocket,
    override val peerAddress: String,
    override val peerPort: Int,
    override val peerCertFingerprintSha256: String?,
) : ControlTransport {
    override val inputStream: InputStream
        get() = socket.inputStream

    override val outputStream: OutputStream
        get() = socket.outputStream

    override val negotiatedProtocol: String
        get() = socket.session?.protocol ?: TLS_1_3

    override val isOpen: Boolean
        get() = !socket.isClosed && socket.isConnected

    override fun close() {
        runCatching { socket.close() }
    }

    companion object {
        const val TLS_1_3: String = "TLSv1.3"
        const val DEFAULT_CONNECT_TIMEOUT_MS: Int = 5_000
        const val DEFAULT_HANDSHAKE_TIMEOUT_MS: Int = 5_000

        /**
         * Abre uma conexão `SSLSocket` estritamente em TLS 1.3 com `tcpNoDelay = true`
         * e realiza o handshake completo antes de retornar.
         */
        fun connect(
            hostAddress: String,
            port: Int,
            expectedFingerprintSha256: String?,
            clientKeyStore: KeyStore? = null,
            clientKeyPassword: CharArray? = null,
            connectTimeoutMs: Int = DEFAULT_CONNECT_TIMEOUT_MS,
            handshakeTimeoutMs: Int = DEFAULT_HANDSHAKE_TIMEOUT_MS,
            readTimeoutMs: Int = 0,
        ): SslSocketControlTransport {
            val trustManager = TofuPinningTrustManager(expectedFingerprintSha256)
            val keyManagers = buildKeyManagers(clientKeyStore, clientKeyPassword)
            val sslContext = createTls13Context(keyManagers, arrayOf(trustManager))

            val rawSocket = sslContext.socketFactory.createSocket() as SSLSocket
            try {
                rawSocket.tcpNoDelay = true
                runCatching { rawSocket.keepAlive = true }
                configureTls13Protocol(rawSocket)
                rawSocket.connect(InetSocketAddress(hostAddress, port), connectTimeoutMs)
                rawSocket.soTimeout = handshakeTimeoutMs
                rawSocket.startHandshake()
                rawSocket.soTimeout = readTimeoutMs

                return SslSocketControlTransport(
                    socket = rawSocket,
                    peerAddress = hostAddress,
                    peerPort = port,
                    peerCertFingerprintSha256 = trustManager.observedFingerprintSha256,
                )
            } catch (e: Exception) {
                runCatching { rawSocket.close() }
                throw e
            }
        }

        internal fun createTls13Context(
            keyManagers: Array<KeyManager>?,
            trustManagers: Array<TrustManager>,
        ): SSLContext {
            val ctx = try {
                SSLContext.getInstance(TLS_1_3)
            } catch (_: Exception) {
                SSLContext.getInstance("TLS")
            }
            ctx.init(keyManagers, trustManagers, SecureRandom())
            return ctx
        }

        internal fun configureTls13Protocol(socket: SSLSocket) {
            val supported = socket.supportedProtocols
            check(supported.contains(TLS_1_3)) {
                "provedor SSL não suporta $TLS_1_3 (suportados=${supported.joinToString()})"
            }
            socket.enabledProtocols = arrayOf(TLS_1_3)
        }

        private fun buildKeyManagers(
            keyStore: KeyStore?,
            password: CharArray?,
        ): Array<KeyManager>? {
            if (keyStore == null) return null
            val kmf = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm())
            kmf.init(keyStore, password)
            return kmf.keyManagers
        }
    }
}

/**
 * Sessão de controle TLS 1.3 assíncrona sobre [LunaControlCodec] com suporte a todas as
 * mensagens do protocolo (`PairRequest`, `Hello`, `StartSession`, `ReconfigureStream`,
 * `RequestKeyframe`, `AndroidNavKey`, `StopSession`, `Ping`/`Pong` com RTT em ms)
 * e reconexão automática para o estado `GraceHold`.
 */
class TlsControlSession(
    val host: PairedHostRecord,
    initialTransport: ControlTransport? = null,
    private val connector: suspend (PairedHostRecord) -> ControlTransport,
    private val reconnectConfig: GraceHoldReconnectConfig = GraceHoldReconnectConfig(),
    private val ioDispatcher: CoroutineDispatcher = Dispatchers.IO,
    private val clockMicros: () -> Long = { System.nanoTime() / 1_000L },
) : ControlChannelSession {
    private val writeMutex = Mutex()
    private val readMutex = Mutex()
    private val reconnectMutex = Mutex()
    private val closed = AtomicBoolean(false)
    private val clientRequestedStop = AtomicBoolean(false)

    @Volatile
    private var transport: ControlTransport? = initialTransport

    @Volatile
    private var lastCapabilities: ClientCapabilities? = null

    @Volatile
    private var lastStreamConfig: StreamRequestConfig? = null

    @Volatile
    private var eventLoopJob: Job? = null

    private val _connectionState = MutableStateFlow<ControlConnectionState>(
        if (initialTransport != null && initialTransport.isOpen) {
            ControlConnectionState.Connected(
                peerAddress = initialTransport.peerAddress,
                peerPort = initialTransport.peerPort,
                negotiatedProtocol = initialTransport.negotiatedProtocol,
            )
        } else {
            ControlConnectionState.Disconnected
        },
    )
    val connectionState: StateFlow<ControlConnectionState> = _connectionState.asStateFlow()

    private val _vmState = MutableStateFlow(host.vmState)
    val vmState: StateFlow<VmRuntimeState> = _vmState.asStateFlow()

    private val _rttMs = MutableStateFlow<Double?>(null)
    val rttMs: StateFlow<Double?> = _rttMs.asStateFlow()

    val isConnected: Boolean
        get() = !closed.get() && transport?.isOpen == true

    /**
     * Abre a conexão TLS 1.3 caso a sessão ainda não esteja conectada.
     */
    suspend fun connect() {
        check(!closed.get()) { "TlsControlSession já foi encerrada" }
        if (transport?.isOpen == true) return

        reconnectMutex.withLock {
            if (transport?.isOpen == true) return
            _connectionState.value = ControlConnectionState.Connecting
            val opened = withContext(ioDispatcher) { connector(host) }
            transport = opened
            _connectionState.value = ControlConnectionState.Connected(
                peerAddress = opened.peerAddress,
                peerPort = opened.peerPort,
                negotiatedProtocol = opened.negotiatedProtocol,
            )
        }
    }

    override suspend fun send(message: ClientControlMessage) {
        check(!closed.get()) { "TlsControlSession já foi encerrada" }
        when (message) {
            is ClientControlMessage.Hello -> lastCapabilities = message.capabilities
            is ClientControlMessage.StartSession -> lastStreamConfig = message.config
            is ClientControlMessage.StopSession -> {
                if (message.shutdownVm) {
                    clientRequestedStop.set(true)
                }
            }

            else -> Unit
        }

        val activeTransport = transport ?: throw IOException("canal de controle TLS não conectado")
        val jsonPayload = LunaControlCodec.encodeClientJson(message)
        writeMutex.withLock {
            withContext(ioDispatcher) {
                LunaControlCodec.writeControlFrame(activeTransport.outputStream, jsonPayload)
            }
        }
    }

    override suspend fun receive(): HostControlMessage {
        check(!closed.get()) { "TlsControlSession já foi encerrada" }
        val activeTransport = transport ?: throw IOException("canal de controle TLS não conectado")
        val message = readMutex.withLock {
            withContext(ioDispatcher) {
                val rawJson = LunaControlCodec.readControlFrameJson(activeTransport.inputStream)
                LunaControlCodec.decodeHostJson(rawJson)
            }
        }
        processIncomingMetadata(message)
        return message
    }

    suspend fun sendPairRequest(deviceName: String, pinHmacHex: String) {
        send(ClientControlMessage.PairRequest(deviceName = deviceName, pinHmacHex = pinHmacHex))
    }

    suspend fun sendHello(capabilities: ClientCapabilities) {
        send(ClientControlMessage.Hello(capabilities = capabilities))
    }

    suspend fun sendStartSession(config: StreamRequestConfig) {
        send(ClientControlMessage.StartSession(config = config))
    }

    suspend fun sendReconfigureStream(bitrateKbps: Int, targetFps: Int) {
        send(ClientControlMessage.ReconfigureStream(bitrateKbps = bitrateKbps, targetFps = targetFps))
    }

    suspend fun sendRequestKeyframe() {
        send(ClientControlMessage.RequestKeyframe)
    }

    suspend fun sendAndroidNavKey(keycode: Int) {
        send(ClientControlMessage.AndroidNavKey(keycode = keycode))
    }

    suspend fun sendStopSession(shutdownVm: Boolean) {
        send(ClientControlMessage.StopSession(shutdownVm = shutdownVm))
    }

    suspend fun sendPing(clientTsUs: Long = clockMicros()): Long {
        send(ClientControlMessage.Ping(clientTsUs = clientTsUs))
        return clientTsUs
    }

    /**
     * Envia `Ping` e aguarda o `Pong` correspondente, calculando o RTT em milissegundos.
     * Mensagens intermediárias recebidas antes do `Pong` são encaminhadas para [onOtherMessage].
     */
    suspend fun measureRttMs(
        timeoutMs: Long = DEFAULT_PING_TIMEOUT_MS,
        onOtherMessage: (suspend (HostControlMessage) -> Unit)? = null,
    ): Double {
        val sentTsUs = sendPing()
        return withTimeout(timeoutMs) {
            while (true) {
                val msg = receive()
                if (msg is HostControlMessage.Pong && msg.clientTsUs == sentTsUs) {
                    val elapsedUs = (clockMicros() - msg.clientTsUs).coerceAtLeast(0L)
                    val measuredMs = elapsedUs / 1_000.0
                    _rttMs.value = measuredMs
                    return@withTimeout measuredMs
                }
                onOtherMessage?.invoke(msg)
            }
            @Suppress("UNREACHABLE_CODE")
            0.0
        }
    }

    /**
     * Executa loop assíncrono de leitura contínua com reconexão automática para o estado `GraceHold`
     * caso o link Wi-Fi / Tailscale sofra queda inesperada.
     */
    fun startReceivingLoop(
        scope: CoroutineScope,
        onMessage: suspend (HostControlMessage) -> Unit,
        onReconnected: (suspend (TlsControlSession) -> Unit)? = null,
        onPermanentDisconnect: (suspend (Throwable) -> Unit)? = null,
    ): Job {
        val job = scope.launch(ioDispatcher) {
            while (currentCoroutineContext().isActive && !closed.get()) {
                try {
                    if (transport == null || transport?.isOpen != true) {
                        connect()
                    }
                    val message = receive()
                    onMessage(message)
                } catch (e: Exception) {
                    if (closed.get() || clientRequestedStop.get() || !currentCoroutineContext().isActive) {
                        break
                    }
                    closeCurrentTransportQuietly()
                    val recovered = if (reconnectConfig.enabled) {
                        reconnectForGraceHold(onReconnected = onReconnected)
                    } else {
                        false
                    }
                    if (!recovered) {
                        _connectionState.value = ControlConnectionState.Disconnected
                        onPermanentDisconnect?.invoke(e)
                        break
                    }
                }
            }
        }
        eventLoopJob = job
        return job
    }

    /**
     * Tenta reconectar ao host mantendo pinning estrito SHA-256 enquanto a VM está em `GraceHold`.
     * Se [GraceHoldReconnectConfig.autoResumeSession] estiver ativo, reenvia `Hello`, `StartSession`
     * e `RequestKeyframe` automaticamente ao retomar o canal.
     */
    suspend fun reconnectForGraceHold(
        onReconnected: (suspend (TlsControlSession) -> Unit)? = null,
    ): Boolean = reconnectMutex.withLock {
        if (closed.get() || clientRequestedStop.get() || !reconnectConfig.enabled) {
            return@withLock false
        }

        _vmState.value = VmRuntimeState.GraceHold
        var lastError: String? = null

        for (attempt in 1..reconnectConfig.maxAttempts) {
            if (closed.get() || clientRequestedStop.get()) return@withLock false
            val waitMs = reconnectConfig.delayForAttemptMs(attempt)
            _connectionState.value = ControlConnectionState.ReconnectingGraceHold(
                attempt = attempt,
                maxAttempts = reconnectConfig.maxAttempts,
                nextDelayMs = waitMs,
                lastError = lastError,
            )
            if (waitMs > 0L) {
                delay(waitMs)
            }
            if (closed.get() || clientRequestedStop.get()) return@withLock false

            try {
                closeCurrentTransportQuietly()
                val reopened = withContext(ioDispatcher) { connector(host) }
                transport = reopened
                _connectionState.value = ControlConnectionState.Connected(
                    peerAddress = reopened.peerAddress,
                    peerPort = reopened.peerPort,
                    negotiatedProtocol = reopened.negotiatedProtocol,
                )

                if (reconnectConfig.autoResumeSession) {
                    lastCapabilities?.let { caps ->
                        sendInternalDirect(reopened, ClientControlMessage.Hello(caps))
                    }
                    lastStreamConfig?.let { cfg ->
                        sendInternalDirect(reopened, ClientControlMessage.StartSession(cfg))
                        sendInternalDirect(reopened, ClientControlMessage.RequestKeyframe)
                    }
                }

                onReconnected?.invoke(this)
                return@withLock true
            } catch (e: Exception) {
                lastError = e.message ?: e::class.java.simpleName
            }
        }

        _connectionState.value = ControlConnectionState.Disconnected
        false
    }

    private suspend fun sendInternalDirect(
        activeTransport: ControlTransport,
        message: ClientControlMessage,
    ) {
        val jsonPayload = LunaControlCodec.encodeClientJson(message)
        writeMutex.withLock {
            withContext(ioDispatcher) {
                LunaControlCodec.writeControlFrame(activeTransport.outputStream, jsonPayload)
            }
        }
    }

    private fun processIncomingMetadata(message: HostControlMessage) {
        when (message) {
            is HostControlMessage.HostInfo -> {
                _vmState.value = message.vmState
            }

            is HostControlMessage.Telemetry -> {
                _vmState.value = message.vmState
            }

            is HostControlMessage.SessionReady -> {
                _vmState.value = VmRuntimeState.Streaming
            }

            is HostControlMessage.Pong -> {
                val elapsedUs = (clockMicros() - message.clientTsUs).coerceAtLeast(0L)
                _rttMs.value = elapsedUs / 1_000.0
            }

            else -> Unit
        }
    }

    private fun closeCurrentTransportQuietly() {
        val current = transport
        transport = null
        runCatching { current?.close() }
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        clientRequestedStop.set(true)
        eventLoopJob?.cancel()
        eventLoopJob = null
        closeCurrentTransportQuietly()
        _connectionState.value = ControlConnectionState.Closed
    }

    companion object {
        const val DEFAULT_PING_TIMEOUT_MS: Long = 2_000L
    }
}
