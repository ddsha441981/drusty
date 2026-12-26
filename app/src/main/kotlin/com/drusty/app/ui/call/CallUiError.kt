package com.drusty.app.ui.call

import com.drusty.app.data.VoiceTokenError
import com.drusty.app.notifications.CallActionError

/** Typed call-screen errors, mapped to string resources by the screen. */
sealed interface CallUiError {
    /** Microphone permission denied; owner must grant it in Settings. */
    data object MicPermissionDenied : CallUiError

    /** Stored server URL is invalid. */
    data object InvalidUrl : CallUiError

    /** Session expired; owner must log in again. */
    data object Unauthorized : CallUiError

    /** Call row not found on the server. */
    data object NotFound : CallUiError

    /** Call already ended / not active. */
    data object NotLive : CallUiError

    /** Server has no voice room configured. */
    data object VoiceUnavailable : CallUiError

    /** Unexpected HTTP status from the admin API. */
    data class Server(
        val status: Int,
    ) : CallUiError

    /** Network unreachable (Tailscale down, timeout). */
    data object Network : CallUiError

    /** LiveKit room join failed after retries. */
    data object ConnectFailed : CallUiError
}

/** Maps a T-088 token failure to the call-screen error model. */
internal fun VoiceTokenError.toCallUiError(): CallUiError =
    when (this) {
        VoiceTokenError.InvalidUrl -> CallUiError.InvalidUrl
        VoiceTokenError.Unauthorized -> CallUiError.Unauthorized
        VoiceTokenError.NotFound -> CallUiError.NotFound
        VoiceTokenError.NotActive -> CallUiError.NotLive
        VoiceTokenError.Unconfigured -> CallUiError.VoiceUnavailable
        is VoiceTokenError.Server -> CallUiError.Server(status)
        VoiceTokenError.Network -> CallUiError.Network
    }

/** Maps a T-048 action failure to the call-screen error model. */
internal fun CallActionError.toCallUiError(): CallUiError =
    when (this) {
        CallActionError.InvalidUrl -> CallUiError.InvalidUrl
        CallActionError.Unauthorized -> CallUiError.Unauthorized
        CallActionError.NotFound -> CallUiError.NotFound
        CallActionError.NotLive -> CallUiError.NotLive
        is CallActionError.InvalidState -> CallUiError.NotLive
        is CallActionError.Server -> CallUiError.Server(status)
        CallActionError.Network -> CallUiError.Network
    }

/** True when the server says the call is already over (decline is effectively done). */
internal fun CallActionError.isCallGone(): Boolean =
    this == CallActionError.NotFound ||
        this == CallActionError.NotLive ||
        (this is CallActionError.InvalidState && state == "ended")
