package com.lunamobile.client.ui.components

import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.lunamobile.client.discovery.InstalledGameEntry
import com.lunamobile.client.discovery.NetworkAddressClassifier
import com.lunamobile.client.discovery.SavedHost
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.VmRuntimeState
import com.lunamobile.client.security.PairedHostRecord
import com.lunamobile.client.security.PairingQrPayload
import com.lunamobile.client.security.TlsPairingClient
import com.lunamobile.client.security.TlsPairingException
import com.lunamobile.client.ui.theme.LunaColors
import kotlinx.coroutines.launch
import java.io.IOException
import java.util.UUID

private enum class PairingMode(val label: String) {
    Pin("PIN 6 Dígitos"),
    QrJson("Colar QR JSON"),
}

private data class PairingAttempt(
    val hostId: String?,
    val hostName: String,
    val lanAddress: String,
    val tailscaleAddress: String?,
    val port: Int,
    val pinCode: String,
    val existingHost: SavedHost?,
)

/**
 * Modal de pareamento e edição de host suportando PIN de 6 dígitos ou payload JSON do QR Code.
 * Executa o handshake real TLS 1.3 TOFU via `TlsPairingClient.pairWithHost` (com fallback
 * automático LAN -> Tailscale) e salva o fingerprint SHA-256 real do certificado do PC.
 */
@Composable
fun PairingDialog(
    initialHost: SavedHost? = null,
    prefillName: String = "",
    prefillLanIp: String = "",
    prefillTailscaleIp: String = "",
    prefillPort: Int = LunaProtocolConstants.DEFAULT_CONTROL_PORT,
    onDismiss: () -> Unit,
    onSavePairedHost: (SavedHost) -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val pairingClient = remember { TlsPairingClient() }

    var mode by remember { mutableStateOf(PairingMode.Pin) }
    var hostName by remember { mutableStateOf(initialHost?.name ?: prefillName) }
    var lanIp by remember { mutableStateOf(initialHost?.lanAddress ?: prefillLanIp) }
    var tailscaleIp by remember {
        mutableStateOf(initialHost?.tailscaleAddress ?: prefillTailscaleIp)
    }
    var portText by remember {
        mutableStateOf((initialHost?.controlPort ?: prefillPort).toString())
    }
    var pinCode by remember { mutableStateOf("") }
    var rawQrJson by remember { mutableStateOf("") }
    var errorMessage by remember { mutableStateOf<String?>(null) }
    var isPairing by remember { mutableStateOf(false) }

    val parsedQrResult: Result<PairingQrPayload>? = remember(rawQrJson) {
        if (rawQrJson.isBlank()) null
        else runCatching { TlsPairingClient.parseQrPayload(rawQrJson.trim()) }
    }
    val parsedQr = parsedQrResult?.getOrNull()

    val isTailscaleAutoDetected = remember(lanIp) {
        NetworkAddressClassifier.isTailscaleIp(lanIp)
    }
    val isTailscaleSecondaryValid = remember(tailscaleIp) {
        tailscaleIp.isBlank() || NetworkAddressClassifier.isTailscaleIp(tailscaleIp)
    }

    val deviceModelLabel = remember {
        listOfNotNull(
            Build.MANUFACTURER?.takeIf { it.isNotBlank() },
            Build.MODEL?.takeIf { it.isNotBlank() },
        ).joinToString(" ").ifBlank { "Android Client" }
    }

    AlertDialog(
        onDismissRequest = { if (!isPairing) onDismiss() },
        containerColor = LunaColors.Surface,
        title = {
            Text(
                text = if (initialHost == null) "Parear PC LunaMobile" else "Editar / Reparear Host",
                fontWeight = FontWeight.Bold,
                color = LunaColors.TextPrimary,
            )
        },
        text = {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    PairingMode.entries.forEach { option ->
                        FilterChip(
                            selected = mode == option,
                            enabled = !isPairing,
                            onClick = {
                                mode = option
                                errorMessage = null
                            },
                            label = { Text(option.label) },
                        )
                    }
                }

                when (mode) {
                    PairingMode.Pin -> {
                        OutlinedTextField(
                            value = hostName,
                            onValueChange = { hostName = it },
                            label = { Text("Nome do PC") },
                            placeholder = { Text("Ex.: PC Gamer Quarto") },
                            singleLine = true,
                            enabled = !isPairing,
                            modifier = Modifier.fillMaxWidth(),
                        )
                        OutlinedTextField(
                            value = lanIp,
                            onValueChange = {
                                lanIp = it
                                errorMessage = null
                            },
                            label = { Text("IP LAN (ou Tailscale 100.x.y.z)") },
                            placeholder = { Text("192.168.1.100") },
                            singleLine = true,
                            enabled = !isPairing,
                            modifier = Modifier.fillMaxWidth(),
                        )
                        if (isTailscaleAutoDetected) {
                            Text(
                                text = "IP Tailscale (100.64.0.0/10) detectado automaticamente!",
                                style = MaterialTheme.typography.labelSmall,
                                color = LunaColors.TailscaleViolet,
                            )
                        }
                        OutlinedTextField(
                            value = tailscaleIp,
                            onValueChange = {
                                tailscaleIp = it
                                errorMessage = null
                            },
                            label = { Text("IP Tailscale (opcional)") },
                            placeholder = { Text("100.x.y.z") },
                            singleLine = true,
                            enabled = !isPairing,
                            isError = !isTailscaleSecondaryValid,
                            supportingText = if (!isTailscaleSecondaryValid) {
                                { Text("Use um IP na faixa CGNAT 100.64.0.0 – 100.127.255.255") }
                            } else {
                                null
                            },
                            modifier = Modifier.fillMaxWidth(),
                        )
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            OutlinedTextField(
                                value = portText,
                                onValueChange = { next ->
                                    portText = next.filter { it.isDigit() }.take(5)
                                },
                                label = { Text("Porta") },
                                singleLine = true,
                                enabled = !isPairing,
                                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                                modifier = Modifier.weight(0.42f),
                            )
                            OutlinedTextField(
                                value = pinCode,
                                onValueChange = { next ->
                                    pinCode = next.filter { it.isDigit() }.take(6)
                                    errorMessage = null
                                },
                                label = { Text("PIN (6 dígitos)") },
                                placeholder = { Text("123456") },
                                singleLine = true,
                                enabled = !isPairing,
                                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                                modifier = Modifier.weight(0.58f),
                            )
                        }
                        Text(
                            text = if (initialHost != null) {
                                "Deixe o PIN vazio para atualizar apenas os endereços."
                            } else {
                                "Gere o PIN de 6 dígitos na aba Pareamento do LunaMobile Desktop."
                            },
                            style = MaterialTheme.typography.bodySmall,
                            color = LunaColors.TextSecondary,
                        )
                    }

                    PairingMode.QrJson -> {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = "Payload JSON do Desktop",
                                style = MaterialTheme.typography.labelLarge,
                                color = LunaColors.TextPrimary,
                                modifier = Modifier.padding(top = 10.dp),
                            )
                            TextButton(
                                enabled = !isPairing,
                                onClick = {
                                    val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE)
                                        as? ClipboardManager
                                    val clipText = clipboard?.primaryClip
                                        ?.getItemAt(0)
                                        ?.coerceToText(context)
                                        ?.toString()
                                        .orEmpty()
                                    if (clipText.isNotBlank()) {
                                        rawQrJson = clipText
                                        errorMessage = null
                                    }
                                },
                            ) {
                                Text("Colar")
                            }
                        }

                        OutlinedTextField(
                            value = rawQrJson,
                            onValueChange = {
                                rawQrJson = it
                                errorMessage = null
                            },
                            enabled = !isPairing,
                            placeholder = {
                                Text(
                                    """{"app":"LunaMobile","version":1,"lan_ip":"192.168.1.50","pin":"123456"}""",
                                    style = MaterialTheme.typography.bodySmall,
                                )
                            },
                            minLines = 3,
                            maxLines = 6,
                            modifier = Modifier.fillMaxWidth(),
                        )

                        OutlinedTextField(
                            value = hostName,
                            onValueChange = { hostName = it },
                            label = { Text("Nome do PC (opcional)") },
                            singleLine = true,
                            enabled = !isPairing,
                            modifier = Modifier.fillMaxWidth(),
                        )

                        when {
                            parsedQr != null -> {
                                QrPreviewBox(payload = parsedQr)
                            }
                            parsedQrResult?.isFailure == true -> {
                                Text(
                                    text = "QR inválido: ${parsedQrResult.exceptionOrNull()?.message ?: "JSON malformado"}",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = LunaColors.DangerRose,
                                )
                            }
                        }
                    }
                }

                if (isPairing) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(18.dp),
                            strokeWidth = 2.dp,
                            color = LunaColors.Primary,
                        )
                        Text(
                            text = "Realizando handshake TLS 1.3 e validando PIN...",
                            style = MaterialTheme.typography.bodySmall,
                            color = LunaColors.TextSecondary,
                        )
                    }
                }

                if (!errorMessage.isNullOrBlank()) {
                    Text(
                        text = errorMessage.orEmpty(),
                        style = MaterialTheme.typography.bodySmall,
                        color = LunaColors.DangerRose,
                    )
                }
            }
        },
        confirmButton = {
            Button(
                enabled = !isPairing,
                onClick = {
                    errorMessage = null
                    if (mode == PairingMode.Pin && initialHost != null && pinCode.isBlank()) {
                        buildAddressOnlyUpdate(
                            initialHost = initialHost,
                            rawName = hostName,
                            rawLan = lanIp,
                            rawTailscale = tailscaleIp,
                            rawPort = portText,
                        ).onSuccess(onSavePairedHost).onFailure { err ->
                            errorMessage = err.message ?: "Não foi possível atualizar o host."
                        }
                        return@Button
                    }

                    val attemptResult = when (mode) {
                        PairingMode.Pin -> validatePinPairingAttempt(
                            initialHost = initialHost,
                            rawName = hostName,
                            rawLan = lanIp,
                            rawTailscale = tailscaleIp,
                            rawPort = portText,
                            pin = pinCode,
                        )

                        PairingMode.QrJson -> validateQrPairingAttempt(
                            initialHost = initialHost,
                            rawName = hostName,
                            parsedQr = parsedQr,
                        )
                    }

                    val attempt = attemptResult.getOrElse { err ->
                        errorMessage = err.message ?: "Não foi possível validar os dados."
                        return@Button
                    }

                    isPairing = true
                    scope.launch {
                        val pairedResult = runCatching {
                            pairWithFallback(
                                pairingClient = pairingClient,
                                attempt = attempt,
                                deviceName = deviceModelLabel,
                            )
                        }
                        isPairing = false
                        pairedResult.onSuccess { pairedRecord ->
                            val pinHmac = pairingClient.computePinHmacHex(
                                attempt.pinCode,
                                deviceModelLabel.encodeToByteArray(),
                            )
                            val saved = SavedHost(
                                id = attempt.hostId ?: pairedRecord.id.ifBlank { "host-${UUID.randomUUID()}" },
                                name = attempt.hostName,
                                lanAddress = attempt.lanAddress,
                                tailscaleAddress = attempt.tailscaleAddress,
                                controlPort = attempt.port,
                                mediaUdpPort = attempt.existingHost?.mediaUdpPort
                                    ?: LunaProtocolConstants.DEFAULT_MEDIA_UDP_PORT,
                                gpuName = attempt.existingHost?.gpuName ?: "GPU D3D11 Auto",
                                certFingerprintSha256 = pairedRecord.certFingerprintSha256,
                                pairingPinHmacHex = pinHmac,
                                isPaired = true,
                                vmState = attempt.existingHost?.vmState ?: VmRuntimeState.Stopped,
                                installedGames = attempt.existingHost?.installedGames ?: defaultQuickShortcuts(),
                                lastSeenEpochMs = System.currentTimeMillis(),
                            )
                            onSavePairedHost(saved)
                        }.onFailure { err ->
                            errorMessage = err.message ?: "Falha no pareamento TLS 1.3 com o host."
                        }
                    }
                },
            ) {
                if (isPairing) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(16.dp),
                        strokeWidth = 2.dp,
                        color = LunaColors.OnPrimary,
                    )
                    Spacer(modifier = Modifier.width(8.dp))
                    Text("Pareando...")
                } else {
                    Text(
                        text = when {
                            mode == PairingMode.QrJson -> "Parear QR"
                            initialHost != null && pinCode.isBlank() -> "Salvar"
                            else -> "Parear"
                        },
                    )
                }
            }
        },
        dismissButton = {
            OutlinedButton(enabled = !isPairing, onClick = onDismiss) {
                Text("Cancelar")
            }
        },
    )
}

private suspend fun pairWithFallback(
    pairingClient: TlsPairingClient,
    attempt: PairingAttempt,
    deviceName: String,
): PairedHostRecord {
    val endpoints = buildList {
        if (attempt.lanAddress.isNotBlank()) add(attempt.lanAddress)
        val ts = attempt.tailscaleAddress
        if (!ts.isNullOrBlank() && ts != attempt.lanAddress) add(ts)
    }
    require(endpoints.isNotEmpty()) { "Informe ao menos um IP LAN ou Tailscale." }

    var lastError: Exception? = null
    for (address in endpoints) {
        try {
            return pairingClient.pairWithHost(
                hostAddress = address,
                port = attempt.port,
                deviceName = deviceName,
                pinCode = attempt.pinCode,
            )
        } catch (rejected: TlsPairingException.PairingRejected) {
            // PIN inválido/expirado ou recusa explícita: não tenta outro endereço.
            throw rejected
        } catch (io: IOException) {
            lastError = io
        } catch (e: Exception) {
            lastError = e
        }
    }
    throw lastError ?: IOException("Host inacessível em ${endpoints.joinToString(", ")}")
}

@Composable
private fun QrPreviewBox(payload: PairingQrPayload) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .background(LunaColors.SurfaceElevated)
            .border(1.dp, LunaColors.LanTeal.copy(alpha = 0.4f), RoundedCornerShape(12.dp))
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text(
            text = "QR Code válido (v${payload.version})",
            style = MaterialTheme.typography.labelLarge,
            color = LunaColors.LanTeal,
            fontWeight = FontWeight.Bold,
        )
        Text(
            text = "LAN: ${payload.lanIp}:${payload.port}",
            style = MaterialTheme.typography.bodySmall,
            color = LunaColors.TextPrimary,
            fontFamily = FontFamily.Monospace,
        )
        if (!payload.tailscaleIp.isNullOrBlank()) {
            Text(
                text = "Tailscale: ${payload.tailscaleIp}",
                style = MaterialTheme.typography.bodySmall,
                color = LunaColors.TailscaleViolet,
                fontFamily = FontFamily.Monospace,
            )
        }
        Text(
            text = "PIN: ${payload.pin}",
            style = MaterialTheme.typography.bodySmall,
            color = LunaColors.TextSecondary,
            fontFamily = FontFamily.Monospace,
        )
    }
}

private fun buildAddressOnlyUpdate(
    initialHost: SavedHost,
    rawName: String,
    rawLan: String,
    rawTailscale: String,
    rawPort: String,
): Result<SavedHost> = runCatching {
    val (resolvedLan, resolvedTailscale) = NetworkAddressClassifier.resolveEndpoints(
        primaryInput = rawLan,
        tailscaleInput = rawTailscale,
    )
    require(resolvedLan.isNotBlank() || !resolvedTailscale.isNullOrBlank()) {
        "Informe ao menos um IP LAN ou Tailscale."
    }
    if (resolvedLan.isNotBlank()) {
        require(NetworkAddressClassifier.isValidHostInput(resolvedLan)) {
            "Endereço LAN inválido: $resolvedLan"
        }
    }
    if (!resolvedTailscale.isNullOrBlank()) {
        require(NetworkAddressClassifier.isTailscaleIp(resolvedTailscale)) {
            "O IP Tailscale deve estar na faixa 100.64.0.0/10."
        }
    }
    val port = rawPort.toIntOrNull()?.takeIf { it in 1..65535 }
        ?: LunaProtocolConstants.DEFAULT_CONTROL_PORT
    val displayAddress = resolvedLan.ifBlank { resolvedTailscale.orEmpty() }
    val resolvedName = rawName.trim().ifBlank { initialHost.name.ifBlank { "PC $displayAddress" } }

    initialHost.copy(
        name = resolvedName,
        lanAddress = resolvedLan,
        tailscaleAddress = resolvedTailscale,
        controlPort = port,
        lastSeenEpochMs = System.currentTimeMillis(),
    )
}

private fun validatePinPairingAttempt(
    initialHost: SavedHost?,
    rawName: String,
    rawLan: String,
    rawTailscale: String,
    rawPort: String,
    pin: String,
): Result<PairingAttempt> = runCatching {
    val (resolvedLan, resolvedTailscale) = NetworkAddressClassifier.resolveEndpoints(
        primaryInput = rawLan,
        tailscaleInput = rawTailscale,
    )
    require(resolvedLan.isNotBlank() || !resolvedTailscale.isNullOrBlank()) {
        "Informe ao menos um IP LAN ou Tailscale."
    }
    if (resolvedLan.isNotBlank()) {
        require(NetworkAddressClassifier.isValidHostInput(resolvedLan)) {
            "Endereço LAN inválido: $resolvedLan"
        }
    }
    if (!resolvedTailscale.isNullOrBlank()) {
        require(NetworkAddressClassifier.isTailscaleIp(resolvedTailscale)) {
            "O IP Tailscale deve estar na faixa 100.64.0.0/10."
        }
    }
    require(pin.length == 6 && pin.all { it.isDigit() }) {
        "O PIN deve conter exatamente 6 dígitos numéricos."
    }
    val port = rawPort.toIntOrNull()?.takeIf { it in 1..65535 }
        ?: LunaProtocolConstants.DEFAULT_CONTROL_PORT
    val displayAddress = resolvedLan.ifBlank { resolvedTailscale.orEmpty() }
    val resolvedName = rawName.trim().ifBlank { initialHost?.name ?: "PC $displayAddress" }

    PairingAttempt(
        hostId = initialHost?.id,
        hostName = resolvedName,
        lanAddress = resolvedLan,
        tailscaleAddress = resolvedTailscale,
        port = port,
        pinCode = pin,
        existingHost = initialHost,
    )
}

private fun validateQrPairingAttempt(
    initialHost: SavedHost?,
    rawName: String,
    parsedQr: PairingQrPayload?,
): Result<PairingAttempt> = runCatching {
    requireNotNull(parsedQr) { "Cole um JSON de QR Code válido gerado pelo LunaMobile Desktop." }
    val (resolvedLan, resolvedTailscale) = NetworkAddressClassifier.resolveEndpoints(
        primaryInput = parsedQr.lanIp,
        tailscaleInput = parsedQr.tailscaleIp,
    )
    require(resolvedLan.isNotBlank() || !resolvedTailscale.isNullOrBlank()) {
        "QR Code sem endereço IP válido."
    }
    require(parsedQr.pin.length == 6 && parsedQr.pin.all { it.isDigit() }) {
        "QR Code contém PIN inválido."
    }
    val port = parsedQr.port.takeIf { it in 1..65535 }
        ?: LunaProtocolConstants.DEFAULT_CONTROL_PORT
    val displayAddress = resolvedLan.ifBlank { resolvedTailscale.orEmpty() }
    val resolvedName = rawName.trim().ifBlank { initialHost?.name ?: "PC $displayAddress" }

    PairingAttempt(
        hostId = initialHost?.id,
        hostName = resolvedName,
        lanAddress = resolvedLan,
        tailscaleAddress = resolvedTailscale,
        port = port,
        pinCode = parsedQr.pin,
        existingHost = initialHost,
    )
}

private fun defaultQuickShortcuts(): List<InstalledGameEntry> = listOf(
    InstalledGameEntry(
        packageName = "com.android.vending",
        displayName = "Play Store",
        category = "Sistema",
        accentColorHex = 0xFF2DD4BF,
    ),
    InstalledGameEntry(
        packageName = "com.android.chrome",
        displayName = "Chrome",
        category = "App",
        accentColorHex = 0xFF7C8CFF,
    ),
    InstalledGameEntry(
        packageName = "com.android.settings",
        displayName = "Configurações",
        category = "Sistema",
        accentColorHex = 0xFFA78BFA,
    ),
)
