package com.drusty.app.notifications

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import com.drusty.app.R

/** Silent ongoing channel for the active-call foreground service (T-068). */
const val CALL_ONGOING_CHANNEL_ID = "call_ongoing"

/** Creates/updates the incoming-call and ALARMS notification channels. */
fun ensureNotificationChannels(context: Context) {
    val manager = context.getSystemService(NotificationManager::class.java) ?: return
    val calls =
        NotificationChannel(
            CALL_CHANNEL_ID,
            context.getString(R.string.channel_calls_name),
            NotificationManager.IMPORTANCE_HIGH,
        ).apply {
            description = context.getString(R.string.channel_calls_description)
            enableVibration(true)
            lockscreenVisibility = Notification.VISIBILITY_PUBLIC
        }
    val alarms =
        NotificationChannel(
            ALARM_CHANNEL_ID,
            context.getString(R.string.channel_alarms_name),
            NotificationManager.IMPORTANCE_HIGH,
        ).apply {
            description = context.getString(R.string.channel_alarms_description)
            enableVibration(true)
            lockscreenVisibility = Notification.VISIBILITY_PUBLIC
            // Only takes effect while the owner has granted notification-policy access.
            setBypassDnd(true)
        }
    val ongoing =
        NotificationChannel(
            CALL_ONGOING_CHANNEL_ID,
            context.getString(R.string.channel_call_ongoing_name),
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = context.getString(R.string.channel_call_ongoing_description)
            setSound(null, null)
            enableVibration(false)
            setShowBadge(false)
        }
    manager.createNotificationChannel(calls)
    manager.createNotificationChannel(alarms)
    manager.createNotificationChannel(ongoing)
}
