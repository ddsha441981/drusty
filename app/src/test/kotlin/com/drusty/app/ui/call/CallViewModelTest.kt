package com.drusty.app.ui.call

import com.drusty.app.call.CallLaunch
import com.drusty.app.call.CallPhase
import com.drusty.app.call.CallSessionRuntime
import com.drusty.app.call.VoiceLeg
import com.drusty.app.call.VoiceLegEvent
import com.drusty.app.call.VoiceLegFactory
import com.drusty.app.data.Session
import com.drusty.app.data.SessionStore
import com.drusty.app.data.VoiceToken
import com.drusty.app.data.VoiceTokenError
import com.drusty.app.data.VoiceTokenResult
import com.drusty.app.data.VoiceTokenSource
import com.drusty.app.notifications.CallAction
import com.drusty.app.notifications.CallActionError
import com.drusty.app.notifications.CallActionResult
import com.drusty.app.notifications.CallActions
import com.drusty.app.testing.MainDispatcherRule
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private const val CALL_SID = "CA-test-1"
private const val CALL_ID = "33333333-3333-3333-3333-333333333333"
private const val ROOM_URL = "wss://livekit.example"
private const val SESSION_TOKEN = "sess-tok"

private val launch = CallLaunch(callSid = CALL_SID, callId = CALL_ID, title = "CALLER-1", body = "Incoming call")

private class FakeTokenSource : VoiceTokenSource {
    val results = ArrayDeque<VoiceTokenResult>()
    val callSids = mutableListOf<String>()
    val hints = mutableListOf<String?>()

    override suspend fun mint(
        baseUrl: String,
        token: String,
        callSid: String,
        callIdHint: String?,
    ): VoiceTokenResult {
        callSids += callSid
        hints += callIdHint
        return results.removeFirstOrNull() ?: VoiceTokenResult.Failure(VoiceTokenError.Network)
    }

    fun pushSuccess(label: String) {
        results += VoiceTokenResult.Success(VoiceToken("call-$CALL_SID", label, ROOM_URL, 300))
    }

    fun pushFailure(error: VoiceTokenError) {
        results += VoiceTokenResult.Failure(error)
    }
}

private class FakeActions : CallActions {
    val calls = mutableListOf<CallAction>()
    var result: CallActionResult = CallActionResult.Success("transferring", "applied")

    override suspend fun perform(
        baseUrl: String,
        token: String,
        callSid: String,
        callIdHint: String?,
        action: CallAction,
    ): CallActionResult {
        calls += action
        return result
    }
}

private class FakeSessions(
    var session: Session? = Session("https://server.example", SESSION_TOKEN),
) : SessionStore {
    override fun load(): Session? = session

    override fun save(session: Session) {
        this.session = session
    }

    override fun clear() {
        session = null
    }
}

private class FakeLeg : VoiceLeg {
    private val source = MutableSharedFlow<VoiceLegEvent>(extraBufferCapacity = 16)
    override val events: Flow<VoiceLegEvent> = source
    val connectCalls = mutableListOf<Pair<String, String>>()
    val connectResults = ArrayDeque<Boolean>()
    var emitDuringConnect: VoiceLegEvent? = null
    var disconnectCount = 0
    var releaseCount = 0

    override suspend fun connect(
        url: String,
        token: String,
    ): Boolean {
        connectCalls += url to token
        emitDuringConnect?.let { emit(it) }
        return connectResults.removeFirstOrNull() ?: true
    }

    override fun disconnect() {
        disconnectCount += 1
    }

    override fun release() {
        releaseCount += 1
    }

    fun emit(event: VoiceLegEvent) {
        check(source.tryEmit(event)) { "event buffer overflow" }
    }
}

private class FakeRuntime : CallSessionRuntime {
    val started = mutableListOf<CallLaunch>()
    val cleared = mutableListOf<String>()
    var stopCount = 0

    override fun startForeground(call: CallLaunch) {
        started += call
    }

    override fun stopForeground() {
        stopCount += 1
    }

    override fun clearNotification(callSid: String) {
        cleared += callSid
    }
}

@OptIn(ExperimentalCoroutinesApi::class)
class CallViewModelTest {
    @get:Rule
    val mainDispatcherRule = MainDispatcherRule()

    private val tokens = FakeTokenSource()
    private val actions = FakeActions()
    private val sessions = FakeSessions()
    private val leg = FakeLeg()
    private val runtime = FakeRuntime()
    private val vm =
        CallViewModel(
            tokenSource = tokens,
            actions = actions,
            sessions = sessions,
            legFactory = VoiceLegFactory { leg },
            runtime = runtime,
        )

    private fun vmWithLeg(
        customLeg: FakeLeg,
        customRuntime: FakeRuntime = runtime,
    ): CallViewModel =
        CallViewModel(
            tokenSource = tokens,
            actions = actions,
            sessions = sessions,
            legFactory = VoiceLegFactory { customLeg },
            runtime = customRuntime,
        )

    @Test
    fun answerMintsTokenDispatchesAcceptAndConnects() =
        runTest {
            actions.result = CallActionResult.Failure(CallActionError.NotLive)
            tokens.pushSuccess("tok-1")
            vm.start(launch)
            assertEquals(CallPhase.RINGING, vm.state.value.phase)
            assertEquals("CALLER-1", vm.state.value.title)
            vm.answer()
            assertEquals(CallPhase.PREPARING, vm.state.value.phase)
            assertEquals(listOf(CallAction.Accept), actions.calls)
            assertEquals(listOf(CALL_SID), tokens.callSids)
            assertEquals(listOf<String?>(CALL_ID), tokens.hints)
            assertEquals(listOf(ROOM_URL to "tok-1"), leg.connectCalls)
            assertEquals(listOf(CALL_SID), runtime.cleared)
            assertEquals(1, runtime.started.size)
            assertNull(vm.state.value.error)
            leg.emit(VoiceLegEvent.Connected)
            assertEquals(CallPhase.CONNECTED, vm.state.value.phase)
        }

    @Test
    fun startIsIdempotentAndMicDeniedShowsError() =
        runTest {
            vm.start(launch)
            vm.start(CallLaunch(callSid = "CA-other"))
            assertEquals(CALL_SID, vm.state.value.callSid)
            vm.onMicPermissionDenied()
            assertEquals(CallUiError.MicPermissionDenied, vm.state.value.error)
            assertEquals(CallPhase.RINGING, vm.state.value.phase)
            tokens.pushSuccess("tok-1")
            vm.answer()
            assertNull(vm.state.value.error)
        }

    @Test
    fun answerWithoutSessionFailsUnauthorized() =
        runTest {
            sessions.session = null
            vm.start(launch)
            vm.answer()
            assertEquals(CallUiError.Unauthorized, vm.state.value.error)
            assertEquals(CallPhase.FAILED, vm.state.value.phase)
            assertTrue(tokens.callSids.isEmpty())
            assertTrue(leg.connectCalls.isEmpty())
            assertEquals(1, runtime.stopCount)
        }

    @Test
    fun permanentTokenErrorFailsWithoutRetry() =
        runTest {
            tokens.pushFailure(VoiceTokenError.NotActive)
            vm.start(launch)
            vm.answer()
            advanceUntilIdle()
            assertEquals(CallPhase.FAILED, vm.state.value.phase)
            assertEquals(CallUiError.NotLive, vm.state.value.error)
            assertEquals(1, tokens.callSids.size)
            assertTrue(leg.connectCalls.isEmpty())
            assertTrue(runtime.started.isEmpty())
            assertEquals(1, runtime.stopCount)
        }

    @Test
    fun transientTokenErrorRetriesOnceThenConnects() =
        runTest {
            tokens.pushFailure(VoiceTokenError.Network)
            tokens.pushSuccess("tok-2")
            vm.start(launch)
            vm.answer()
            assertEquals(CallPhase.RECONNECTING, vm.state.value.phase)
            advanceUntilIdle()
            assertEquals(2, tokens.callSids.size)
            assertEquals(listOf(ROOM_URL to "tok-2"), leg.connectCalls)
            assertEquals(CallPhase.RECONNECTING, vm.state.value.phase)
            leg.emit(VoiceLegEvent.Connected)
            assertEquals(CallPhase.CONNECTED, vm.state.value.phase)
        }

    @Test
    fun transientTokenErrorExhaustsRetryAndFails() =
        runTest {
            tokens.pushFailure(VoiceTokenError.Network)
            tokens.pushFailure(VoiceTokenError.Network)
            vm.start(launch)
            vm.answer()
            advanceUntilIdle()
            assertEquals(2, tokens.callSids.size)
            assertEquals(CallPhase.FAILED, vm.state.value.phase)
            assertEquals(CallUiError.Network, vm.state.value.error)
        }

    @Test
    fun sdkJoinFailureDisconnectDuringFailedConnectDoesNotEndCall() =
        runTest {
            tokens.pushSuccess("tok-1")
            tokens.pushSuccess("tok-2")
            leg.connectResults += false
            leg.connectResults += true
            leg.emitDuringConnect = VoiceLegEvent.Disconnected(recoverable = false)
            vm.start(launch)
            vm.answer()
            assertEquals(CallPhase.RECONNECTING, vm.state.value.phase)
            advanceUntilIdle()
            assertEquals(2, tokens.callSids.size)
            assertEquals(listOf(ROOM_URL to "tok-1", ROOM_URL to "tok-2"), leg.connectCalls)
            assertEquals(CallPhase.RECONNECTING, vm.state.value.phase)
            leg.emitDuringConnect = null
            leg.emit(VoiceLegEvent.Connected)
            assertEquals(CallPhase.CONNECTED, vm.state.value.phase)
        }

    @Test
    fun sdkRemoteDisconnectAfterFailedRetryFailsWithConnectFailed() =
        runTest {
            tokens.pushSuccess("tok-1")
            tokens.pushSuccess("tok-2")
            leg.connectResults += false
            leg.connectResults += false
            leg.emitDuringConnect = VoiceLegEvent.Disconnected(recoverable = false)
            vm.start(launch)
            vm.answer()
            advanceUntilIdle()
            assertEquals(2, tokens.callSids.size)
            assertEquals(CallPhase.FAILED, vm.state.value.phase)
            assertEquals(CallUiError.ConnectFailed, vm.state.value.error)
        }

    @Test
    fun failedRoomConnectRetriesWithFreshToken() =
        runTest {
            tokens.pushSuccess("tok-1")
            tokens.pushSuccess("tok-2")
            leg.connectResults += false
            leg.connectResults += true
            vm.start(launch)
            vm.answer()
            assertEquals(CallPhase.RECONNECTING, vm.state.value.phase)
            advanceUntilIdle()
            assertEquals(2, tokens.callSids.size)
            assertEquals(listOf(ROOM_URL to "tok-1", ROOM_URL to "tok-2"), leg.connectCalls)
            assertEquals(2, runtime.started.size)
            leg.emit(VoiceLegEvent.Connected)
            assertEquals(CallPhase.CONNECTED, vm.state.value.phase)
            assertNull(vm.state.value.error)
        }

    @Test
    fun failedRoomConnectTwiceEndsInConnectFailed() =
        runTest {
            tokens.pushSuccess("tok-1")
            tokens.pushSuccess("tok-2")
            leg.connectResults += false
            leg.connectResults += false
            vm.start(launch)
            vm.answer()
            advanceUntilIdle()
            assertEquals(CallPhase.FAILED, vm.state.value.phase)
            assertEquals(CallUiError.ConnectFailed, vm.state.value.error)
            assertEquals(2, leg.connectCalls.size)
        }

    @Test
    fun sdkReconnectEventsTrackPhaseWithoutMintingNewToken() =
        runTest {
            tokens.pushSuccess("tok-1")
            vm.start(launch)
            vm.answer()
            leg.emit(VoiceLegEvent.Connected)
            leg.emit(VoiceLegEvent.Reconnecting)
            assertEquals(CallPhase.RECONNECTING, vm.state.value.phase)
            leg.emit(VoiceLegEvent.Reconnected)
            assertEquals(CallPhase.CONNECTED, vm.state.value.phase)
            assertNull(vm.state.value.error)
            assertEquals(1, tokens.callSids.size)
            assertEquals(1, leg.connectCalls.size)
        }

    @Test
    fun recoverableDisconnectMintsFreshTokenAndReconnects() =
        runTest {
            tokens.pushSuccess("tok-1")
            vm.start(launch)
            vm.answer()
            leg.emit(VoiceLegEvent.Connected)
            tokens.pushSuccess("tok-2")
            leg.emit(VoiceLegEvent.Disconnected(recoverable = true))
            assertEquals(CallPhase.RECONNECTING, vm.state.value.phase)
            advanceUntilIdle()
            assertEquals(2, tokens.callSids.size)
            assertEquals(listOf(ROOM_URL to "tok-1", ROOM_URL to "tok-2"), leg.connectCalls)
            leg.emit(VoiceLegEvent.Connected)
            assertEquals(CallPhase.CONNECTED, vm.state.value.phase)
            assertNull(vm.state.value.error)
        }

    @Test
    fun recoverableDisconnectWhenRetryFailsShowsError() =
        runTest {
            tokens.pushSuccess("tok-1")
            vm.start(launch)
            vm.answer()
            leg.emit(VoiceLegEvent.Connected)
            tokens.pushFailure(VoiceTokenError.Server(503))
            leg.emit(VoiceLegEvent.Disconnected(recoverable = true))
            advanceUntilIdle()
            assertEquals(CallPhase.FAILED, vm.state.value.phase)
            assertEquals(CallUiError.Server(503), vm.state.value.error)
            assertEquals(2, tokens.callSids.size)
        }

    @Test
    fun unrecoverableDisconnectEndsCall() =
        runTest {
            tokens.pushSuccess("tok-1")
            vm.start(launch)
            vm.answer()
            leg.emit(VoiceLegEvent.Connected)
            leg.emit(VoiceLegEvent.Disconnected(recoverable = false))
            assertEquals(CallPhase.ENDED, vm.state.value.phase)
            assertNull(vm.state.value.error)
            assertEquals(1, runtime.stopCount)
            assertEquals(CALL_SID, runtime.cleared.last())
        }

    @Test
    fun declineSuccessClearsEverything() =
        runTest {
            actions.result = CallActionResult.Success("ended", "applied")
            vm.start(launch)
            vm.decline()
            advanceUntilIdle()
            assertEquals(listOf(CallAction.Decline), actions.calls)
            assertEquals(CallPhase.ENDED, vm.state.value.phase)
            assertFalse(vm.state.value.declining)
            assertNull(vm.state.value.error)
            assertTrue(leg.disconnectCount >= 1)
            assertEquals(1, runtime.stopCount)
            assertEquals(listOf(CALL_SID), runtime.cleared)
        }

    @Test
    fun declineOnAlreadyGoneCallEndsCleanly() =
        runTest {
            actions.result = CallActionResult.Failure(CallActionError.NotLive)
            vm.start(launch)
            vm.decline()
            advanceUntilIdle()
            assertEquals(CallPhase.ENDED, vm.state.value.phase)
            assertNull(vm.state.value.error)
        }

    @Test
    fun declineFailureShowsErrorAndAllowsRetry() =
        runTest {
            actions.result = CallActionResult.Failure(CallActionError.Network)
            vm.start(launch)
            vm.decline()
            advanceUntilIdle()
            assertEquals(CallPhase.RINGING, vm.state.value.phase)
            assertFalse(vm.state.value.declining)
            assertEquals(CallUiError.Network, vm.state.value.error)
            assertEquals(listOf(CallAction.Decline), actions.calls)
            actions.result = CallActionResult.Success("ended", "applied")
            vm.decline()
            advanceUntilIdle()
            assertEquals(listOf(CallAction.Decline, CallAction.Decline), actions.calls)
            assertEquals(CallPhase.ENDED, vm.state.value.phase)
            assertNull(vm.state.value.error)
        }

    @Test
    fun hangUpDuringConnectedEndsCallAndIgnoresLateEvents() =
        runTest {
            tokens.pushSuccess("tok-1")
            vm.start(launch)
            vm.answer()
            leg.emit(VoiceLegEvent.Connected)
            vm.hangUp()
            assertEquals(CallPhase.ENDED, vm.state.value.phase)
            assertTrue(leg.disconnectCount >= 1)
            assertEquals(1, runtime.stopCount)
            assertEquals(CALL_SID, runtime.cleared.last())
            leg.emit(VoiceLegEvent.Connected)
            assertEquals(CallPhase.ENDED, vm.state.value.phase)
        }

    @Test
    fun declineDuringConnectedHangsUpLocally() =
        runTest {
            tokens.pushSuccess("tok-1")
            vm.start(launch)
            vm.answer()
            leg.emit(VoiceLegEvent.Connected)
            vm.decline()
            assertEquals(CallPhase.ENDED, vm.state.value.phase)
            assertTrue(actions.calls.contains(CallAction.Accept))
            assertFalse(actions.calls.contains(CallAction.Decline))
            assertEquals(1, runtime.stopCount)
        }

    @Test
    fun onClearedDisconnectsAndReleasesLeg() =
        runTest {
            val otherLeg = FakeLeg()
            val otherRuntime = FakeRuntime()
            val otherVm = vmWithLeg(otherLeg, otherRuntime)
            otherVm.start(launch)
            otherVm.onCleared()
            assertEquals(1, otherLeg.disconnectCount)
            assertEquals(1, otherLeg.releaseCount)
            assertEquals(1, otherRuntime.stopCount)
        }
}
