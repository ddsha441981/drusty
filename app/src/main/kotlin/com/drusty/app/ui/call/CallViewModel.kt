package com.drusty.app.ui.call

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.drusty.app.call.CallLaunch
import com.drusty.app.call.CallLegEvent
import com.drusty.app.call.CallPhase
import com.drusty.app.call.CallSessionRuntime
import com.drusty.app.call.VoiceLeg
import com.drusty.app.call.VoiceLegEvent
import com.drusty.app.call.VoiceLegFactory
import com.drusty.app.call.nextCallPhase
import com.drusty.app.data.Session
import com.drusty.app.data.SessionStore
import com.drusty.app.data.VoiceTokenResult
import com.drusty.app.data.VoiceTokenSource
import com.drusty.app.data.isPermanent
import com.drusty.app.notifications.CallAction
import com.drusty.app.notifications.CallActionResult
import com.drusty.app.notifications.CallActions
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

private const val MAX_AUTO_RETRIES = 1
private const val RETRY_DELAY_MS = 1000L

/** State rendered by the call screen. */
data class CallUiState(
    val callSid: String = "",
    val title: String = "",
    val body: String = "",
    val phase: CallPhase = CallPhase.RINGING,
    val error: CallUiError? = null,
    val declining: Boolean = false,
)

/**
 * Orchestrates the VoIP takeover leg: T-088 token mint, best-effort T-048
 * accept, LiveKit join, reconnect with a fresh short-lived token, decline and
 * clean end (foreground service + notifications).
 */
class CallViewModel(
    private val tokenSource: VoiceTokenSource,
    private val actions: CallActions,
    private val sessions: SessionStore,
    private val legFactory: VoiceLegFactory,
    private val runtime: CallSessionRuntime,
) : ViewModel() {
    private val _state = MutableStateFlow(CallUiState())

    /** Current call-screen state. */
    val state: StateFlow<CallUiState> = _state.asStateFlow()

    private var spec: CallLaunch? = null
    private var leg: VoiceLeg? = null
    private var workJob: Job? = null
    private var declineJob: Job? = null
    private var autoRetries = 0
    private var userEnded = false
    private var joined = false

    /** Binds the call payload once and starts collecting leg events. */
    fun start(launch: CallLaunch) {
        if (spec != null) return
        spec = launch
        _state.update { it.copy(callSid = launch.callSid, title = launch.title, body = launch.body) }
        val created = legFactory.create()
        leg = created
        viewModelScope.launch {
            created.events.collect { event -> onLegEvent(event) }
        }
    }

    /** Tries to join the call room and start two-way audio. */
    fun answer() {
        val current = _state.value
        val call = spec
        val ringing = current.phase == CallPhase.RINGING || current.phase == CallPhase.FAILED
        if (current.declining || call == null || !ringing) return
        autoRetries = 0
        userEnded = false
        joined = false
        workJob?.cancel()
        _state.update { it.copy(phase = nextCallPhase(it.phase, CallLegEvent.AnswerRequested), error = null) }
        runtime.clearNotification(call.callSid)
        val session = sessions.load()
        if (session == null) {
            terminate(CallLegEvent.ConnectFailed, CallUiError.Unauthorized)
        } else {
            // Best-effort: live gateway control wiring is deferred (L-49); the room join carries audio.
            viewModelScope.launch {
                actions.perform(session.baseUrl, session.sessionToken, call.callSid, call.callId, CallAction.Accept)
            }
            workJob = viewModelScope.launch { connect(session, call) }
        }
    }

    /** Declines a ringing call, or hangs up a live one when already connected. */
    fun decline() {
        val current = _state.value
        val call = spec
        when {
            current.declining || current.phase == CallPhase.ENDED || call == null -> Unit
            current.phase != CallPhase.RINGING && current.phase != CallPhase.FAILED -> hangUp()
            else -> {
                userEnded = true
                workJob?.cancel()
                leg?.disconnect()
                _state.update { it.copy(declining = true, error = null) }
                declineJob?.cancel()
                declineJob =
                    viewModelScope.launch {
                        val session = sessions.load()
                        val outcome =
                            if (session == null) {
                                null
                            } else {
                                actions.perform(
                                    session.baseUrl,
                                    session.sessionToken,
                                    call.callSid,
                                    call.callId,
                                    CallAction.Decline,
                                )
                            }
                        when {
                            session == null -> {
                                userEnded = false
                                _state.update { it.copy(declining = false, error = CallUiError.Unauthorized) }
                            }
                            outcome is CallActionResult.Success ||
                                (outcome is CallActionResult.Failure && outcome.error.isCallGone()) ->
                                terminate(CallLegEvent.EndRequested, null)
                            outcome is CallActionResult.Failure -> {
                                userEnded = false
                                _state.update { it.copy(declining = false, error = outcome.error.toCallUiError()) }
                            }
                            else -> Unit
                        }
                    }
            }
        }
    }

    /** Ends a live/connecting call locally (disconnect room, stop service, clear notification). */
    fun hangUp() {
        if (_state.value.phase != CallPhase.ENDED) terminate(CallLegEvent.EndRequested, null)
    }

    /** Shows the mic-permission error after the system prompt is denied. */
    fun onMicPermissionDenied() {
        if (_state.value.phase != CallPhase.ENDED) {
            _state.update { it.copy(error = CallUiError.MicPermissionDenied) }
        }
    }

    public override fun onCleared() {
        workJob?.cancel()
        declineJob?.cancel()
        leg?.disconnect()
        leg?.release()
        leg = null
        runtime.stopForeground()
        super.onCleared()
    }

    private suspend fun connect(
        session: Session,
        call: CallLaunch,
    ) {
        var running = !userEnded
        while (running) {
            when (val minted = tokenSource.mint(session.baseUrl, session.sessionToken, call.callSid, call.callId)) {
                is VoiceTokenResult.Failure -> {
                    if (minted.error.isPermanent() || autoRetries >= MAX_AUTO_RETRIES) {
                        terminate(CallLegEvent.ConnectFailed, minted.error.toCallUiError())
                        running = false
                    } else {
                        autoRetries += 1
                        _state.update {
                            it.copy(phase = nextCallPhase(it.phase, CallLegEvent.Reconnecting), error = null)
                        }
                        delay(RETRY_DELAY_MS)
                    }
                }
                is VoiceTokenResult.Success -> {
                    runtime.startForeground(call)
                    val ok = leg?.connect(minted.token.url, minted.token.token) ?: false
                    if (userEnded) {
                        running = false
                    } else if (ok) {
                        autoRetries = 0
                        running = false
                    } else if (autoRetries < MAX_AUTO_RETRIES) {
                        autoRetries += 1
                        _state.update { it.copy(phase = nextCallPhase(it.phase, CallLegEvent.Reconnecting)) }
                        delay(RETRY_DELAY_MS)
                    } else {
                        terminate(CallLegEvent.ConnectFailed, CallUiError.ConnectFailed)
                        running = false
                    }
                }
            }
        }
    }

    private fun onLegEvent(event: VoiceLegEvent) {
        val phase = _state.value.phase
        if (phase == CallPhase.ENDED) return
        when (event) {
            VoiceLegEvent.Connected -> {
                autoRetries = 0
                joined = true
                _state.update {
                    it.copy(phase = nextCallPhase(it.phase, CallLegEvent.Connected), error = null)
                }
            }
            VoiceLegEvent.Reconnected -> {
                autoRetries = 0
                joined = true
                _state.update {
                    it.copy(phase = nextCallPhase(it.phase, CallLegEvent.Reconnected), error = null)
                }
            }
            VoiceLegEvent.Reconnecting -> {
                _state.update { it.copy(phase = nextCallPhase(it.phase, CallLegEvent.Reconnecting)) }
            }
            is VoiceLegEvent.Disconnected -> {
                // SDK also fires Disconnected(JOIN_FAILURE) when connect fails; only a
                // disconnect after a successful join is a remote end / reconnect trigger.
                if (joined && (phase == CallPhase.CONNECTED || phase == CallPhase.RECONNECTING)) {
                    handleDisconnected(event.recoverable)
                }
            }
        }
    }

    private fun handleDisconnected(recoverable: Boolean) {
        if (userEnded) return
        joined = false
        if (!recoverable) {
            terminate(CallLegEvent.EndRequested, null)
        } else {
            val call = spec
            val session = sessions.load()
            if (call != null && session != null && autoRetries < MAX_AUTO_RETRIES) {
                autoRetries += 1
                _state.update { it.copy(phase = nextCallPhase(it.phase, CallLegEvent.Reconnecting)) }
                workJob?.cancel()
                workJob =
                    viewModelScope.launch {
                        delay(RETRY_DELAY_MS)
                        connect(session, call)
                    }
            } else {
                terminate(CallLegEvent.ConnectFailed, CallUiError.ConnectFailed)
            }
        }
    }

    private fun terminate(
        event: CallLegEvent,
        error: CallUiError?,
    ) {
        if (event == CallLegEvent.EndRequested) {
            userEnded = true
            workJob?.cancel()
            declineJob?.cancel()
            leg?.disconnect()
            spec?.let { runtime.clearNotification(it.callSid) }
        } else {
            leg?.disconnect()
        }
        runtime.stopForeground()
        _state.update {
            it.copy(phase = nextCallPhase(it.phase, event), declining = false, error = error)
        }
    }
}
