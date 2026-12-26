package com.drusty.app.notifications

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class CallNotificationDataTest {
    private val callId = "11111111-1111-1111-1111-111111111111"

    @Test
    fun parsesGreetingDataOnlyPush() {
        val data =
            mapOf(
                "title" to "Incoming call — CALLER-1",
                "body" to "Drusty is screening this call",
                "call_sid" to "CA123",
                "call_id" to callId,
                "event" to "call_greeting",
                "update" to "false",
                "channel" to "calls",
                "tag" to "CA123",
            )
        val parsed = parseCallNotification(data) ?: error("expected parsed notification")
        assertEquals("Incoming call — CALLER-1", parsed.title)
        assertEquals("Drusty is screening this call", parsed.body)
        assertEquals("CA123", parsed.callSid)
        assertEquals(callId, parsed.callId)
        assertEquals("call_greeting", parsed.event)
        assertFalse(parsed.update)
        assertFalse(parsed.isAlarm)
        assertTrue(parsed.isCallEvent)
        assertEquals("CA123", parsed.tag)
        assertEquals("CA123".hashCode(), parsed.notificationId)
    }

    @Test
    fun modeDetectedIsUpdateAndUsesSameTag() {
        val data =
            mapOf(
                "title" to "Taking a message — CALLER-1",
                "body" to "Mode: take-message",
                "call_sid" to "CA123",
                "event" to "mode_detected",
                "update" to "true",
                "channel" to "calls",
            )
        val parsed = parseCallNotification(data) ?: error("expected parsed notification")
        assertTrue(parsed.update)
        assertEquals("CA123", parsed.tag)
        assertFalse(parsed.isAlarm)
    }

    @Test
    fun alarmUsesDistinctChannelAndTag() {
        val data =
            mapOf(
                "title" to "Urgency alarm — High",
                "body" to "CALLER-2 needs you now",
                "call_sid" to "CA999",
                "event" to "urgency_alarm",
                "urgency" to "high",
                "channel" to ALARM_CHANNEL_ID,
            )
        val parsed = parseCallNotification(data) ?: error("expected parsed notification")
        assertTrue(parsed.isAlarm)
        assertTrue(parsed.isCallEvent)
        assertEquals("alarms", parsed.channel)
        assertEquals("CA999-alarm", parsed.tag)
        assertFalse(parsed.update)
    }

    @Test
    fun fallsBackToNotificationTitleBodyForForegroundPush() {
        val data = mapOf("call_sid" to "CA5", "event" to "call_greeting")
        val parsed = parseCallNotification(data, "Incoming call", "CALLER-5") ?: error("expected fallback")
        assertEquals("Incoming call", parsed.title)
        assertEquals("CALLER-5", parsed.body)
        assertEquals("CA5", parsed.tag)
    }

    @Test
    fun rejectsMissingRequiredFieldsAndIgnoresBadCallId() {
        assertNull(parseCallNotification(mapOf("title" to "T", "body" to "B")))
        assertNull(parseCallNotification(mapOf("body" to "B", "call_sid" to "CA1")))
        val parsed =
            parseCallNotification(
                mapOf(
                    "title" to "T",
                    "body" to "B",
                    "call_sid" to "CA1",
                    "call_id" to "not-a-uuid",
                    "tag" to "x".repeat(129),
                ),
            ) ?: error("expected parsed notification")
        assertNull(parsed.callId)
        assertEquals("CA1", parsed.tag)
        assertFalse(parsed.isCallEvent)
    }
}
