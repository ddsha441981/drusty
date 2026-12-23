package com.drusty.app.ui.digest

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.drusty.app.data.DailyDigest
import com.drusty.app.data.DigestCall
import com.drusty.app.data.DigestError
import com.drusty.app.data.DigestLoad
import com.drusty.app.data.DigestRepository
import com.drusty.app.data.FeedbackResult
import com.drusty.app.data.buildDailyDigest
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.time.LocalDate
import java.time.ZoneId

/** State rendered by the digest screen. */
data class DigestUiState(
    val calls: List<DigestCall> = emptyList(),
    val daily: DailyDigest? = null,
    val fetchedAt: Long? = null,
    val isCached: Boolean = false,
    val isLoading: Boolean = false,
    val pendingCallId: String? = null,
    val error: DigestError? = null,
    val feedbackError: DigestError? = null,
)

/** Drives the digest screen: feed load (fresh/cached), daily banner, thumbs. */
class DigestViewModel(
    private val repository: DigestRepository,
    private val zone: ZoneId = ZoneId.systemDefault(),
    private val today: () -> LocalDate = { LocalDate.now(zone) },
) : ViewModel() {
    private val _state = MutableStateFlow(DigestUiState())

    /** Current digest screen state. */
    val state: StateFlow<DigestUiState> = _state.asStateFlow()

    /** Loads the feed (fresh, or the last cached feed on a network failure). */
    fun load() {
        if (_state.value.isLoading) return
        _state.update { it.copy(isLoading = true, error = null) }
        viewModelScope.launch {
            when (val result = repository.load()) {
                is DigestLoad.Fresh ->
                    _state.update {
                        it.applyFeed(result.calls, result.fetchedAt, cached = false).copy(isLoading = false)
                    }
                is DigestLoad.Cached ->
                    _state.update {
                        it.applyFeed(result.calls, result.fetchedAt, cached = true).copy(isLoading = false)
                    }
                is DigestLoad.Failure ->
                    _state.update { it.copy(isLoading = false, error = result.error) }
            }
        }
    }

    /** One-tap 👍/👎; posts to the server and updates the row on success. */
    fun rate(
        callId: String,
        rating: String,
    ) {
        if (_state.value.pendingCallId != null) return
        _state.update { it.copy(pendingCallId = callId, feedbackError = null) }
        viewModelScope.launch {
            when (val result = repository.sendFeedback(callId, rating)) {
                is FeedbackResult.Success ->
                    _state.update { current ->
                        val updated =
                            current.calls.map { call ->
                                if (call.id == callId) call.copy(feedback = result.rating) else call
                            }
                        current.copy(calls = updated, pendingCallId = null)
                    }
                is FeedbackResult.Failure ->
                    _state.update { it.copy(pendingCallId = null, feedbackError = result.error) }
            }
        }
    }

    /** Clears the feed error banner. */
    fun clearError() {
        _state.update { it.copy(error = null) }
    }

    private fun DigestUiState.applyFeed(
        calls: List<DigestCall>,
        fetchedAt: Long,
        cached: Boolean,
    ): DigestUiState =
        copy(
            calls = calls,
            daily = buildDailyDigest(calls, zone, today()),
            fetchedAt = fetchedAt,
            isCached = cached,
        )
}
