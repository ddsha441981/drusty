package com.drusty.app.ui.call

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.provider.Settings
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.annotation.StringRes
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.drusty.app.R
import com.drusty.app.call.CallLaunch
import com.drusty.app.call.CallPhase
import com.drusty.app.ui.theme.Spacing
import org.koin.androidx.compose.koinViewModel

/** Full-screen VoIP takeover UI: ring, answer/decline, live state, reconnect, end. */
@Composable
fun CallScreen(
    launch: CallLaunch,
    onFinished: () -> Unit,
    viewModel: CallViewModel = koinViewModel(),
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    val context = LocalContext.current
    val permissionLauncher =
        rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            if (granted) viewModel.answer() else viewModel.onMicPermissionDenied()
        }
    LaunchedEffect(launch) { viewModel.start(launch) }
    LaunchedEffect(state.phase) {
        if (state.phase == CallPhase.ENDED) onFinished()
    }
    BackHandler(enabled = state.phase != CallPhase.ENDED) {
        if (state.phase == CallPhase.RINGING) viewModel.decline() else viewModel.hangUp()
    }
    val onAnswer: () -> Unit = {
        val granted =
            ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) ==
                PackageManager.PERMISSION_GRANTED
        if (granted) viewModel.answer() else permissionLauncher.launch(Manifest.permission.RECORD_AUDIO)
    }
    Scaffold { padding ->
        Column(
            modifier =
                Modifier
                    .fillMaxSize()
                    .padding(padding)
                    .padding(Spacing.Lg),
            verticalArrangement = Arrangement.Center,
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            CallHeader(state)
            Spacer(Modifier.height(Spacing.Md))
            CallStatusText(state)
            state.error?.let { error ->
                CallErrorText(error = error, context = context)
            }
            Spacer(Modifier.height(Spacing.Sm))
            Text(
                text = stringResource(R.string.call_mic_note),
                style = MaterialTheme.typography.bodySmall,
                textAlign = TextAlign.Center,
            )
            Spacer(Modifier.height(Spacing.Lg))
            CallActions(
                state = state,
                onAnswer = onAnswer,
                onDecline = viewModel::decline,
                onHangUp = viewModel::hangUp,
            )
        }
    }
}

@Composable
private fun CallHeader(state: CallUiState) {
    val fallbackTitle = stringResource(R.string.call_title_fallback)
    Text(
        text = state.title.ifBlank { fallbackTitle },
        style = MaterialTheme.typography.headlineSmall,
        textAlign = TextAlign.Center,
    )
    if (state.body.isNotBlank()) {
        Spacer(Modifier.height(Spacing.Xs))
        Text(
            text = state.body,
            style = MaterialTheme.typography.bodyLarge,
            textAlign = TextAlign.Center,
        )
    }
}

@Composable
private fun CallStatusText(state: CallUiState) {
    Text(
        text = statusMessage(state.phase),
        style = MaterialTheme.typography.titleMedium,
        modifier = Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Polite },
        textAlign = TextAlign.Center,
    )
}

@Composable
private fun CallErrorText(
    error: CallUiError,
    context: Context,
) {
    Text(
        text = errorMessage(error),
        color = MaterialTheme.colorScheme.error,
        style = MaterialTheme.typography.bodyMedium,
        modifier = Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Assertive },
        textAlign = TextAlign.Center,
    )
    if (error == CallUiError.MicPermissionDenied) {
        CallActionButton(
            labelRes = R.string.call_open_settings,
            onClick = {
                val intent =
                    Intent(
                        Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                        Uri.fromParts("package", context.packageName, null),
                    )
                context.startActivity(intent)
            },
            outlined = true,
        )
    }
}

@Composable
private fun CallActions(
    state: CallUiState,
    onAnswer: () -> Unit,
    onDecline: () -> Unit,
    onHangUp: () -> Unit,
) {
    Column(modifier = Modifier.fillMaxWidth()) {
        val enabled = !state.declining
        when (state.phase) {
            CallPhase.RINGING -> {
                CallActionButton(R.string.call_answer, onAnswer, enabled = enabled)
                Spacer(Modifier.height(Spacing.Sm))
                CallActionButton(R.string.call_decline, onDecline, enabled = enabled, outlined = true)
            }
            CallPhase.PREPARING -> CallActionButton(R.string.call_cancel_connecting, onHangUp, enabled = enabled)
            CallPhase.CONNECTED, CallPhase.RECONNECTING ->
                CallActionButton(R.string.call_end, onHangUp, enabled = enabled)
            CallPhase.FAILED -> {
                CallActionButton(R.string.call_retry, onAnswer, enabled = enabled)
                Spacer(Modifier.height(Spacing.Sm))
                CallActionButton(R.string.call_decline, onDecline, enabled = enabled, outlined = true)
                Spacer(Modifier.height(Spacing.Sm))
                CallActionButton(R.string.call_close, onHangUp, enabled = enabled, outlined = true)
            }
            CallPhase.ENDED -> Unit
        }
    }
}

@Composable
private fun CallActionButton(
    @StringRes labelRes: Int,
    onClick: () -> Unit,
    enabled: Boolean = true,
    outlined: Boolean = false,
) {
    val modifier = Modifier.fillMaxWidth().heightIn(min = Spacing.CallActionHeight)
    if (outlined) {
        OutlinedButton(onClick = onClick, enabled = enabled, modifier = modifier) {
            Text(stringResource(labelRes))
        }
    } else {
        Button(onClick = onClick, enabled = enabled, modifier = modifier) {
            Text(stringResource(labelRes))
        }
    }
}

@Composable
private fun statusMessage(phase: CallPhase): String =
    when (phase) {
        CallPhase.RINGING -> stringResource(R.string.call_status_ringing)
        CallPhase.PREPARING -> stringResource(R.string.call_status_preparing)
        CallPhase.CONNECTED -> stringResource(R.string.call_status_connected)
        CallPhase.RECONNECTING -> stringResource(R.string.call_status_reconnecting)
        CallPhase.FAILED -> stringResource(R.string.call_status_failed)
        CallPhase.ENDED -> stringResource(R.string.call_status_ended)
    }

@Composable
private fun errorMessage(error: CallUiError): String =
    when (error) {
        CallUiError.MicPermissionDenied -> stringResource(R.string.call_error_mic_permission)
        CallUiError.InvalidUrl -> stringResource(R.string.call_error_invalid_url)
        CallUiError.Unauthorized -> stringResource(R.string.call_error_unauthorized)
        CallUiError.NotFound -> stringResource(R.string.call_error_not_found)
        CallUiError.NotLive -> stringResource(R.string.call_error_not_active)
        CallUiError.VoiceUnavailable -> stringResource(R.string.call_error_voice_unavailable)
        is CallUiError.Server -> stringResource(R.string.call_error_server, error.status)
        CallUiError.Network -> stringResource(R.string.call_error_network)
        CallUiError.ConnectFailed -> stringResource(R.string.call_error_connect_failed)
    }
