package com.lunamobile.client.discovery

import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.VmRuntimeState
import kotlinx.serialization.Serializable

/**
 * Rota de rede ativa detectada pela sonda de conectividade TCP.
 */
enum class ActiveRoute(
    val fullLabel: String,
    val badgeLabel: String,
) {
    Lan(fullLabel = "Wi-Fi Local (LAN)", badgeLabel = "LAN"),
    Tailscale(fullLabel = "Tailscale Remoto (4G/5G)", badgeLabel = "Tailscale"),
    Offline(fullLabel = "Inacessível", badgeLabel = "Offline"),
}

/**
 * Utilitário puro para classificação de endereços IPv4 LAN vs. Tailscale CGNAT (`100.64.0.0/10`).
 */
object NetworkAddressClassifier {
    private val HOSTNAME_REGEX = Regex("^[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*$")

    /**
     * Retorna `true` se o endereço estiver na faixa CGNAT usada pelo Tailscale (`100.64.0.0/10`).
     */
    fun isTailscaleIp(address: String): Boolean {
        val octets = parseIpv4Octets(normalizeAddress(address)) ?: return false
        return octets[0] == 100 && octets[1] in 64..127
    }

    /**
     * Retorna `true` se o endereço for um IPv4 privado/link-local ou loopback.
     */
    fun isPrivateLanIp(address: String): Boolean {
        val octets = parseIpv4Octets(normalizeAddress(address)) ?: return false
        return when (octets[0]) {
            10 -> true
            127 -> true
            169 -> octets[1] == 254
            172 -> octets[1] in 16..31
            192 -> octets[1] == 168
            else -> false
        }
    }

    /**
     * Classifica o tipo de rota provável de um endereço IP/hostname.
     */
    fun classifyAddress(address: String): ActiveRoute {
        val normalized = normalizeAddress(address)
        if (normalized.isEmpty()) return ActiveRoute.Offline
        return if (isTailscaleIp(normalized)) ActiveRoute.Tailscale else ActiveRoute.Lan
    }

    /**
     * Valida se o texto informado é um endereço IPv4 válido ou hostname RFC.
     */
    fun isValidHostInput(raw: String): Boolean {
        val normalized = normalizeAddress(raw)
        if (normalized.isEmpty()) return false
        if (parseIpv4Octets(normalized) != null) return true
        // Não aceita string só de dígitos/pontos como hostname inválido (ex: 999.999.1.1)
        if (normalized.all { it.isDigit() || it == '.' }) return false
        return HOSTNAME_REGEX.matches(normalized)
    }

    /**
     * Remove espaços, esquemas `http(s)://` e barras finais acidentais.
     */
    fun normalizeAddress(raw: String): String = raw
        .trim()
        .removePrefix("https://")
        .removePrefix("http://")
        .substringBefore('/')
        .trim()

    /**
     * Resolve par `(lanAddress, tailscaleAddress)` promovendo automaticamente IPs `100.64.0.0/10`
     * digitados no campo principal para o campo Tailscale.
     */
    fun resolveEndpoints(
        primaryInput: String,
        tailscaleInput: String?,
    ): Pair<String, String?> {
        val primary = normalizeAddress(primaryInput)
        val secondary = tailscaleInput?.let(::normalizeAddress)?.takeIf { it.isNotEmpty() }

        return when {
            primary.isNotEmpty() && isTailscaleIp(primary) -> {
                val lan = if (secondary != null && !isTailscaleIp(secondary)) secondary else ""
                lan to primary
            }
            secondary != null && isTailscaleIp(secondary) -> {
                primary to secondary
            }
            secondary != null && primary.isEmpty() -> {
                secondary to null
            }
            else -> {
                primary to secondary
            }
        }
    }

    private fun parseIpv4Octets(address: String): IntArray? {
        val parts = address.split('.')
        if (parts.size != 4) return null
        val octets = IntArray(4)
        for (i in 0 until 4) {
            val part = parts[i]
            if (part.isEmpty() || part.length > 3 || !part.all { it.isDigit() }) return null
            val value = part.toIntOrNull() ?: return null
            if (value !in 0..255) return null
            octets[i] = value
        }
        return octets
    }
}

/**
 * Atalho de aplicativo ou jogo instalado dentro do container Android do host.
 */
@Serializable
data class InstalledGameEntry(
    val packageName: String,
    val displayName: String,
    val category: String = "App",
    val accentColorHex: Long = 0xFF7C8CFF,
)

/**
 * Host Windows persistido localmente pelo usuário (pareado ou descoberto).
 */
@Serializable
data class SavedHost(
    val id: String,
    val name: String,
    val lanAddress: String,
    val tailscaleAddress: String? = null,
    val controlPort: Int = LunaProtocolConstants.DEFAULT_CONTROL_PORT,
    val mediaUdpPort: Int = LunaProtocolConstants.DEFAULT_MEDIA_UDP_PORT,
    val gpuName: String = "GPU D3D11 Auto",
    val certFingerprintSha256: String = "",
    val pairingPinHmacHex: String = "",
    val isPaired: Boolean = false,
    val vmState: VmRuntimeState = VmRuntimeState.Stopped,
    val installedGames: List<InstalledGameEntry> = emptyList(),
    val lastSeenEpochMs: Long = 0L,
) {
    /**
     * Melhor endereço fallback quando ainda não houve resultado de sonda.
     */
    fun preferredFallbackAddress(): String =
        lanAddress.takeIf { it.isNotBlank() }
            ?: tailscaleAddress?.takeIf { it.isNotBlank() }
            .orEmpty()
}

/**
 * Resultado transitório da sonda TCP/latência de um host.
 */
data class HostConnectivityStatus(
    val activeRoute: ActiveRoute = ActiveRoute.Offline,
    val activeAddress: String = "",
    val latencyMs: Int? = null,
    val lanLatencyMs: Int? = null,
    val tailscaleLatencyMs: Int? = null,
    val isProbing: Boolean = false,
    val lastCheckedEpochMs: Long = 0L,
)

/**
 * Perfil rápido de streaming exibido nas configurações.
 */
@Serializable
enum class StreamProfile(val title: String, val subtitle: String) {
    LanMaxQuality(
        title = "LAN Qualidade Máxima",
        subtitle = "Resolução nativa, alto FPS e bitrate elevado no Wi-Fi 5/6",
    ),
    CellularTailscaleHevc(
        title = "4G/5G Econômico (Tailscale HEVC)",
        subtitle = "HD+ 60 FPS, bitrate enxuto e compressão H.265 para dados móveis",
    ),
}

/**
 * Preset de resolução de vídeo enviado ao host.
 */
@Serializable
enum class ResolutionOption(val label: String) {
    Native("Nativa do Aparelho"),
    FhdPlus("FHD+ (2340×1080)"),
    HdPlus("HD+ (1560×720)"),
}

/**
 * Preferência de codec de vídeo nas configurações do cliente.
 */
@Serializable
enum class CodecPreference(val label: String) {
    Auto("Automático"),
    Hevc("HEVC / H.265"),
    H264("H.264"),
}

/**
 * Preferências de streaming persistidas em `SharedPreferences`.
 */
@Serializable
data class StreamPreferences(
    val profile: StreamProfile = StreamProfile.LanMaxQuality,
    val resolution: ResolutionOption = ResolutionOption.Native,
    val targetFps: Int = 60,
    val bitrateMbps: Int = 24,
    val codecPreference: CodecPreference = CodecPreference.Auto,
    val muteHostSpeakers: Boolean = true,
    val showLatencyStats: Boolean = true,
) {
    companion object {
        const val MIN_BITRATE_MBPS = 3
        const val MAX_BITRATE_MBPS = 40
    }
}
