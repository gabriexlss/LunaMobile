package com.lunamobile.client.ui

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.lunamobile.client.capabilities.ClientCapabilitiesDetector
import com.lunamobile.client.capabilities.DeviceMediaCapabilities
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.VideoCodecId
import com.lunamobile.client.protocol.VmRuntimeState
import com.lunamobile.client.stream.StreamActivity
import com.lunamobile.client.stream.StreamLaunchArgs

private val LunaDarkScheme = darkColorScheme(
    primary = Color(0xFF7C8CFF),
    onPrimary = Color(0xFF0A0F1E),
    secondary = Color(0xFF39D2B4),
    background = Color(0xFF0B101A),
    surface = Color(0xFF131B2A),
    surfaceVariant = Color(0xFF1B263B),
    onBackground = Color(0xFFEAF0FA),
    onSurface = Color(0xFFEAF0FA),
    onSurfaceVariant = Color(0xFF9BA8C2),
)

private data class HostUiItem(
    val id: String,
    val name: String,
    val address: String,
    val tailscaleAddress: String?,
    val vmState: VmRuntimeState,
)

private enum class ResolutionPreset(val label: String) {
    Native("Nativa"),
    Fhd1080p("1080p"),
    Hd720p("720p"),
}

/**
 * Tela inicial estilo Moonlight com lista de hosts, botão "Acordar / Conectar Android"
 * e configurações básicas de Resolução, 60/120 FPS, Bitrate e Codec H.264/HEVC.
 */
class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val deviceMedia = ClientCapabilitiesDetector.detectDetailed(this)
        setContent {
            MaterialTheme(colorScheme = LunaDarkScheme) {
                Surface(modifier = Modifier.fillMaxSize()) {
                    LunaHomeScreen(deviceMedia = deviceMedia)
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
private fun LunaHomeScreen(deviceMedia: DeviceMediaCapabilities) {
    val context = LocalContext.current
    val caps = deviceMedia.capabilities

    val hosts = remember {
        mutableStateListOf(
            HostUiItem(
                id = "local-demo",
                name = "PC Principal (Windows 11)",
                address = "192.168.1.100",
                tailscaleAddress = null,
                vmState = VmRuntimeState.Stopped,
            ),
        )
    }

    var resolutionPreset by remember { mutableStateOf(ResolutionPreset.Native) }
    var targetFps by remember { mutableIntStateOf(if (caps.maxRefreshHz >= 120) 120 else 60) }
    var bitrateMbps by remember { mutableFloatStateOf(20f) }
    var selectedCodec by remember {
        mutableStateOf(
            if (caps.supportedCodecs.contains(VideoCodecId.Hevc)) {
                VideoCodecId.Hevc
            } else {
                VideoCodecId.H264
            },
        )
    }
    var muteHostSpeakers by remember { mutableStateOf(true) }
    var showAddHostDialog by remember { mutableStateOf(false) }

    val targetDims = when (resolutionPreset) {
        ResolutionPreset.Native -> caps.viewportWidth to caps.viewportHeight
        ResolutionPreset.Fhd1080p -> 1920 to 1080
        ResolutionPreset.Hd720p -> 1280 to 720
    }

    val fpsOptions = remember(caps.maxRefreshHz) {
        buildList {
            add(60)
            add(120)
            if (caps.maxRefreshHz >= 144) add(144)
        }
    }

    Scaffold(
        containerColor = MaterialTheme.colorScheme.background,
        topBar = {
            TopAppBar(
                colors = TopAppBarDefaults.topAppBarColors(
                    containerColor = MaterialTheme.colorScheme.background,
                ),
                title = {
                    Column {
                        Text(
                            text = "LunaMobile",
                            style = MaterialTheme.typography.titleLarge,
                            fontWeight = FontWeight.Bold,
                        )
                        Text(
                            text = "${caps.viewportWidth}×${caps.viewportHeight} • ${caps.maxRefreshHz} Hz • " +
                                if (caps.supportsLowLatencyMediacodec) "Low-Latency" else "API ${caps.androidSdkInt}",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                },
                actions = {
                    TextButton(onClick = { showAddHostDialog = true }) {
                        Text("+ Host")
                    }
                },
            )
        },
    ) { innerPadding ->
        LazyColumn(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .padding(horizontal = 16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            item {
                Text(
                    text = "Hosts Disponíveis",
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.padding(top = 8.dp),
                )
            }

            items(hosts, key = { it.id }) { host ->
                HostCard(
                    host = host,
                    onConnectClick = {
                        val intent = StreamActivity.createIntent(
                            context = context,
                            args = StreamLaunchArgs(
                                hostAddress = host.address,
                                hostName = host.name,
                                controlPort = LunaProtocolConstants.DEFAULT_CONTROL_PORT,
                                mediaUdpPort = LunaProtocolConstants.DEFAULT_MEDIA_UDP_PORT,
                                targetWidth = targetDims.first,
                                targetHeight = targetDims.second,
                                targetFps = targetFps,
                                bitrateKbps = bitrateMbps.toInt() * 1000,
                                codec = selectedCodec,
                                muteHostSpeakers = muteHostSpeakers,
                            ),
                        )
                        context.startActivity(intent)
                    },
                )
            }

            item {
                Spacer(modifier = Modifier.height(4.dp))
                Text(
                    text = "Configurações Básicas",
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold,
                )
            }

            item {
                Card(
                    colors = CardDefaults.cardColors(
                        containerColor = MaterialTheme.colorScheme.surface,
                    ),
                ) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(16.dp),
                        verticalArrangement = Arrangement.spacedBy(14.dp),
                    ) {
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Text(
                                text = "Resolução (${targetDims.first}×${targetDims.second})",
                                style = MaterialTheme.typography.labelLarge,
                            )
                            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                ResolutionPreset.entries.forEach { preset ->
                                    FilterChip(
                                        selected = resolutionPreset == preset,
                                        onClick = { resolutionPreset = preset },
                                        label = { Text(preset.label) },
                                    )
                                }
                            }
                        }

                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Text(
                                text = "Taxa de Quadros",
                                style = MaterialTheme.typography.labelLarge,
                            )
                            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                fpsOptions.forEach { fps ->
                                    FilterChip(
                                        selected = targetFps == fps,
                                        onClick = { targetFps = fps },
                                        label = { Text("$fps FPS") },
                                    )
                                }
                            }
                        }

                        Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Text(
                                text = "Bitrate: ${bitrateMbps.toInt()} Mbps",
                                style = MaterialTheme.typography.labelLarge,
                            )
                            Slider(
                                value = bitrateMbps,
                                onValueChange = { bitrateMbps = it },
                                valueRange = 5f..60f,
                                steps = 10,
                            )
                        }

                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Text(
                                text = "Codec de Vídeo",
                                style = MaterialTheme.typography.labelLarge,
                            )
                            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                FilterChip(
                                    selected = selectedCodec == VideoCodecId.H264,
                                    onClick = { selectedCodec = VideoCodecId.H264 },
                                    label = { Text("H.264") },
                                )
                                FilterChip(
                                    selected = selectedCodec == VideoCodecId.Hevc,
                                    enabled = caps.supportedCodecs.contains(VideoCodecId.Hevc),
                                    onClick = { selectedCodec = VideoCodecId.Hevc },
                                    label = { Text("HEVC") },
                                )
                            }
                        }

                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = "Silenciar áudio no PC durante o stream",
                                style = MaterialTheme.typography.bodyMedium,
                                modifier = Modifier.weight(1f),
                            )
                            Switch(
                                checked = muteHostSpeakers,
                                onCheckedChange = { muteHostSpeakers = it },
                            )
                        }
                    }
                }
                Spacer(modifier = Modifier.height(24.dp))
            }
        }
    }

    if (showAddHostDialog) {
        AddHostDialog(
            onDismiss = { showAddHostDialog = false },
            onAddHost = { name, ip ->
                hosts.add(
                    HostUiItem(
                        id = "manual-${hosts.size + 1}-$ip",
                        name = name.ifBlank { ip },
                        address = ip.trim(),
                        tailscaleAddress = null,
                        vmState = VmRuntimeState.Stopped,
                    ),
                )
                showAddHostDialog = false
            },
        )
    }
}

@Composable
private fun HostCard(
    host: HostUiItem,
    onConnectClick: () -> Unit,
) {
    val stateLabel = when (host.vmState) {
        VmRuntimeState.Stopped -> "Standby / Desligado"
        VmRuntimeState.Starting -> "Iniciando Android..."
        VmRuntimeState.RunningVirtualDisplay -> "Pronto (Monitor Virtual)"
        VmRuntimeState.Streaming -> "Em transmissão"
        VmRuntimeState.GraceHold -> "Aguardando reconexão"
    }

    Card(
        colors = CardDefaults.cardColors(
            containerColor = MaterialTheme.colorScheme.surface,
        ),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = host.name,
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = buildString {
                            append(host.address)
                            if (!host.tailscaleAddress.isNullOrBlank()) {
                                append(" • Tailscale: ")
                                append(host.tailscaleAddress)
                            }
                        },
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Text(
                    text = stateLabel,
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.secondary,
                )
            }

            Button(
                onClick = onConnectClick,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Text(
                    text = if (host.vmState == VmRuntimeState.Stopped) {
                        "Acordar / Conectar Android"
                    } else {
                        "Conectar Android"
                    },
                )
            }
        }
    }
}

@Composable
private fun AddHostDialog(
    onDismiss: () -> Unit,
    onAddHost: (name: String, ip: String) -> Unit,
) {
    var name by remember { mutableStateOf("") }
    var ip by remember { mutableStateOf("") }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Adicionar Host") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it },
                    label = { Text("Nome do PC") },
                    singleLine = true,
                )
                OutlinedTextField(
                    value = ip,
                    onValueChange = { ip = it },
                    label = { Text("IP LAN ou Tailscale") },
                    singleLine = true,
                )
            }
        },
        confirmButton = {
            Button(
                enabled = ip.isNotBlank(),
                onClick = { onAddHost(name, ip) },
            ) {
                Text("Adicionar")
            }
        },
        dismissButton = {
            OutlinedButton(onClick = onDismiss) {
                Text("Cancelar")
            }
        },
    )
}
