package com.drusty.app.ui.digest

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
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
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.drusty.app.R
import com.drusty.app.data.DailyDigest
import com.drusty.app.data.DigestCall
import com.drusty.app.data.DigestError
import com.drusty.app.data.NOTABLE_URGENCY
import com.drusty.app.data.parseServerTimestamp
import com.drusty.app.data.urgencyLabel
import com.drusty.app.ui.theme.Spacing
import org.koin.androidx.compose.koinViewModel
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale

private const val COLLAPSED_SUMMARY_LINES = 2
private const val TITLE_WEIGHT = 1f

private fun formatTime(raw: String): String =
    parseServerTimestamp(raw)
        ?.atZoneSameInstant(ZoneId.systemDefault())
        ?.format(DateTimeFormatter.ofPattern("d MMM, HH:mm", Locale.getDefault())) ?: raw

/** Digest screen: daily banner + call cards with summaries and one-tap thumbs. */
@Composable
fun DigestScreen(
    onBack: () -> Unit,
    viewModel: DigestViewModel = koinViewModel(),
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    LaunchedEffect(Unit) { viewModel.load() }
    Scaffold { padding ->
        Column(
            modifier =
                Modifier
                    .fillMaxSize()
                    .padding(padding)
                    .padding(Spacing.Md),
        ) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                TextButton(onClick = onBack) { Text(stringResource(R.string.digest_back)) }
                Text(
                    text = stringResource(R.string.digest_title),
                    style = MaterialTheme.typography.headlineSmall,
                    modifier = Modifier.weight(TITLE_WEIGHT),
                )
                TextButton(onClick = viewModel::load) { Text(stringResource(R.string.digest_refresh)) }
            }
            val banner = state.daily
            if (banner != null) {
                DigestBanner(banner, state.isCached, state.fetchedAt)
                Spacer(Modifier.height(Spacing.Sm))
            }
            state.error?.let { DigestErrorText(it) }
            state.feedbackError?.let { DigestErrorText(it) }
            if (state.isLoading && state.calls.isEmpty()) {
                Text(
                    text = stringResource(R.string.digest_loading),
                    style = MaterialTheme.typography.bodyMedium,
                )
            } else {
                DigestList(state.calls, state.pendingCallId, viewModel::rate)
            }
        }
    }
}

@Composable
private fun DigestBanner(
    daily: DailyDigest,
    isCached: Boolean,
    fetchedAt: Long?,
) {
    Column(modifier = Modifier.fillMaxWidth()) {
        Text(
            text =
                stringResource(R.string.digest_today_title) + " · " +
                    daily.date.format(DateTimeFormatter.ofPattern("EEE, d MMM", Locale.getDefault())),
            style = MaterialTheme.typography.titleMedium,
        )
        if (daily.totalCalls == 0) {
            Text(text = stringResource(R.string.digest_no_calls), style = MaterialTheme.typography.bodyMedium)
        } else {
            val callsText = pluralStringResource(R.plurals.digest_calls_count, daily.totalCalls, daily.totalCalls)
            val attentionText =
                pluralStringResource(R.plurals.digest_attention_count, daily.needingAttention, daily.needingAttention)
            Text(text = "$callsText · $attentionText", style = MaterialTheme.typography.bodyMedium)
            val modes = daily.byMode.entries.joinToString(" · ") { (mode, count) -> "$mode $count" }
            if (modes.isNotEmpty()) {
                Text(text = modes, style = MaterialTheme.typography.bodySmall)
            }
            if (daily.notableAliases.isNotEmpty()) {
                Text(
                    text = stringResource(R.string.digest_notable, daily.notableAliases.joinToString(", ")),
                    style = MaterialTheme.typography.bodySmall,
                )
            }
        }
        if (isCached) {
            val stamp = fetchedAt?.let { formatTime(Instant.ofEpochMilli(it).toString()) }.orEmpty()
            Text(
                text = stringResource(R.string.digest_cached_banner, stamp),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error,
            )
        }
    }
}

@Composable
private fun DigestErrorText(error: DigestError) {
    val message =
        when (error) {
            DigestError.Unauthorized -> stringResource(R.string.error_contacts_unauthorized)
            DigestError.InvalidUrl -> stringResource(R.string.error_contacts_invalid_url)
            DigestError.Network -> stringResource(R.string.error_contacts_network)
            is DigestError.Server -> stringResource(R.string.error_digest_server, error.status)
        }
    Text(
        text = message,
        color = MaterialTheme.colorScheme.error,
        style = MaterialTheme.typography.bodyMedium,
        modifier = Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Assertive },
    )
}

@Composable
private fun DigestList(
    calls: List<DigestCall>,
    pendingCallId: String?,
    onRate: (String, String) -> Unit,
) {
    var expandedId by remember { mutableStateOf<String?>(null) }
    LazyColumn(modifier = Modifier.fillMaxSize()) {
        items(calls, key = { it.id }) { call ->
            DigestCallCard(
                call = call,
                expanded = call.id == expandedId,
                pending = call.id == pendingCallId,
                onClick = { expandedId = if (expandedId == call.id) null else call.id },
                onRate = { rating -> onRate(call.id, rating) },
            )
        }
    }
}

@Composable
private fun DigestCallCard(
    call: DigestCall,
    expanded: Boolean,
    pending: Boolean,
    onClick: () -> Unit,
    onRate: (String) -> Unit,
) {
    Column(
        modifier = Modifier.fillMaxWidth().clickable(onClick = onClick).padding(vertical = Spacing.Sm),
    ) {
        DigestCallHeader(call)
        Spacer(Modifier.height(Spacing.Xs))
        val summary = call.summary
        if (summary == null) {
            Text(
                text = stringResource(R.string.digest_summary_pending),
                style = MaterialTheme.typography.bodyMedium,
            )
        } else {
            Text(
                text = summary,
                style = MaterialTheme.typography.bodyMedium,
                maxLines = if (expanded) Int.MAX_VALUE else COLLAPSED_SUMMARY_LINES,
                overflow = TextOverflow.Ellipsis,
            )
        }
        if (expanded) {
            DigestCallDetails(call)
        }
        Spacer(Modifier.height(Spacing.Xs))
        DigestThumbs(call, pending, onRate)
        HorizontalDivider()
    }
}

@Composable
private fun DigestCallHeader(call: DigestCall) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Column(modifier = Modifier.weight(TITLE_WEIGHT)) {
            Text(text = call.alias, style = MaterialTheme.typography.titleMedium)
            Text(
                text = "${call.mode} · ${formatTime(call.startedAt)}",
                style = MaterialTheme.typography.bodySmall,
            )
        }
        if (call.urgencyMax >= NOTABLE_URGENCY) {
            Text(
                text = stringResource(R.string.digest_urgent_badge, urgencyLabel(call.urgencyMax)),
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.labelMedium,
            )
        }
    }
}

@Composable
private fun DigestCallDetails(call: DigestCall) {
    Column(modifier = Modifier.fillMaxWidth()) {
        if (call.actionItems.isNotEmpty()) {
            Spacer(Modifier.height(Spacing.Xs))
            Text(
                text = stringResource(R.string.digest_action_items_heading),
                style = MaterialTheme.typography.titleSmall,
            )
            for (item in call.actionItems) {
                Text(
                    text = stringResource(R.string.digest_action_item, item),
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
        }
        val reason = call.reason
        if (reason != null) {
            Spacer(Modifier.height(Spacing.Xs))
            Text(
                text = stringResource(R.string.digest_reason, reason),
                style = MaterialTheme.typography.bodySmall,
            )
        }
    }
}

@Composable
private fun DigestThumbs(
    call: DigestCall,
    pending: Boolean,
    onRate: (String) -> Unit,
) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        val rating = call.feedback
        if (rating == "up") {
            Button(onClick = { onRate("up") }, enabled = !pending) {
                Text(stringResource(R.string.digest_feedback_up))
            }
        } else {
            TextButton(onClick = { onRate("up") }, enabled = !pending) {
                Text(stringResource(R.string.digest_feedback_up))
            }
        }
        if (rating == "down") {
            Button(onClick = { onRate("down") }, enabled = !pending) {
                Text(stringResource(R.string.digest_feedback_down))
            }
        } else {
            TextButton(onClick = { onRate("down") }, enabled = !pending) {
                Text(stringResource(R.string.digest_feedback_down))
            }
        }
        if (pending) {
            Text(
                text = stringResource(R.string.digest_feedback_saving),
                style = MaterialTheme.typography.bodySmall,
            )
        }
    }
}
