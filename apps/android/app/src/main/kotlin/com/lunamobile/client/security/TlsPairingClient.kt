package com.lunamobile.client.security

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import com.lunamobile.client.protocol.ClientControlMessage
import com.lunamobile.client.protocol.HostControlMessage
import com.lunamobile.client.protocol.LunaControlCodec
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.VmRuntimeState
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.decodeFromString
import java.io.IOException
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.cert.X509Certificate
import java.security.spec.ECGenParameterSpec
import java.util.concurrent.ConcurrentHashMap
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

/**
 * Payload JSON do QR Code emitido por `LunaHostOrchestrator::generate_pairing_challenge`.
 */
@Serializable
data class PairingQrPayload(
    val app: String,
    val version: Int,
    @SerialName("lan_ip") val lanIp: String,
    @SerialName("tailscale_ip") val tailscaleIp: String? = null,
    val port: Int = LunaProtocolConstants.DEFAULT_CONTROL_PORT,
    val pin: String,
)

/**
 * Registro persistente de um host Windows pareado via TOFU + certificado ECDSA P-256.
 */
data class PairedHostRecord(
    val id: String,
    val hostName: String,
    val lanIp: String,
    val tailscaleIp: String? = null,
    val controlPort: Int = LunaProtocolConstants.DEFAULT_CONTROL_PORT,
    val certFingerprintSha256: String,
    val vmState: VmRuntimeState = VmRuntimeState.Stopped,
)

/**
 * Sessão de controle TCP + mTLS 1.3 aberta após pareamento TOFU.
 */
interface ControlChannelSession : AutoCloseable {
    suspend fun send(message: ClientControlMessage)
    suspend fun receive(): HostControlMessage
}

/**
 * Erros específicos do pareamento TOFU e autenticação mTLS 1.3 com o host.
 */
sealed class TlsPairingException(message: String, cause: Throwable? = null) :
    IOException(message, cause) {
    class PairingRejected(val reason: String?) :
        TlsPairingException("pareamento rejeitado pelo host: ${reason ?: "PIN inválido ou expirado"}")

    class MissingHostCertificate :
        TlsPairingException("o host não apresentou certificado X.509 durante o handshake TLS 1.3")

    class UnexpectedProtocolMessage(val received: HostControlMessage) :
        TlsPairingException("mensagem inesperada durante o pareamento: $received")
}

/**
 * Cliente de pareamento TOFU e controle mTLS 1.3 (`AndroidKeyStore` ECDSA P-256 <-> `rustls`).
 *
 * Em dispositivos Android (API 29+), gera e persiste o par ECDSA P-256 (`secp256r1`) no
 * `AndroidKeyStore`. Em ambiente JVM (testes unitários JUnit), utiliza automaticamente um
 * keystore ECDSA P-256 em memória com a mesma semântica de fingerprint SHA-256.
 */
class TlsPairingClient(
    private val keyStoreAlias: String = DEFAULT_KEYSTORE_ALIAS,
    private val connectTimeoutMs: Int = SslSocketControlTransport.DEFAULT_CONNECT_TIMEOUT_MS,
    private val handshakeTimeoutMs: Int = SslSocketControlTransport.DEFAULT_HANDSHAKE_TIMEOUT_MS,
    private val ioDispatcher: CoroutineDispatcher = Dispatchers.IO,
    private val clientKeyStoreOverride: KeyStore? = null,
    private val clientKeyPasswordOverride: CharArray? = null,
) {
    /**
     * Calcula HMAC-SHA256 em hexadecimal do desafio de pareamento usando o PIN de 6 dígitos.
     */
    fun computePinHmacHex(pinCode: String, transcriptBytes: ByteArray): String {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(pinCode.encodeToByteArray(), "HmacSHA256"))
        val digest = mac.doFinal(transcriptBytes)
        return buildString(digest.size * 2) {
            for (b in digest) {
                val hex = (b.toInt() and 0xFF).toString(16)
                if (hex.length == 1) append('0')
                append(hex)
            }
        }
    }

    /**
     * Provisiona (ou recupera) o par ECDSA P-256 no `AndroidKeyStore` (ou fallback JVM em memória)
     * e retorna o fingerprint SHA-256 em hexadecimal minúsculo (64 caracteres) da identidade local.
     */
    fun ensureClientIdentityKeyPair(): String {
        val androidFingerprint = tryEnsureAndroidKeyStoreIdentity()
        if (androidFingerprint != null) {
            return androidFingerprint
        }

        val keyPair = fallbackJvmKeyPairs.computeIfAbsent(keyStoreAlias) {
            generateEcdsaP256JvmKeyPair()
        }
        return CertificateFingerprint.sha256Hex(keyPair.public.encoded)
    }

    /**
     * Executa o pareamento TOFU sobre TLS 1.3 (`tcpNoDelay = true`) com o host Windows,
     * validando o PIN de 6 dígitos via `PairRequest` (`HMAC-SHA256(pin, deviceName)`)
     * e fixando o fingerprint SHA-256 do certificado X.509 do PC.
     */
    suspend fun pairWithHost(
        hostAddress: String,
        port: Int = LunaProtocolConstants.DEFAULT_CONTROL_PORT,
        deviceName: String,
        pinCode: String,
    ): PairedHostRecord {
        val cleanHost = hostAddress.trim()
        require(cleanHost.isNotEmpty()) { "hostAddress não pode ser vazio" }
        require(port in 1..65535) { "porta inválida: $port" }
        require(deviceName.isNotBlank()) { "deviceName não pode ser vazio" }
        require(pinCode.isNotBlank()) { "pinCode não pode ser vazio" }

        ensureClientIdentityKeyPair()
        val keyStore = resolveClientKeyStoreOrNull()
        val keyPassword = if (clientKeyStoreOverride != null) clientKeyPasswordOverride else null

        return withContext(ioDispatcher) {
            val transport = SslSocketControlTransport.connect(
                hostAddress = cleanHost,
                port = port,
                expectedFingerprintSha256 = null, // TOFU na primeira conexão autenticada pelo PIN
                clientKeyStore = keyStore,
                clientKeyPassword = keyPassword,
                connectTimeoutMs = connectTimeoutMs,
                handshakeTimeoutMs = handshakeTimeoutMs,
                readTimeoutMs = PAIRING_RESPONSE_TIMEOUT_MS,
            )

            transport.use { active ->
                val hostFingerprint = active.peerCertFingerprintSha256
                    ?: throw TlsPairingException.MissingHostCertificate()

                val pinHmacHex = computePinHmacHex(pinCode, deviceName.encodeToByteArray())
                val pairRequest = ClientControlMessage.PairRequest(
                    deviceName = deviceName,
                    pinHmacHex = pinHmacHex,
                )
                LunaControlCodec.writeControlFrame(
                    active.outputStream,
                    LunaControlCodec.encodeClientJson(pairRequest),
                )

                val rawResponse = LunaControlCodec.readControlFrameJson(active.inputStream)
                when (val response = LunaControlCodec.decodeHostJson(rawResponse)) {
                    is HostControlMessage.PairResponse -> {
                        if (!response.accepted) {
                            throw TlsPairingException.PairingRejected(response.reason)
                        }
                        val tailscale = cleanHost.takeIf { isTailscaleCgnatIp(it) }
                        PairedHostRecord(
                            id = "host-${hostFingerprint.take(12)}",
                            hostName = cleanHost,
                            lanIp = cleanHost,
                            tailscaleIp = tailscale,
                            controlPort = port,
                            certFingerprintSha256 = hostFingerprint,
                            vmState = VmRuntimeState.Stopped,
                        )
                    }

                    is HostControlMessage.Error -> {
                        throw TlsPairingException.PairingRejected(response.message)
                    }

                    else -> throw TlsPairingException.UnexpectedProtocolMessage(response)
                }
            }
        }
    }

    /**
     * Abre o canal de controle TLS 1.3 autenticado estritamente por pinning SHA-256
     * do certificado do host, pronto para reconexão automática em `GraceHold`.
     */
    suspend fun connectControlChannel(host: PairedHostRecord): ControlChannelSession =
        connectManagedControlSession(host)

    /**
     * Variante tipada de [connectControlChannel] expondo a API completa de [TlsControlSession]
     * (medição de RTT, `StateFlow` de conexão e reconexão automática para `GraceHold`).
     */
    suspend fun connectManagedControlSession(
        host: PairedHostRecord,
        reconnectConfig: GraceHoldReconnectConfig = GraceHoldReconnectConfig(),
    ): TlsControlSession {
        require(CertificateFingerprint.isValidSha256Hex(host.certFingerprintSha256)) {
            "certFingerprintSha256 inválido para pinning do host '${host.hostName}'"
        }
        ensureClientIdentityKeyPair()
        val keyStore = resolveClientKeyStoreOrNull()
        val keyPassword = if (clientKeyStoreOverride != null) clientKeyPasswordOverride else null

        val connector: suspend (PairedHostRecord) -> ControlTransport = { target ->
            connectPinnedWithFallback(
                host = target,
                clientKeyStore = keyStore,
                clientKeyPassword = keyPassword,
            )
        }

        val initialTransport = withContext(ioDispatcher) { connector(host) }
        return TlsControlSession(
            host = host,
            initialTransport = initialTransport,
            connector = connector,
            reconnectConfig = reconnectConfig,
            ioDispatcher = ioDispatcher,
        )
    }

    private fun connectPinnedWithFallback(
        host: PairedHostRecord,
        clientKeyStore: KeyStore?,
        clientKeyPassword: CharArray?,
    ): SslSocketControlTransport {
        val candidates = buildList {
            if (host.lanIp.isNotBlank()) add(host.lanIp.trim())
            val ts = host.tailscaleIp?.trim()
            if (!ts.isNullOrBlank() && ts != host.lanIp.trim()) add(ts)
        }
        require(candidates.isNotEmpty()) { "nenhum endereço configurado para o host '${host.hostName}'" }

        var lastError: Exception? = null
        for (address in candidates) {
            try {
                return SslSocketControlTransport.connect(
                    hostAddress = address,
                    port = host.controlPort,
                    expectedFingerprintSha256 = host.certFingerprintSha256,
                    clientKeyStore = clientKeyStore,
                    clientKeyPassword = clientKeyPassword,
                    connectTimeoutMs = connectTimeoutMs,
                    handshakeTimeoutMs = handshakeTimeoutMs,
                    readTimeoutMs = 0,
                )
            } catch (e: Exception) {
                lastError = e
                // Se o certificado falhou no pinning SHA-256, aborta imediatamente sem tentar outra rota.
                if (isCertificatePinningFailure(e)) {
                    throw e
                }
            }
        }
        throw lastError ?: IOException("falha ao conectar ao host '${host.hostName}'")
    }

    private fun isCertificatePinningFailure(error: Throwable): Boolean {
        var current: Throwable? = error
        while (current != null) {
            if (current is java.security.cert.CertificateException) return true
            current = current.cause
        }
        return false
    }

    private fun tryEnsureAndroidKeyStoreIdentity(): String? {
        return try {
            val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE_PROVIDER)
            keyStore.load(null)
            if (!keyStore.containsAlias(keyStoreAlias)) {
                val generator = KeyPairGenerator.getInstance(
                    KeyProperties.KEY_ALGORITHM_EC,
                    ANDROID_KEYSTORE_PROVIDER,
                )
                val spec = KeyGenParameterSpec.Builder(
                    keyStoreAlias,
                    KeyProperties.PURPOSE_SIGN or KeyProperties.PURPOSE_VERIFY,
                )
                    .setAlgorithmParameterSpec(ECGenParameterSpec(EC_CURVE_NAME))
                    .setDigests(
                        KeyProperties.DIGEST_SHA256,
                        KeyProperties.DIGEST_SHA384,
                        KeyProperties.DIGEST_SHA512,
                    )
                    .build()
                generator.initialize(spec)
                generator.generateKeyPair()
            }
            val cert = keyStore.getCertificate(keyStoreAlias) as? X509Certificate
            if (cert != null) {
                CertificateFingerprint.sha256Hex(cert)
            } else {
                val publicKey = keyStore.getCertificate(keyStoreAlias)?.publicKey
                publicKey?.encoded?.let { CertificateFingerprint.sha256Hex(it) }
            }
        } catch (_: Throwable) {
            // AndroidKeyStore indisponível (ex.: testes unitários JVM); usa fallback ECDSA P-256 em memória.
            null
        }
    }

    private fun resolveClientKeyStoreOrNull(): KeyStore? {
        if (clientKeyStoreOverride != null) return clientKeyStoreOverride
        return try {
            val ks = KeyStore.getInstance(ANDROID_KEYSTORE_PROVIDER)
            ks.load(null)
            if (ks.containsAlias(keyStoreAlias)) ks else null
        } catch (_: Throwable) {
            null
        }
    }

    private fun generateEcdsaP256JvmKeyPair(): KeyPair {
        val generator = KeyPairGenerator.getInstance("EC")
        generator.initialize(ECGenParameterSpec(EC_CURVE_NAME))
        return generator.generateKeyPair()
    }

    companion object {
        const val DEFAULT_KEYSTORE_ALIAS = "lunamobile_client_ecdsa_p256"
        private const val ANDROID_KEYSTORE_PROVIDER = "AndroidKeyStore"
        private const val EC_CURVE_NAME = "secp256r1"
        private const val PAIRING_RESPONSE_TIMEOUT_MS = 10_000

        private val fallbackJvmKeyPairs = ConcurrentHashMap<String, KeyPair>()

        fun parseQrPayload(rawJson: String): PairingQrPayload {
            val payload = LunaControlCodec.json.decodeFromString<PairingQrPayload>(rawJson)
            require(payload.app == "LunaMobile") { "QR Code inválido: app=${payload.app}" }
            require(payload.version == LunaProtocolConstants.PROTOCOL_VERSION) {
                "Versão incompatível de QR Code: ${payload.version}"
            }
            return payload
        }

        internal fun isTailscaleCgnatIp(ip: String): Boolean {
            val parts = ip.split('.')
            if (parts.size != 4) return false
            val octets = parts.map { it.toIntOrNull() ?: return false }
            if (octets.any { it !in 0..255 }) return false
            // Faixa CGNAT 100.64.0.0/10 usada pelo Tailscale (100.64.0.0 - 100.127.255.255)
            return octets[0] == 100 && octets[1] in 64..127
        }
    }
}
