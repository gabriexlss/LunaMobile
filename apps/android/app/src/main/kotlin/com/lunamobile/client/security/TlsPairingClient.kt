package com.lunamobile.client.security

import com.lunamobile.client.protocol.ClientControlMessage
import com.lunamobile.client.protocol.HostControlMessage
import com.lunamobile.client.protocol.LunaControlCodec
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.VmRuntimeState
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.decodeFromString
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
 * Esqueleto tipado do cliente de pareamento mTLS 1.3 (`AndroidKeyStore` ECDSA P-256 <-> `rustls`).
 * Implementação completa de TLS/pinning será concluída por `@lead-android-net` na Onda 1.
 */
class TlsPairingClient(
    private val keyStoreAlias: String = DEFAULT_KEYSTORE_ALIAS,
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
     * Provisiona (ou recupera) o par ECDSA P-256 no `AndroidKeyStore`.
     * Pendente de implementação completa na Onda 1 (`@lead-android-net`).
     */
    fun ensureClientIdentityKeyPair(): String {
        throw UnsupportedOperationException(
            "Implementação de chave ECDSA P-256 no AndroidKeyStore ($keyStoreAlias) pendente na Onda 1",
        )
    }

    /**
     * Executa o pareamento TOFU com o host Windows validando o PIN de 6 dígitos.
     */
    suspend fun pairWithHost(
        hostAddress: String,
        port: Int = LunaProtocolConstants.DEFAULT_CONTROL_PORT,
        deviceName: String,
        pinCode: String,
    ): PairedHostRecord {
        throw UnsupportedOperationException(
            "Handshake TOFU mTLS 1.3 com $hostAddress:$port ($deviceName) pendente na Onda 1",
        )
    }

    /**
     * Abre o canal de controle mTLS 1.3 autenticado por pinning SHA-256 do certificado do host.
     */
    suspend fun connectControlChannel(host: PairedHostRecord): ControlChannelSession {
        throw UnsupportedOperationException(
            "Conexão mTLS 1.3 para ${host.hostName} pendente na Onda 1",
        )
    }

    companion object {
        const val DEFAULT_KEYSTORE_ALIAS = "lunamobile_client_ecdsa_p256"

        fun parseQrPayload(rawJson: String): PairingQrPayload {
            val payload = LunaControlCodec.json.decodeFromString<PairingQrPayload>(rawJson)
            require(payload.app == "LunaMobile") { "QR Code inválido: app=${payload.app}" }
            require(payload.version == LunaProtocolConstants.PROTOCOL_VERSION) {
                "Versão incompatível de QR Code: ${payload.version}"
            }
            return payload
        }
    }
}
