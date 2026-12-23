package com.drusty.app.data

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId

class DigestModelsTest {
    private fun call(
        id: String,
        alias: String,
        mode: String,
        startedAt: String,
        urgency: Int,
    ): DigestCall =
        DigestCall(
            id = id,
            alias = alias,
            mode = mode,
            startedAt = startedAt,
            urgencyMax = urgency,
            summary = "Summary $id",
            actionItems = listOf("Act"),
            reason = null,
            feedback = null,
        )

    @Test
    fun buildDailyDigestCountsTodaysCallsInZone() {
        val calls =
            listOf(
                call("1", "CALLER-1", "normal", "2026-12-24 04:00:00+00", 0),
                call("2", "CALLER-2", "interview", "2026-12-24 10:00:00+00", 3),
                call("3", "CALLER-3", "normal", "2026-12-23 10:00:00+00", 1),
                call("4", "CALLER-4", "normal", "2026-12-23 18:45:00+00", 0),
                call("5", "CALLER-5", "normal", "2026-12-24 10:00:00+00", 2),
            )
        val ist = buildDailyDigest(calls, ZoneId.of("Asia/Kolkata"), LocalDate.of(2026, 12, 24))
        assertEquals(4, ist.totalCalls)
        assertEquals(2, ist.needingAttention)
        assertEquals(mapOf("interview" to 1, "normal" to 3), ist.byMode)
        assertEquals(listOf("CALLER-2", "CALLER-5"), ist.notableAliases)
        val utc = buildDailyDigest(calls, ZoneId.of("UTC"), LocalDate.of(2026, 12, 24))
        assertEquals(3, utc.totalCalls)
        assertEquals(listOf("CALLER-2", "CALLER-5"), utc.notableAliases)
        val utcPrev = buildDailyDigest(calls, ZoneId.of("UTC"), LocalDate.of(2026, 12, 23))
        assertEquals(2, utcPrev.totalCalls)
        assertEquals(0, utcPrev.needingAttention)
    }

    @Test
    fun parseServerTimestampHandlesPostgresFormat() {
        assertEquals(
            Instant.parse("2026-12-23T23:07:41.123Z"),
            parseServerTimestamp("2026-12-23 23:07:41.123+00")?.toInstant(),
        )
        assertEquals(
            Instant.parse("2026-12-23T23:07:41Z"),
            parseServerTimestamp("2026-12-23 23:07:41+00")?.toInstant(),
        )
        assertNull(parseServerTimestamp("not-a-timestamp"))
    }

    @Test
    fun urgencyLabelMapping() {
        assertEquals("none", urgencyLabel(0))
        assertEquals("low", urgencyLabel(1))
        assertEquals("medium", urgencyLabel(2))
        assertEquals("high", urgencyLabel(3))
        assertEquals("high", urgencyLabel(9))
    }

    @Test
    fun digestCallJsonRoundTrip() {
        val full =
            DigestCall(
                id = "1",
                alias = "CALLER-1",
                mode = "normal",
                startedAt = "2026-12-24 04:00:00+00",
                urgencyMax = 3,
                summary = "Called about a delivery",
                actionItems = listOf("Call back", "Share link"),
                reason = "delivery",
                feedback = "up",
            )
        val minimal = full.copy(id = "2", summary = null, actionItems = emptyList(), reason = null, feedback = null)
        assertEquals(full, parseDigestCall(digestCallJson(full)))
        assertEquals(minimal, parseDigestCall(digestCallJson(minimal)))
        assertEquals(
            minimal,
            parseDigestCall(
                JSONObject(
                    """{"id":"2","alias":"CALLER-1","mode":"normal",""" +
                        """"started_at":"2026-12-24 04:00:00+00","urgency_max":3,""" +
                        """"summary":null,"action_items":[],"reason":null,"feedback":null}""",
                ),
            ),
        )
    }
}
