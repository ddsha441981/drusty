package com.drusty.app.ui.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

private val DrustyTeal = Color(0xFF0F766E)
private val DrustyTealLight = Color(0xFF5EEAD4)
private val DrustyOnTealLight = Color(0xFF00201C)

private val LightColors = lightColorScheme(primary = DrustyTeal, onPrimary = Color.White)
private val DarkColors = darkColorScheme(primary = DrustyTealLight, onPrimary = DrustyOnTealLight)

/** Material3 theme with light/dark schemes; follows the system setting. */
@Composable
fun DrustyTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    MaterialTheme(
        colorScheme = if (darkTheme) DarkColors else LightColors,
        content = content,
    )
}
