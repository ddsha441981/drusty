package com.drusty.app

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.runtime.mutableStateOf
import com.drusty.app.call.CallLaunch
import com.drusty.app.ui.navigation.DrustyNavHost
import com.drusty.app.ui.theme.DrustyTheme

/** Single-activity host for the Compose navigation graph and call deep links. */
class MainActivity : ComponentActivity() {
    private val pendingCall = mutableStateOf<CallLaunch?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        pendingCall.value = CallLaunch.fromIntent(intent)
        setContent {
            DrustyTheme {
                DrustyNavHost(
                    pendingCall = pendingCall.value,
                    onPendingCallConsumed = { pendingCall.value = null },
                )
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        CallLaunch.fromIntent(intent)?.let { pendingCall.value = it }
    }
}
