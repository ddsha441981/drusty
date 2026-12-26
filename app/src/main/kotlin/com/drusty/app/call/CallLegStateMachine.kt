package com.drusty.app.call

/** Connection lifecycle shown by the call screen. */
enum class CallPhase {
    RINGING,
    PREPARING,
    CONNECTED,
    RECONNECTING,
    FAILED,
    ENDED,
}

/** Events that move the VoIP leg between [CallPhase] states. */
sealed interface CallLegEvent {
    /** Owner tapped Answer (or Retry after a failure). */
    data object AnswerRequested : CallLegEvent

    /** LiveKit room connected. */
    data object Connected : CallLegEvent

    /** LiveKit SDK started a transport reconnect. */
    data object Reconnecting : CallLegEvent

    /** LiveKit SDK transport reconnect succeeded. */
    data object Reconnected : CallLegEvent

    /** Token mint or room connect failed for good. */
    data object ConnectFailed : CallLegEvent

    /** Call ended locally or remotely. */
    data object EndRequested : CallLegEvent
}

private val CALL_TRANSITIONS: Map<Pair<CallPhase, CallLegEvent>, CallPhase> =
    mapOf(
        (CallPhase.RINGING to CallLegEvent.AnswerRequested) to CallPhase.PREPARING,
        (CallPhase.FAILED to CallLegEvent.AnswerRequested) to CallPhase.PREPARING,
        (CallPhase.PREPARING to CallLegEvent.Connected) to CallPhase.CONNECTED,
        (CallPhase.RECONNECTING to CallLegEvent.Connected) to CallPhase.CONNECTED,
        (CallPhase.PREPARING to CallLegEvent.Reconnecting) to CallPhase.RECONNECTING,
        (CallPhase.CONNECTED to CallLegEvent.Reconnecting) to CallPhase.RECONNECTING,
        (CallPhase.RECONNECTING to CallLegEvent.Reconnected) to CallPhase.CONNECTED,
        (CallPhase.PREPARING to CallLegEvent.ConnectFailed) to CallPhase.FAILED,
        (CallPhase.CONNECTED to CallLegEvent.ConnectFailed) to CallPhase.FAILED,
        (CallPhase.RECONNECTING to CallLegEvent.ConnectFailed) to CallPhase.FAILED,
    )

/** Pure call-leg state machine: invalid transitions are ignored. */
fun nextCallPhase(
    phase: CallPhase,
    event: CallLegEvent,
): CallPhase =
    when {
        phase == CallPhase.ENDED -> CallPhase.ENDED
        event == CallLegEvent.EndRequested -> CallPhase.ENDED
        else -> CALL_TRANSITIONS[phase to event] ?: phase
    }
