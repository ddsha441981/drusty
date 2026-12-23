package com.drusty.app.ui.contacts

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.drusty.app.R
import com.drusty.app.data.ContactRow
import com.drusty.app.data.LABEL_OPTIONS
import com.drusty.app.data.PINNED_MODE_OPTIONS
import com.drusty.app.data.SPAM_LABEL
import com.drusty.app.ui.theme.Spacing
import org.koin.androidx.compose.koinViewModel

private fun hasContactsPermission(context: Context): Boolean =
    ContextCompat.checkSelfPermission(context, Manifest.permission.READ_CONTACTS) ==
        PackageManager.PERMISSION_GRANTED

/** Contacts screen: on-device labels with alias-based server sync. */
@Composable
fun ContactsScreen(
    onBack: () -> Unit,
    viewModel: ContactsViewModel = koinViewModel(),
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    val context = LocalContext.current
    var granted by remember { mutableStateOf(hasContactsPermission(context)) }
    val launcher =
        rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { allowed ->
            granted = allowed
            if (allowed) viewModel.load() else viewModel.onPermissionDenied()
        }
    LaunchedEffect(granted) {
        if (granted) viewModel.load()
    }
    Scaffold { padding ->
        Column(
            modifier =
                Modifier
                    .fillMaxSize()
                    .padding(padding)
                    .padding(Spacing.Md),
        ) {
            TextButton(onClick = onBack) { Text(stringResource(R.string.contacts_back)) }
            Text(
                text = stringResource(R.string.contacts_title),
                style = MaterialTheme.typography.headlineSmall,
            )
            Text(
                text = stringResource(R.string.contacts_privacy_note),
                style = MaterialTheme.typography.bodySmall,
            )
            Spacer(Modifier.height(Spacing.Sm))
            state.error?.let { ContactsErrorText(it) }
            if (!granted) {
                PermissionPrompt(onRequest = { launcher.launch(Manifest.permission.READ_CONTACTS) })
            } else {
                SyncBar(state, onSync = viewModel::sync)
                Spacer(Modifier.height(Spacing.Xs))
                ContactList(
                    contacts = state.contacts,
                    onSaveLabel = viewModel::saveLabel,
                )
            }
        }
    }
}

@Composable
private fun PermissionPrompt(onRequest: () -> Unit) {
    Column {
        Text(
            text = stringResource(R.string.contacts_permission_rationale),
            style = MaterialTheme.typography.bodyMedium,
        )
        Spacer(Modifier.height(Spacing.Sm))
        Button(
            onClick = onRequest,
            modifier = Modifier.fillMaxWidth().heightIn(min = Spacing.TouchTarget),
        ) {
            Text(stringResource(R.string.contacts_permission_button))
        }
    }
}

@Composable
private fun SyncBar(
    state: ContactsUiState,
    onSync: () -> Unit,
) {
    Column {
        val synced = state.syncedCount
        val status =
            when {
                state.isSyncing -> stringResource(R.string.contacts_syncing)
                synced != null -> pluralStringResource(R.plurals.contacts_synced, synced, synced)
                state.contacts.any { it.mapping != null } -> stringResource(R.string.contacts_pending_sync)
                else -> null
            }
        if (status != null) {
            Text(text = status, style = MaterialTheme.typography.bodyMedium)
            Spacer(Modifier.height(Spacing.Xs))
        }
        Button(
            onClick = onSync,
            enabled = !state.isSyncing && state.contacts.any { it.mapping != null },
            modifier = Modifier.fillMaxWidth().heightIn(min = Spacing.TouchTarget),
        ) {
            Text(stringResource(if (state.isSyncing) R.string.contacts_syncing else R.string.contacts_sync_button))
        }
    }
}

@Composable
private fun ContactList(
    contacts: List<ContactRow>,
    onSaveLabel: (String, String?, String?) -> Unit,
) {
    var editing by remember { mutableStateOf<ContactRow?>(null) }
    if (contacts.isEmpty()) {
        Text(
            text = stringResource(R.string.contacts_empty),
            style = MaterialTheme.typography.bodyMedium,
        )
    } else {
        LazyColumn(modifier = Modifier.fillMaxSize()) {
            items(contacts, key = { it.id }) { contact ->
                ContactRowItem(contact) { editing = contact }
            }
        }
    }
    editing?.let { row ->
        LabelDialog(
            row = row,
            onDismiss = { editing = null },
            onSave = { label, pinnedMode ->
                onSaveLabel(row.id, label, pinnedMode)
                editing = null
            },
        )
    }
}

@Composable
private fun ContactRowItem(
    contact: ContactRow,
    onClick: () -> Unit,
) {
    Column(
        modifier =
            Modifier
                .fillMaxWidth()
                .clickable(onClick = onClick)
                .heightIn(min = Spacing.TouchTarget)
                .padding(vertical = Spacing.Xs),
    ) {
        Text(text = contact.displayName, style = MaterialTheme.typography.bodyLarge)
        val mapping = contact.mapping
        val details =
            when {
                mapping == null -> stringResource(R.string.contacts_unlabeled)
                mapping.blocked -> stringResource(R.string.contacts_blocked_label, mapping.label)
                else -> mapping.label
            }
        Text(text = details, style = MaterialTheme.typography.bodySmall)
        val alias = mapping?.alias
        if (alias != null) {
            Text(
                text =
                    stringResource(
                        if (mapping.synced) R.string.contacts_alias_synced else R.string.contacts_alias,
                        alias,
                    ),
                style = MaterialTheme.typography.bodySmall,
            )
        }
    }
}

@Composable
private fun LabelDialog(
    row: ContactRow,
    onDismiss: () -> Unit,
    onSave: (String?, String?) -> Unit,
) {
    var label by remember(row.id) { mutableStateOf(row.mapping?.label) }
    var pinned by remember(row.id) { mutableStateOf(row.mapping?.pinnedMode) }
    val noneLabel = stringResource(R.string.contacts_unlabeled)
    val autoLabel = stringResource(R.string.contacts_pinned_auto)
    val labelOptions = listOf<Pair<String?, String>>(null to noneLabel) + LABEL_OPTIONS.map { it to it }
    val pinnedOptions =
        listOf<Pair<String?, String>>(null to autoLabel) +
            PINNED_MODE_OPTIONS.mapNotNull { mode -> mode?.let { it to it } }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(stringResource(R.string.contacts_edit_title)) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                ChoiceGroup(stringResource(R.string.contacts_label_heading), labelOptions, label) {
                    label = it
                }
                val chosen = label
                Spacer(Modifier.height(Spacing.Sm))
                when {
                    chosen == null -> Unit
                    chosen.equals(SPAM_LABEL, ignoreCase = true) ->
                        Text(
                            text = stringResource(R.string.contacts_spam_note),
                            style = MaterialTheme.typography.bodySmall,
                        )
                    else ->
                        ChoiceGroup(stringResource(R.string.contacts_pinned_heading), pinnedOptions, pinned) {
                            pinned = it
                        }
                }
            }
        },
        confirmButton = {
            TextButton(onClick = { onSave(label, if (label == null) null else pinned) }) {
                Text(stringResource(R.string.contacts_save))
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) { Text(stringResource(R.string.contacts_cancel)) }
        },
    )
}

@Composable
private fun ChoiceGroup(
    title: String,
    options: List<Pair<String?, String>>,
    selected: String?,
    onSelect: (String?) -> Unit,
) {
    Text(text = title, style = MaterialTheme.typography.titleSmall)
    for ((value, text) in options) {
        ChoiceRow(text = text, selected = value == selected) { onSelect(value) }
    }
}

@Composable
private fun ChoiceRow(
    text: String,
    selected: Boolean,
    onClick: () -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth().clickable(onClick = onClick).heightIn(min = Spacing.TouchTarget),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        RadioButton(selected = selected, onClick = null)
        Text(text = text, style = MaterialTheme.typography.bodyMedium)
    }
}

@Composable
private fun ContactsErrorText(error: ContactsUiError) {
    val message =
        when (error) {
            ContactsUiError.PermissionDenied -> stringResource(R.string.error_contacts_permission)
            ContactsUiError.Unauthorized -> stringResource(R.string.error_contacts_unauthorized)
            ContactsUiError.InvalidUrl -> stringResource(R.string.error_contacts_invalid_url)
            ContactsUiError.Network -> stringResource(R.string.error_contacts_network)
            ContactsUiError.LoadFailed -> stringResource(R.string.error_contacts_load_failed)
            is ContactsUiError.Server -> stringResource(R.string.error_contacts_server, error.status)
        }
    Text(
        text = message,
        color = MaterialTheme.colorScheme.error,
        style = MaterialTheme.typography.bodyMedium,
        modifier = Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Assertive },
    )
}
