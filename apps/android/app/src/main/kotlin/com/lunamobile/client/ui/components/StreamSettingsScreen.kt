package com.lunamobile.client.ui.components

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.lunamobile.client.capabilities.DeviceMediaCapabilities
import com.lunamobile.client.discovery.CodecPreference
import com.lunamobile.client.discovery.ResolutionOption
import com.lunamobile.client.discovery.StreamPreferences
import com.lunamobile.client.discovery.StreamProfile
import com.lunamobile.client.protocol.VideoCodecId
import com.lunamobile.client.ui.StreamConfigResolver
import com.lunamobile.client.ui.theme.LunaColors
import kotlin.math.roundToInt

/**
 * Aba completa de configurações de streaming (persistidas em `SharedPreferences`),
 * adaptando resolução nativa, FPS (60/90/120/144) e codec às capacidades reais do aparelho.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun StreamSettingsScreen(
    deviceMedia: DeviceMediaCapabilities,
    preferences: StreamPreferences,
    onPreferencesChange: (StreamPreferences) -> Unit,
    modifier: Modifier = Modifier,
) {
    val caps = deviceMedia.capabilities
    val supportsHevc = caps.supportedCodecs.contains(VideoCodecId.Hevc)
    val (resolvedWidth, resolvedHeight) = StreamConfigResolver.resolveDimensions(
        preferences.resolution,
        caps,
    )

    LazyColumn(
        modifier = modifier.fillMaxSize(),
        contentPadding = PaddingValues(horizontal = 16.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        // Hardware detectado
        item {
            Card(
                shape = RoundedCornerShape(16.dp),
                colors = CardDefaults.cardColors(containerColor = LunaColors.SurfaceElevated),
                border = BorderStroke(1.dp, LunaColors.CardBorder),
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text = caps.deviceModel,
                        style = MaterialTheme.typography.titleSmall,
                        fontWeight = FontWeight.Bold,
                        color = LunaColors.TextPrimary,
                    )
                    Text(
                        text = "Tela útil: ${caps.viewportWidth}×${caps.viewportHeight} • ${caps.densityDpi} dpi • até ${caps.maxRefreshHz} Hz",
                        style = MaterialTheme.typography.bodySmall,
                        color = LunaColors.TextSecondary,
                    )
                    Text(
                        text = buildString {
                            append("Decoders HW: ")
                            append(caps.supportedCodecs.joinToString(" / ") { if (it == VideoCodecId.Hevc) "HEVC" else "H.264" })
                            if (caps.supportsLowLatencyMediacodec) append(" • Low-Latency")
                        },
                        style = MaterialTheme.typography.labelSmall,
                        color = LunaColors.LanTeal,
                    )
                }
            }
        }

        // Perfis Rápidos
        item {
            Text(
                text = "Perfil Rápido",
                style = MaterialTheme.typography.titleSmall,
                fontWeight = FontWeight.Bold,
                color = LunaColors.TextPrimary,
                modifier = Modifier.padding(top = 4.dp),
            )
        }

        item {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                ProfileOptionCard(
                    profile = StreamProfile.LanMaxQuality,
                    selected = preferences.profile == StreamProfile.LanMaxQuality,
                    accent = LunaColors.LanTeal,
                    onClick = {
                        onPreferencesChange(
                            StreamConfigResolver.applyProfilePreset(
                                current = preferences,
                                profile = StreamProfile.LanMaxQuality,
                                maxRefreshHz = caps.maxRefreshHz,
                                supportsHevc = supportsHevc,
                            ),
                        )
                    },
                )
                ProfileOptionCard(
                    profile = StreamProfile.CellularTailscaleHevc,
                    selected = preferences.profile == StreamProfile.CellularTailscaleHevc,
                    accent = LunaColors.TailscaleViolet,
                    onClick = {
                        onPreferencesChange(
                            StreamConfigResolver.applyProfilePreset(
                                current = preferences,
                                profile = StreamProfile.CellularTailscaleHevc,
                                maxRefreshHz = caps.maxRefreshHz,
                                supportsHevc = supportsHevc,
                            ),
                        )
                    },
                )
            }
        }

        // Vídeo: Resolução, FPS, Bitrate e Codec
        item {
            Card(
                shape = RoundedCornerShape(16.dp),
                colors = CardDefaults.cardColors(containerColor = LunaColors.Surface),
                border = BorderStroke(1.dp, LunaColors.CardBorder),
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(16.dp),
                ) {
                    // Resolução
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(
                            text = "Resolução ($resolvedWidth×$resolvedHeight)",
                            style = MaterialTheme.typography.labelLarge,
                            color = LunaColors.TextPrimary,
                            fontWeight = FontWeight.SemiBold,
                        )
                        FlowRow(
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            ResolutionOption.entries.forEach { option ->
                                val chipLabel = if (option == ResolutionOption.Native) {
                                    "Nativa (${caps.viewportWidth}×${caps.viewportHeight})"
                                } else {
                                    option.label
                                }
                                FilterChip(
                                    selected = preferences.resolution == option,
                                    onClick = {
                                        onPreferencesChange(preferences.copy(resolution = option))
                                    },
                                    label = { Text(chipLabel) },
                                )
                            }
                        }
                    }

                    // Taxa de Quadros
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(
                            text = "Taxa de Quadros",
                            style = MaterialTheme.typography.labelLarge,
                            color = LunaColors.TextPrimary,
                            fontWeight = FontWeight.SemiBold,
                        )
                        FlowRow(
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            StreamConfigResolver.ALL_FPS_OPTIONS.forEach { fps ->
                                val supported = StreamConfigResolver.isFpsSupported(
                                    fps = fps,
                                    maxRefreshHz = caps.maxRefreshHz,
                                )
                                FilterChip(
                                    selected = preferences.targetFps == fps,
                                    enabled = supported,
                                    onClick = {
                                        onPreferencesChange(preferences.copy(targetFps = fps))
                                    },
                                    label = { Text("$fps FPS") },
                                )
                            }
                        }
                        Text(
                            text = "Opções habilitadas conforme a taxa real da tela (${caps.maxRefreshHz} Hz).",
                            style = MaterialTheme.typography.bodySmall,
                            color = LunaColors.TextMuted,
                        )
                    }

                    // Bitrate (3 a 40 Mbps)
                    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = "Bitrate de Vídeo",
                                style = MaterialTheme.typography.labelLarge,
                                color = LunaColors.TextPrimary,
                                fontWeight = FontWeight.SemiBold,
                            )
                            Text(
                                text = "${preferences.bitrateMbps} Mbps",
                                style = MaterialTheme.typography.titleSmall,
                                color = LunaColors.Primary,
                                fontWeight = FontWeight.Bold,
                            )
                        }
                        Slider(
                            value = preferences.bitrateMbps.toFloat(),
                            onValueChange = { value ->
                                onPreferencesChange(
                                    preferences.copy(
                                        bitrateMbps = value.roundToInt().coerceIn(
                                            StreamPreferences.MIN_BITRATE_MBPS,
                                            StreamPreferences.MAX_BITRATE_MBPS,
                                        ),
                                    ),
                                )
                            },
                            valueRange = StreamPreferences.MIN_BITRATE_MBPS.toFloat()..
                                StreamPreferences.MAX_BITRATE_MBPS.toFloat(),
                        )
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = "${StreamPreferences.MIN_BITRATE_MBPS} Mbps (4G)",
                                style = MaterialTheme.typography.labelSmall,
                                color = LunaColors.TextMuted,
                            )
                            Text(
                                text = "${StreamPreferences.MAX_BITRATE_MBPS} Mbps (Wi-Fi 6)",
                                style = MaterialTheme.typography.labelSmall,
                                color = LunaColors.TextMuted,
                            )
                        }
                    }

                    // Codec
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(
                            text = "Codec de Vídeo",
                            style = MaterialTheme.typography.labelLarge,
                            color = LunaColors.TextPrimary,
                            fontWeight = FontWeight.SemiBold,
                        )
                        FlowRow(
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            CodecPreference.entries.forEach { codecPref ->
                                val enabled = codecPref != CodecPreference.Hevc || supportsHevc
                                FilterChip(
                                    selected = preferences.codecPreference == codecPref,
                                    enabled = enabled,
                                    onClick = {
                                        onPreferencesChange(
                                            preferences.copy(codecPreference = codecPref),
                                        )
                                    },
                                    label = { Text(codecPref.label) },
                                )
                            }
                        }
                        if (!supportsHevc) {
                            Text(
                                text = "HEVC / H.265 desabilitado: nenhum decoder de hardware detectado neste aparelho.",
                                style = MaterialTheme.typography.bodySmall,
                                color = LunaColors.TextMuted,
                            )
                        }
                    }

                    HorizontalDivider(color = LunaColors.CardBorder.copy(alpha = 0.7f))

                    // Toggles
                    SettingSwitchRow(
                        title = "Silenciar som do Android no PC",
                        subtitle = "Evita eco nas caixas de som do computador durante a sessão.",
                        checked = preferences.muteHostSpeakers,
                        onCheckedChange = { checked ->
                            onPreferencesChange(preferences.copy(muteHostSpeakers = checked))
                        },
                    )
                    SettingSwitchRow(
                        title = "Mostrar estatísticas de latência",
                        subtitle = "Exibe overlay discreto com RTT, FPS e perda de pacotes.",
                        checked = preferences.showLatencyStats,
                        onCheckedChange = { checked ->
                            onPreferencesChange(preferences.copy(showLatencyStats = checked))
                        },
                    )
                }
            }
            Spacer(modifier = Modifier.height(16.dp))
        }
    }
}

@Composable
private fun ProfileOptionCard(
    profile: StreamProfile,
    selected: Boolean,
    accent: androidx.compose.ui.graphics.Color,
    onClick: () -> Unit,
) {
    Card(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(14.dp),
        colors = CardDefaults.cardColors(
            containerColor = if (selected) accent.copy(alpha = 0.14f) else LunaColors.Surface,
        ),
        border = BorderStroke(
            width = if (selected) 1.5.dp else 1.dp,
            color = if (selected) accent else LunaColors.CardBorder,
        ),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            Text(
                text = profile.title,
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = FontWeight.Bold,
                color = if (selected) accent else LunaColors.TextPrimary,
            )
            Text(
                text = profile.subtitle,
                style = MaterialTheme.typography.bodySmall,
                color = LunaColors.TextSecondary,
            )
        }
    }
}

@Composable
private fun SettingSwitchRow(
    title: String,
    subtitle: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Column(
            modifier = Modifier
                .weight(1f)
                .padding(end = 12.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                text = title,
                style = MaterialTheme.typography.bodyMedium,
                color = LunaColors.TextPrimary,
                fontWeight = FontWeight.Medium,
            )
            Text(
                text = subtitle,
                style = MaterialTheme.typography.bodySmall,
                color = LunaColors.TextMuted,
            )
        }
        Switch(checked = checked, onCheckedChange = onCheckedChange)
    }
}
