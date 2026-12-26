package com.drusty.app.ui.notifications

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.drusty.app.R
import com.drusty.app.ui.theme.Spacing
import org.koin.androidx.compose.koinViewModel

private const val TITLE_WEIGHT = 1f

/** Notification permission, DND access, and FCM push token for the owner. */
@Composable
fun NotificationsScreen(
    onBack: () -> Unit,
    viewModel: NotificationsViewModel = koinViewModel(),
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    val context = LocalContext.current
    val permissionLauncher =
        rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
            viewModel.refresh()
        }
    val lifecycleOwner = LocalLifecycleOwner.current
    LaunchedEffect(Unit) { viewModel.onScreenOpen() }
    DisposableEffect(lifecycleOwner) {
        val observer =
            LifecycleEventObserver { _, event ->
                if (event == Lifecycle.Event.ON_RESUME) viewModel.refresh()
            }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }
    Scaffold { padding ->
        Column(
            modifier =
                Modifier
                    .fillMaxSize()
                    .padding(padding)
                    .padding(Spacing.Md)
                    .verticalScroll(rememberScrollState()),
        ) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                TextButton(onClick = onBack) { Text(stringResource(R.string.notifications_back)) }
                Text(
                    text = stringResource(R.string.notifications_title),
                    style = MaterialTheme.typography.headlineSmall,
                    modifier = Modifier.weight(TITLE_WEIGHT),
                )
            }
            Text(
                text = stringResource(R.string.notifications_intro),
                style = MaterialTheme.typography.bodyMedium,
            )
            Spacer(Modifier.height(Spacing.Md))
            NotificationPermissionSection(state, context, permissionLauncher)
            Spacer(Modifier.height(Spacing.Md))
            DndAccessSection(state, context)
            Spacer(Modifier.height(Spacing.Md))
            PushTokenSection(state, context, viewModel::refreshToken)
        }
    }
}

@Composable
private fun NotificationPermissionSection(
    state: NotificationsUiState,
    context: Context,
    launcher: ActivityResultLauncher<String>,
) {
    SectionHeading(stringResource(R.string.notifications_permission_heading))
    StatusLine(
        label = stringResource(R.string.notifications_status_permission),
        allowed = state.notificationsAllowed,
        allowedText = stringResource(R.string.notifications_status_allowed),
        deniedText = stringResource(R.string.notifications_status_denied),
    )
    if (!state.notificationsAllowed) {
        Button(
            onClick = { requestPostNotifications(context, launcher) },
            modifier = Modifier.fillMaxWidth().heightIn(min = Spacing.TouchTarget),
        ) {
            Text(stringResource(R.string.notifications_allow_button))
        }
    }
    Text(
        text = stringResource(R.string.notifications_permission_rationale),
        style = MaterialTheme.typography.bodySmall,
    )
}

@Composable
private fun DndAccessSection(
    state: NotificationsUiState,
    context: Context,
) {
    SectionHeading(stringResource(R.string.notifications_dnd_heading))
    StatusLine(
        label = stringResource(R.string.notifications_status_dnd),
        allowed = state.dndAccessGranted,
        allowedText = stringResource(R.string.notifications_status_allowed),
        deniedText = stringResource(R.string.notifications_status_denied),
    )
    Text(
        text = stringResource(R.string.notifications_dnd_rationale),
        style = MaterialTheme.typography.bodySmall,
    )
    Spacer(Modifier.height(Spacing.Xs))
    OutlinedButton(
        onClick = {
            context.startActivity(Intent(Settings.ACTION_NOTIFICATION_POLICY_ACCESS_SETTINGS))
        },
        modifier = Modifier.fillMaxWidth().heightIn(min = Spacing.TouchTarget),
    ) {
        Text(stringResource(R.string.notifications_dnd_button))
    }
}

@Composable
private fun PushTokenSection(
    state: NotificationsUiState,
    context: Context,
    onRefresh: () -> Unit,
) {
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(state.token) { copied = false }
    SectionHeading(stringResource(R.string.notifications_token_heading))
    Text(
        text = stringResource(R.string.notifications_token_rationale),
        style = MaterialTheme.typography.bodySmall,
    )
    Spacer(Modifier.height(Spacing.Xs))
    Text(
        text = state.token ?: stringResource(R.string.notifications_token_missing),
        style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
        maxLines = 4,
        overflow = TextOverflow.Ellipsis,
        modifier = Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Polite },
    )
    Spacer(Modifier.height(Spacing.Xs))
    Row(modifier = Modifier.fillMaxWidth()) {
        Button(
            onClick = onRefresh,
            enabled = !state.tokenBusy,
            modifier = Modifier.weight(TITLE_WEIGHT).heightIn(min = Spacing.TouchTarget),
        ) {
            Text(
                if (state.tokenBusy) {
                    stringResource(R.string.notifications_token_fetching)
                } else {
                    stringResource(R.string.notifications_token_refresh)
                },
            )
        }
        Spacer(Modifier.width(Spacing.Xs))
        OutlinedButton(
            onClick = {
                val token = state.token ?: return@OutlinedButton
                copyToken(context, token)
                copied = true
            },
            enabled = state.token != null,
            modifier = Modifier.weight(TITLE_WEIGHT).heightIn(min = Spacing.TouchTarget),
        ) {
            Text(
                if (copied) {
                    stringResource(R.string.notifications_token_copied)
                } else {
                    stringResource(R.string.notifications_token_copy)
                },
            )
        }
    }
}

@Composable
private fun SectionHeading(text: String) {
    Text(text = text, style = MaterialTheme.typography.titleMedium)
}

@Composable
private fun StatusLine(
    label: String,
    allowed: Boolean,
    allowedText: String,
    deniedText: String,
) {
    Text(
        text = "$label: ${if (allowed) allowedText else deniedText}",
        style = MaterialTheme.typography.bodyMedium,
    )
}

private fun requestPostNotifications(
    context: Context,
    launcher: ActivityResultLauncher<String>,
) {
    val needsRuntimePermission =
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
    if (needsRuntimePermission) {
        launcher.launch(Manifest.permission.POST_NOTIFICATIONS)
    } else {
        val intent =
            Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
        context.startActivity(intent)
    }
}

private fun copyToken(
    context: Context,
    token: String,
) {
    val clipboard = context.getSystemService(ClipboardManager::class.java) ?: return
    clipboard.setPrimaryClip(ClipData.newPlainText("Drusty FCM token", token))
}
