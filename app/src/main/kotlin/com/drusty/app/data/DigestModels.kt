package com.drusty.app.data

import org.json.JSONArray
import org.json.JSONObject
import java.time.LocalDate
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.format.DateTimeParseException

/** Urgency value at or above which a call is "notable" (matches the server digest). */
const val NOTABLE_URGENCY = 2

private const val URGENCY_LOW = 1
private const val URGENCY_HIGH = 3
private const val MAX_NOTABLE_ALIASES = 5
private val HOUR_ONLY_OFFSET = Regex("""[+-]\d{2}$""")

/** One call shown as a digest card (alias-only, masked — never raw numbers). */
data class DigestCall(
    val id: String,
    val alias: String,
    val mode: String,
    val startedAt: String,
    val urgencyMax: Int,
    val summary: String?,
    val actionItems: List<String>,
    val reason: String?,
    val feedback: String?,
)

/** Last feed snapshot persisted for offline viewing. */
data class CachedDigest(
    val calls: List<DigestCall>,
    val fetchedAt: Long,
)

/** Client-computed daily digest banner for one local day. */
data class DailyDigest(
    val date: LocalDate,
    val totalCalls: Int,
    val needingAttention: Int,
    val byMode: Map<String, Int>,
    val notableAliases: List<String>,
)

/** Typed digest/feedback failures. */
sealed interface DigestError {
    /** `401` — the stored session expired. */
    data object Unauthorized : DigestError

    /** Server URL did not parse. */
    data object InvalidUrl : DigestError

    /** Could not reach the server (offline, Tailscale down, timeout). */
    data object Network : DigestError

    /** Unexpected non-2xx status. */
    data class Server(
        val status: Int,
    ) : DigestError
}

/** Result of one feed fetch. */
sealed interface DigestResult {
    data class Success(
        val calls: List<DigestCall>,
        val fetchedAt: Long,
    ) : DigestResult

    data class Failure(
        val error: DigestError,
    ) : DigestResult
}

/** Result of one thumbs feedback post. */
sealed interface FeedbackResult {
    data class Success(
        val rating: String,
    ) : FeedbackResult

    data class Failure(
        val error: DigestError,
    ) : FeedbackResult
}

/** Result of loading the feed, possibly from the offline cache. */
sealed interface DigestLoad {
    data class Fresh(
        val calls: List<DigestCall>,
        val fetchedAt: Long,
    ) : DigestLoad

    data class Cached(
        val calls: List<DigestCall>,
        val fetchedAt: Long,
    ) : DigestLoad

    data class Failure(
        val error: DigestError,
    ) : DigestLoad
}

/** Label for a stored urgency value (`none`/`low`/`medium`/`high`). */
fun urgencyLabel(urgencyMax: Int): String =
    when {
        urgencyMax >= URGENCY_HIGH -> "high"
        urgencyMax >= NOTABLE_URGENCY -> "medium"
        urgencyMax >= URGENCY_LOW -> "low"
        else -> "none"
    }

/**
 * Parses a Postgres `timestamptz::text` value (`2026-12-23 23:07:41.123+00`)
 * into an [OffsetDateTime]; `null` when unparseable.
 */
fun parseServerTimestamp(raw: String): OffsetDateTime? {
    var text = raw.trim().replace(' ', 'T')
    if (HOUR_ONLY_OFFSET.containsMatchIn(text)) text += ":00"
    return try {
        OffsetDateTime.parse(text)
    } catch (ignored: DateTimeParseException) {
        null
    }
}

/** Converts a stored call timestamp to its calendar date in [zone]. */
fun localDateOf(
    startedAt: String,
    zone: ZoneId,
): LocalDate? = parseServerTimestamp(startedAt)?.atZoneSameInstant(zone)?.toLocalDate()

/** Builds the daily digest banner from the feed for [today] in [zone]. */
fun buildDailyDigest(
    calls: List<DigestCall>,
    zone: ZoneId,
    today: LocalDate,
): DailyDigest {
    val todays = calls.filter { localDateOf(it.startedAt, zone) == today }
    val byMode = todays.groupingBy { it.mode }.eachCount().toSortedMap()
    val notable = todays.filter { it.urgencyMax >= NOTABLE_URGENCY }
    return DailyDigest(
        date = today,
        totalCalls = todays.size,
        needingAttention = notable.size,
        byMode = byMode,
        notableAliases = notable.map { it.alias }.take(MAX_NOTABLE_ALIASES),
    )
}

/** Parses one `/calls` JSON item into a [DigestCall]. */
internal fun parseDigestCall(item: JSONObject): DigestCall {
    val actions = item.optJSONArray("action_items") ?: JSONArray()
    val actionItems = (0 until actions.length()).map { index -> actions.getString(index) }
    return DigestCall(
        id = item.getString("id"),
        alias = item.getString("alias"),
        mode = item.getString("mode"),
        startedAt = item.getString("started_at"),
        urgencyMax = item.optInt("urgency_max", 0),
        summary = nullableString(item, "summary"),
        actionItems = actionItems,
        reason = nullableString(item, "reason"),
        feedback = nullableString(item, "feedback"),
    )
}

/** Serializes a [DigestCall] for the offline cache. */
internal fun digestCallJson(call: DigestCall): JSONObject =
    JSONObject()
        .put("id", call.id)
        .put("alias", call.alias)
        .put("mode", call.mode)
        .put("started_at", call.startedAt)
        .put("urgency_max", call.urgencyMax)
        .put("summary", call.summary ?: JSONObject.NULL)
        .put("action_items", JSONArray(call.actionItems))
        .put("reason", call.reason ?: JSONObject.NULL)
        .put("feedback", call.feedback ?: JSONObject.NULL)

private fun nullableString(
    item: JSONObject,
    key: String,
): String? = if (item.isNull(key)) null else item.optString(key).ifEmpty { null }
