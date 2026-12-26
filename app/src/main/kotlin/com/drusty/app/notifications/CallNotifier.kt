package com.drusty.app.notifications

import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import androidx.core.app.NotificationCompat
import com.drusty.app.MainActivity
import com.drusty.app.R

/** Builds and posts call/alarm notifications with owner action buttons. */
class CallNotifier(
    private val context: Context,
) {
    /** Shows a call or alarm notification, replacing the same tag for updates. */
    fun show(data: CallNotificationData) {
        ensureNotificationChannels(context)
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        if (!manager.areNotificationsEnabled()) return

        val builder =
            if (data.isAlarm) {
                baseBuilder(ALARM_CHANNEL_ID, data, NotificationCompat.CATEGORY_ALARM)
            } else {
                baseBuilder(CALL_CHANNEL_ID, data, NotificationCompat.CATEGORY_CALL)
            }
        if (data.isCallEvent) addActions(builder, data)
        manager.notify(data.tag, data.notificationId, builder.build())
    }

    /** Replaces the notification body with the action result or error. */
    fun showActionResult(
        tag: String,
        title: String,
        message: String,
    ) {
        ensureNotificationChannels(context)
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        if (!manager.areNotificationsEnabled()) return
        val notification =
            NotificationCompat
                .Builder(context, CALL_CHANNEL_ID)
                .setSmallIcon(R.drawable.ic_stat_notification)
                .setContentTitle(title)
                .setContentText(message)
                .setStyle(NotificationCompat.BigTextStyle().bigText(message))
                .setContentIntent(openAppPendingIntent())
                .setAutoCancel(true)
                .setOnlyAlertOnce(true)
                .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
                .setPriority(NotificationCompat.PRIORITY_DEFAULT)
                .build()
        manager.notify(tag, tag.hashCode(), notification)
    }

    private fun baseBuilder(
        channelId: String,
        data: CallNotificationData,
        category: String,
    ): NotificationCompat.Builder =
        NotificationCompat
            .Builder(context, channelId)
            .setSmallIcon(R.drawable.ic_stat_notification)
            .setContentTitle(data.title)
            .setContentText(data.body)
            .setStyle(NotificationCompat.BigTextStyle().bigText(data.body))
            .setContentIntent(openAppPendingIntent())
            .setCategory(category)
            .setAutoCancel(true)
            .setOnlyAlertOnce(data.update)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setPriority(NotificationCompat.PRIORITY_MAX)

    private fun addActions(
        builder: NotificationCompat.Builder,
        data: CallNotificationData,
    ) {
        for (action in CallAction.entries) {
            val intent = CallActionReceiver.intent(context, data, action)
            val requestCode = (data.tag + action.slug).hashCode()
            val pendingIntent =
                PendingIntent.getBroadcast(
                    context,
                    requestCode,
                    intent,
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
                )
            builder.addAction(R.drawable.ic_stat_notification, context.getString(action.labelRes), pendingIntent)
        }
    }

    private fun openAppPendingIntent(): PendingIntent {
        val intent =
            Intent(context, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            }
        return PendingIntent.getActivity(
            context,
            0,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }
}
