package com.drusty.app.call

import org.junit.Assert.assertEquals
import org.junit.Test

class CallLegStateMachineTest {
    private data class Case(
        val from: CallPhase,
        val event: CallLegEvent,
        val expected: CallPhase,
    )

    @Test
    fun allowedTransitions() {
        val cases =
            listOf(
                Case(CallPhase.RINGING, CallLegEvent.AnswerRequested, CallPhase.PREPARING),
                Case(CallPhase.FAILED, CallLegEvent.AnswerRequested, CallPhase.PREPARING),
                Case(CallPhase.PREPARING, CallLegEvent.Connected, CallPhase.CONNECTED),
                Case(CallPhase.RECONNECTING, CallLegEvent.Connected, CallPhase.CONNECTED),
                Case(CallPhase.PREPARING, CallLegEvent.Reconnecting, CallPhase.RECONNECTING),
                Case(CallPhase.CONNECTED, CallLegEvent.Reconnecting, CallPhase.RECONNECTING),
                Case(CallPhase.RECONNECTING, CallLegEvent.Reconnected, CallPhase.CONNECTED),
                Case(CallPhase.PREPARING, CallLegEvent.ConnectFailed, CallPhase.FAILED),
                Case(CallPhase.CONNECTED, CallLegEvent.ConnectFailed, CallPhase.FAILED),
                Case(CallPhase.RECONNECTING, CallLegEvent.ConnectFailed, CallPhase.FAILED),
                Case(CallPhase.PREPARING, CallLegEvent.EndRequested, CallPhase.ENDED),
            )
        cases.forEach { case ->
            assertEquals("${case.from} + ${case.event}", case.expected, nextCallPhase(case.from, case.event))
        }
    }

    @Test
    fun invalidTransitionsAreIgnored() {
        val cases =
            listOf(
                Case(CallPhase.RINGING, CallLegEvent.Connected, CallPhase.RINGING),
                Case(CallPhase.RINGING, CallLegEvent.Reconnecting, CallPhase.RINGING),
                Case(CallPhase.RINGING, CallLegEvent.ConnectFailed, CallPhase.RINGING),
                Case(CallPhase.CONNECTED, CallLegEvent.AnswerRequested, CallPhase.CONNECTED),
                Case(CallPhase.PREPARING, CallLegEvent.Reconnected, CallPhase.PREPARING),
                Case(CallPhase.CONNECTED, CallLegEvent.Connected, CallPhase.CONNECTED),
                Case(CallPhase.FAILED, CallLegEvent.Connected, CallPhase.FAILED),
                Case(CallPhase.ENDED, CallLegEvent.Reconnecting, CallPhase.ENDED),
            )
        cases.forEach { case ->
            assertEquals("${case.from} + ${case.event}", case.expected, nextCallPhase(case.from, case.event))
        }
    }

    @Test
    fun endRequestedAlwaysEndsExceptWhenAlreadyEnded() {
        CallPhase.entries.forEach { phase ->
            assertEquals(CallPhase.ENDED, nextCallPhase(phase, CallLegEvent.EndRequested))
            assertEquals(CallPhase.ENDED, nextCallPhase(CallPhase.ENDED, CallLegEvent.AnswerRequested))
        }
    }
}
