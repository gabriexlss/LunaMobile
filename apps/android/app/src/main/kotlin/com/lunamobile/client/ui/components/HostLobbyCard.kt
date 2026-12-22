package com.lunamobile.client.ui.components

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.lunamobile.client.discovery.ActiveRoute
import com.lunamobile.client.discovery.DiscoveredHost
import com.lunamobile.client.discovery.HostConnectivityStatus
import com.lunamobile.client.discovery.InstalledGameEntry
import com.lunamobile.client.discovery.NetworkAddressClassifier
import com.lunamobile.client.discovery.SavedHost
import com.lunamobile.client.protocol.VmRuntimeState
import com.lunamobile.client.ui.theme.LunaColors

/**
 * Card estilo Moonlight exibindo rota ativa (LAN / Tailscale), latência em `ms`,
 * estado da Máquina Android, ação principal e grade de atalhos de jogos instalados.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun HostLobbyCard(
    host: SavedHost,
    status: HostConnectivityStatus?,
    onOpenFullAndroid: () -> Unit,
    onLaunchGame: (InstalledGameEntry) -> Unit,
    onProbeHost: () -> Unit,
    onPairOrEdit: () -> Unit,
    onRemoveHost: () -> Unit,
) {
    val activeRoute = status?.activeRoute ?: ActiveRoute.Offline
    val isProbing = status?.isProbing == true

    Card(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(18.dp),
        colors = CardDefaults.cardColors(containerColor = LunaColors.Surface),
        border = BorderStroke(
            width = 1.dp,
            color = when (activeRoute) {
                ActiveRoute.Lan -> LunaColors.LanTeal.copy(alpha = 0.35f)
                ActiveRoute.Tailscale -> LunaColors.TailscaleViolet.copy(alpha = 0.40f)
                ActiveRoute.Offline -> LunaColors.CardBorder
            },
        ),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            // Cabeçalho: Nome, GPU e selo de pareamento
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.Top,
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .clip(RoundedCornerShape(12.dp))
                            .background(
                                Brush.linearGradient(
                                    colors = listOf(
                                        LunaColors.Primary.copy(alpha = 0.25f),
                                        LunaColors.SurfaceElevated,
                                    ),
                                ),
                            )
                            .border(1.dp, LunaColors.CardBorder, RoundedCornerShape(12.dp)),
                        contentAlignment = Alignment.Center,
                    ) {
                        DesktopHostIcon(
                            tint = if (activeRoute == ActiveRoute.Offline) {
                                LunaColors.TextSecondary
                            } else {
                                LunaColors.TextPrimary
                            },
                            modifier = Modifier.size(22.dp),
                        )
                    }

                    Column(modifier = Modifier.weight(1f)) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Text(
                                text = host.name,
                                style = MaterialTheme.typography.titleMedium,
                                fontWeight = FontWeight.Bold,
                                color = LunaColors.TextPrimary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            if (host.isPaired) {
                                ShieldLockIcon(
                                    tint = LunaColors.LanTeal,
                                    modifier = Modifier.size(14.dp),
                                )
                            }
                        }
                        Text(
                            text = host.gpuName,
                            style = MaterialTheme.typography.bodySmall,
                            color = LunaColors.TextSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }

                if (isProbing) {
                    CircularProgressIndicator(
                        modifier = Modifier
                            .padding(6.dp)
                            .size(18.dp),
                        strokeWidth = 2.dp,
                        color = LunaColors.Primary,
                    )
                } else {
                    Box(
                        modifier = Modifier
                            .size(34.dp)
                            .clip(CircleShape)
                            .clickable(onClick = onProbeHost),
                        contentAlignment = Alignment.Center,
                    ) {
                        RefreshIcon(
                            tint = LunaColors.TextSecondary,
                            modifier = Modifier.size(16.dp),
                        )
                    }
                }
            }

            // Badges de rota ativa, latência em ms e estado da VM Android
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                RouteBadge(
                    activeRoute = activeRoute,
                    latencyMs = status?.latencyMs,
                    isProbing = isProbing,
                )
                VmStateBadge(vmState = host.vmState)
            }

            // Endereços configurados (LAN + Tailscale)
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                if (host.lanAddress.isNotBlank()) {
                    EndpointRow(
                        label = "LAN",
                        address = "${host.lanAddress}:${host.controlPort}",
                        latencyMs = status?.lanLatencyMs,
                        highlight = activeRoute == ActiveRoute.Lan,
                        accent = LunaColors.LanTeal,
                    )
                }
                if (!host.tailscaleAddress.isNullOrBlank()) {
                    EndpointRow(
                        label = "Tailscale",
                        address = "${host.tailscaleAddress}:${host.controlPort}",
                        latencyMs = status?.tailscaleLatencyMs,
                        highlight = activeRoute == ActiveRoute.Tailscale,
                        accent = LunaColors.TailscaleViolet,
                    )
                }
            }

            // Botão principal "Abrir Tela Android Completa"
            Button(
                onClick = onOpenFullAndroid,
                modifier = Modifier
                    .fillMaxWidth()
                    .height(48.dp),
                shape = RoundedCornerShape(12.dp),
                colors = ButtonDefaults.buttonColors(
                    containerColor = LunaColors.Primary,
                    contentColor = LunaColors.OnPrimary,
                ),
            ) {
                PlayIcon(tint = LunaColors.OnPrimary, modifier = Modifier.size(14.dp))
                Spacer(modifier = Modifier.width(8.dp))
                Text(
                    text = "Abrir Tela Android Completa",
                    fontWeight = FontWeight.Bold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            // Grade estilo Moonlight com atalhos rápidos para jogos/apps instalados
            if (host.installedGames.isNotEmpty()) {
                HorizontalDivider(color = LunaColors.CardBorder.copy(alpha = 0.7f))
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        text = "Atalhos Rápidos do Container",
                        style = MaterialTheme.typography.labelMedium,
                        color = LunaColors.TextSecondary,
                        fontWeight = FontWeight.SemiBold,
                    )
                    GameShortcutGrid(
                        games = host.installedGames,
                        onLaunchGame = onLaunchGame,
                    )
                }
            }

            // Ações secundárias discretas
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.End,
            ) {
                TextButton(onClick = onPairOrEdit) {
                    Text(
                        text = if (host.isPaired) "Editar / Reparear" else "Parear PIN / QR",
                        color = LunaColors.Primary,
                        style = MaterialTheme.typography.labelLarge,
                    )
                }
                TextButton(onClick = onRemoveHost) {
                    Text(
                        text = "Remover",
                        color = LunaColors.TextMuted,
                        style = MaterialTheme.typography.labelLarge,
                    )
                }
            }
        }
    }
}

@Composable
private fun RouteBadge(
    activeRoute: ActiveRoute,
    latencyMs: Int?,
    isProbing: Boolean,
) {
    val (bg, fg, label) = when {
        isProbing -> Triple(
            LunaColors.PrimaryMuted,
            LunaColors.Primary,
            "Testando rota...",
        )

        activeRoute == ActiveRoute.Lan -> Triple(
            LunaColors.LanTealBg,
            LunaColors.LanTeal,
            if (latencyMs != null) "LAN • ${latencyMs} ms" else "LAN • Wi-Fi Local",
        )

        activeRoute == ActiveRoute.Tailscale -> Triple(
            LunaColors.TailscaleVioletBg,
            LunaColors.TailscaleViolet,
            if (latencyMs != null) "Tailscale • ${latencyMs} ms" else "Tailscale Remoto",
        )

        else -> Triple(
            LunaColors.DangerRoseBg,
            LunaColors.DangerRose,
            "Offline",
        )
    }

    StatusPill(background = bg, foreground = fg, text = label, dotColor = fg)
}

@Composable
private fun VmStateBadge(vmState: VmRuntimeState) {
    val (bg, fg, label) = when (vmState) {
        VmRuntimeState.Stopped -> Triple(
            LunaColors.SurfaceElevated,
            LunaColors.TextSecondary,
            "Parada — Toque para Acordar",
        )

        VmRuntimeState.Starting -> Triple(
            LunaColors.WarningAmberBg,
            LunaColors.WarningAmber,
            "Acordando Android...",
        )

        VmRuntimeState.RunningVirtualDisplay -> Triple(
            LunaColors.LanTealBg,
            LunaColors.LanTeal,
            "Em Execução",
        )

        VmRuntimeState.Streaming -> Triple(
            LunaColors.PrimaryMuted,
            LunaColors.Primary,
            "Em Execução • Transmitindo",
        )

        VmRuntimeState.GraceHold -> Triple(
            LunaColors.WarningAmberBg,
            LunaColors.WarningAmber,
            "Aguardando Reconexão",
        )
    }

    StatusPill(background = bg, foreground = fg, text = label, dotColor = fg)
}

@Composable
private fun StatusPill(
    background: Color,
    foreground: Color,
    text: String,
    dotColor: Color,
) {
    Row(
        modifier = Modifier
            .clip(RoundedCornerShape(999.dp))
            .background(background)
            .padding(horizontal = 10.dp, vertical = 5.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Box(
            modifier = Modifier
                .size(7.dp)
                .clip(CircleShape)
                .background(dotColor),
        )
        Text(
            text = text,
            color = foreground,
            style = MaterialTheme.typography.labelSmall,
            fontWeight = FontWeight.SemiBold,
            maxLines = 1,
        )
    }
}

@Composable
private fun EndpointRow(
    label: String,
    address: String,
    latencyMs: Int?,
    highlight: Boolean,
    accent: Color,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            text = "$label: $address",
            style = MaterialTheme.typography.bodySmall,
            color = if (highlight) LunaColors.TextPrimary else LunaColors.TextMuted,
            fontWeight = if (highlight) FontWeight.Medium else FontWeight.Normal,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
        if (latencyMs != null) {
            Text(
                text = "$latencyMs ms",
                style = MaterialTheme.typography.labelSmall,
                color = accent,
                fontWeight = FontWeight.SemiBold,
            )
        }
    }
}

@Composable
private fun GameShortcutGrid(
    games: List<InstalledGameEntry>,
    onLaunchGame: (InstalledGameEntry) -> Unit,
) {
    val rows = games.chunked(3)
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        rows.forEach { rowItems ->
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                rowItems.forEach { game ->
                    GameShortcutTile(
                        game = game,
                        onClick = { onLaunchGame(game) },
                        modifier = Modifier.weight(1f),
                    )
                }
                repeat(3 - rowItems.size) {
                    Spacer(modifier = Modifier.weight(1f))
                }
            }
        }
    }
}

@Composable
private fun GameShortcutTile(
    game: InstalledGameEntry,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val accent = Color(game.accentColorHex)
    val monogram = game.displayName
        .split(' ')
        .filter { it.isNotBlank() }
        .take(2)
        .joinToString("") { it.first().uppercaseChar().toString() }
        .ifEmpty { "AP" }

    Column(
        modifier = modifier
            .clip(RoundedCornerShape(12.dp))
            .background(LunaColors.SurfaceElevated)
            .border(1.dp, accent.copy(alpha = 0.28f), RoundedCornerShape(12.dp))
            .clickable(onClick = onClick)
            .padding(10.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(42.dp)
                .clip(RoundedCornerShape(8.dp))
                .background(
                    Brush.linearGradient(
                        colors = listOf(
                            accent.copy(alpha = 0.42f),
                            accent.copy(alpha = 0.14f),
                        ),
                    ),
                ),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = monogram,
                color = LunaColors.TextPrimary,
                fontWeight = FontWeight.ExtraBold,
                fontSize = 15.sp,
                letterSpacing = 1.sp,
            )
        }
        Column {
            Text(
                text = game.displayName,
                style = MaterialTheme.typography.labelMedium,
                color = LunaColors.TextPrimary,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = game.category,
                style = MaterialTheme.typography.labelSmall,
                color = LunaColors.TextMuted,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

/**
 * Cartão compacto exibindo um host descoberto via mDNS ainda não salvo no lobby.
 */
@Composable
fun DiscoveredMdnsCard(
    host: DiscoveredHost,
    onPairClick: () -> Unit,
) {
    val isTailscale = NetworkAddressClassifier.isTailscaleIp(host.hostAddress)
    Card(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(14.dp),
        colors = CardDefaults.cardColors(containerColor = LunaColors.SurfaceElevated),
        border = BorderStroke(
            1.dp,
            if (isTailscale) LunaColors.TailscaleViolet.copy(alpha = 0.4f)
            else LunaColors.LanTeal.copy(alpha = 0.35f),
        ),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 14.dp, vertical = 12.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    text = host.serviceName,
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.SemiBold,
                    color = LunaColors.TextPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = buildString {
                        if (host.hostAddress.isNotBlank()) {
                            append(host.hostAddress)
                            append(":")
                            append(host.port)
                        } else {
                            append("Resolvendo endereço mDNS...")
                        }
                        if (!host.gpuName.isNullOrBlank()) {
                            append(" • ")
                            append(host.gpuName)
                        }
                    },
                    style = MaterialTheme.typography.bodySmall,
                    color = LunaColors.TextSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Spacer(modifier = Modifier.width(10.dp))
            Button(
                onClick = onPairClick,
                enabled = host.hostAddress.isNotBlank(),
                shape = RoundedCornerShape(10.dp),
                colors = ButtonDefaults.buttonColors(
                    containerColor = if (isTailscale) LunaColors.TailscaleViolet else LunaColors.LanTeal,
                    contentColor = Color(0xFF0A0F1E),
                ),
            ) {
                Text(text = "Parear", fontWeight = FontWeight.Bold)
            }
        }
    }
}
