package com.drusty.app.ui.notifications

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.drusty.app.notifications.FcmTokenProvider
import com.drusty.app.notifications.NotificationSettingsGateway
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** UI state for notification permission, DND access, and push token. */
data class NotificationsUiState(
    val notificationsAllowed: Boolean = false,
    val dndAccessGranted: Boolean = false,
    val token: String? = null,
    val tokenBusy: Boolean = false,
)

/** Coordinates permission checks, channel sync, and FCM token display. */
class NotificationsViewModel(
    private val gateway: NotificationSettingsGateway,
    private val tokenProvider: FcmTokenProvider,
) : ViewModel() {
    private val _state = MutableStateFlow(NotificationsUiState())
    val state: StateFlow<NotificationsUiState> = _state.asStateFlow()

    /** Refresh status rows; fetch a token automatically on first screen open. */
    fun onScreenOpen() {
        refresh()
        if (_state.value.token == null) refreshToken()
    }

    /** Re-reads notification permission and DND access after returning to app. */
    fun refresh() {
        gateway.syncChannels()
        _state.update {
            it.copy(
                notificationsAllowed = gateway.notificationsAllowed(),
                dndAccessGranted = gateway.dndAccessGranted(),
                token = it.token ?: tokenProvider.cached(),
            )
        }
    }

    /** Fetches a fresh FCM registration token from Firebase. */
    fun refreshToken() {
        if (_state.value.tokenBusy) return
        _state.update { it.copy(tokenBusy = true) }
        viewModelScope.launch {
            val token = tokenProvider.refresh()
            _state.update { it.copy(token = token, tokenBusy = false) }
        }
    }
}
