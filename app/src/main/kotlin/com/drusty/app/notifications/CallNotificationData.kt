package com.drusty.app.notifications

import androidx.annotation.StringRes
import com.drusty.app.R

/** Notification channel id for urgency alarms (matches T-053 payload). */
const val ALARM_CHANNEL_ID = "alarms"

/** Notification channel id for incoming call alerts. */
const val CALL_CHANNEL_ID = "calls"

private const val EVENT_CALL_GREETING = "call_greeting"
private const val EVENT_MODE_DETECTED = "mode_detected"
private const val EVENT_URGENCY_ALARM = "urgency_alarm"
private const val MAX_TAG_CHARS = 128
private val UUID_PATTERN = Regex("^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$")

/** Owner action from a call notification, mapped to its T-048 endpoint slug. */
enum class CallAction(
    val slug: String,
    @StringRes val labelRes: Int,
) {
    Accept("accept", R.string.notification_action_accept),
    TakeMessage("take-message", R.string.notification_action_message),
    Decline("decline", R.string.notification_action_decline),
    ;

    companion object {
        /** Parses an endpoint/action slug from a notification intent. */
        fun fromSlug(slug: String?): CallAction? = entries.firstOrNull { it.slug == slug }
    }
}

/** Returns true when the value looks like a database call id (UUID). */
internal fun isCallId(value: String?): Boolean = value != null && UUID_PATTERN.matches(value)

/**
 * Parsed data-only FCM push. Only alias/label/masked copy from the server is
 * shown — the app never logs or uploads raw caller numbers.
 */
data class CallNotificationData(
    val title: String,
    val body: String,
    val callSid: String,
    val callId: String?,
    val event: String,
    val update: Boolean,
    val channel: String?,
    val tag: String,
) {
    /** Urgency alarms use the separate ALARMS channel and distinct tag. */
    val isAlarm: Boolean
        get() = channel == ALARM_CHANNEL_ID || event == EVENT_URGENCY_ALARM

    /** Call events carry Accept/Message/Decline actions; digest pushes do not. */
    val isCallEvent: Boolean
        get() = event == EVENT_CALL_GREETING || event == EVENT_MODE_DETECTED || event == EVENT_URGENCY_ALARM

    /** Stable notification id so a ModeDetected update replaces the same row. */
    val notificationId: Int
        get() = tag.hashCode()
}

/**
 * Parses a data-only FCM payload into a notification model. `title`/`body`
 * live in `data` (T-069 renderer); fallbacks cover foreground notification
 * payloads. Returns null when required fields are missing.
 */
fun parseCallNotification(
    data: Map<String, String>,
    fallbackTitle: String? = null,
    fallbackBody: String? = null,
): CallNotificationData? {
    val title = data["title"]?.takeIf { it.isNotBlank() } ?: fallbackTitle?.takeIf { it.isNotBlank() }
    val body = data["body"]?.takeIf { it.isNotBlank() } ?: fallbackBody?.takeIf { it.isNotBlank() }
    val callSid = data["call_sid"]?.takeIf { it.isNotBlank() }
    if (title == null || body == null || callSid == null) return null
    val event = data["event"].orEmpty()
    val alarm = data["channel"] == ALARM_CHANNEL_ID || event == EVENT_URGENCY_ALARM
    val eventTag = if (alarm) "$callSid-alarm" else callSid
    val tag = data["tag"]?.takeIf { it.isNotBlank() && it.length <= MAX_TAG_CHARS } ?: eventTag
    val callId = data["call_id"]?.takeIf { isCallId(it) }
    return CallNotificationData(
        title = title,
        body = body,
        callSid = callSid,
        callId = callId,
        event = event,
        update = data["update"] == "true" || event == EVENT_MODE_DETECTED,
        channel = data["channel"]?.takeIf { it.isNotBlank() },
        tag = tag,
    )
}
