package com.oxideplay.client.ui.theme

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

private val DarkPalette = darkColorScheme(
    primary = Color(0xFF4CD6B0),
    onPrimary = Color(0xFF00382B),
    primaryContainer = Color(0xFF0F4D3F),
    onPrimaryContainer = Color(0xFFC2FBE8),
    secondary = Color(0xFF8AB4F8),
    onSecondary = Color(0xFF072E6B),
    secondaryContainer = Color(0xFF1F3861),
    onSecondaryContainer = Color(0xFFD6E4FF),
    tertiary = Color(0xFFF6A654),
    background = Color(0xFF0C0F16),
    onBackground = Color(0xFFE7ECF5),
    surface = Color(0xFF141824),
    onSurface = Color(0xFFE7ECF5),
    surfaceVariant = Color(0xFF1E2436),
    onSurfaceVariant = Color(0xFFA7B1C6),
    outline = Color(0xFF313B54),
    error = Color(0xFFFF6E6E),
)

private val LightPalette = lightColorScheme(
    primary = Color(0xFF0B7A5F),
    onPrimary = Color.White,
    primaryContainer = Color(0xFFC2FBE8),
    onPrimaryContainer = Color(0xFF002117),
    secondary = Color(0xFF2858B5),
    background = Color(0xFFF5F7FB),
    surface = Color.White,
    surfaceVariant = Color(0xFFE6EBF5),
)

@Composable
fun OxidePlayTheme(
    darkTheme: Boolean = true,
    content: @Composable () -> Unit,
) {
    MaterialTheme(
        colorScheme = if (darkTheme) DarkPalette else LightPalette,
        typography = Typography(),
        content = content,
    )
}
