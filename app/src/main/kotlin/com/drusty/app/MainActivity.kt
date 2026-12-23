package com.drusty.app

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import com.drusty.app.ui.navigation.DrustyNavHost
import com.drusty.app.ui.theme.DrustyTheme

/** Single-activity host for the Compose navigation graph. */
class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        setContent {
            DrustyTheme {
                DrustyNavHost()
            }
        }
    }
}
