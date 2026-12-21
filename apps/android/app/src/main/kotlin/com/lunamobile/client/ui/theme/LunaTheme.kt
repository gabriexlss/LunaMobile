package com.lunamobile.client.ui.theme

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

object LunaColors {
    val Background = Color(0xFF090D16)
    val Surface = Color(0xFF111827)
    val SurfaceElevated = Color(0xFF192338)
    val CardBorder = Color(0xFF24324D)

    val Primary = Color(0xFF7C8CFF)
    val PrimaryMuted = Color(0xFF232D54)
    val OnPrimary = Color(0xFF0A0F1E)

    val LanTeal = Color(0xFF2DD4BF)
    val LanTealBg = Color(0xFF103130)

    val TailscaleViolet = Color(0xFFA78BFA)
    val TailscaleVioletBg = Color(0xFF241C42)

    val WarningAmber = Color(0xFFFBBF24)
    val WarningAmberBg = Color(0xFF33260F)

    val DangerRose = Color(0xFFFB7185)
    val DangerRoseBg = Color(0xFF361822)

    val TextPrimary = Color(0xFFEEF2FF)
    val TextSecondary = Color(0xFF94A3B8)
    val TextMuted = Color(0xFF64748B)
}

private val LunaDarkScheme = darkColorScheme(
    primary = LunaColors.Primary,
    onPrimary = LunaColors.OnPrimary,
    primaryContainer = LunaColors.PrimaryMuted,
    onPrimaryContainer = LunaColors.TextPrimary,
    secondary = LunaColors.LanTeal,
    onSecondary = Color(0xFF06201D),
    secondaryContainer = LunaColors.LanTealBg,
    onSecondaryContainer = LunaColors.LanTeal,
    tertiary = LunaColors.TailscaleViolet,
    tertiaryContainer = LunaColors.TailscaleVioletBg,
    background = LunaColors.Background,
    onBackground = LunaColors.TextPrimary,
    surface = LunaColors.Surface,
    onSurface = LunaColors.TextPrimary,
    surfaceVariant = LunaColors.SurfaceElevated,
    onSurfaceVariant = LunaColors.TextSecondary,
    outline = LunaColors.CardBorder,
    error = LunaColors.DangerRose,
)

@Composable
fun LunaMobileTheme(content: @Composable () -> Unit) {
    MaterialTheme(
        colorScheme = LunaDarkScheme,
        content = content,
    )
}
