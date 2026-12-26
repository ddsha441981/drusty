package com.drusty.app.call

import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import com.drusty.app.MainActivity
import com.drusty.app.R
import com.drusty.app.data.isCallId
import com.drusty.app.notifications.CALL_ONGOING_CHANNEL_ID
import com.drusty.app.notifications.ensureNotificationChannels

/**
 * Keeps call audio (capture + playback) alive while the owner backgrounds the
 * app. Runs as a `microphone` foreground service with a silent ongoing
 * notification that reopens the call screen.
 */
class CallForegroundService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(
        intent: Intent?,
        flags: Int,
        startId: Int,
    ): Int {
        ensureNotificationChannels(applicationContext)
        val call = callFrom(intent)
        val title = call?.title?.takeIf { it.isNotBlank() } ?: getString(R.string.call_title_fallback)
        val body = call?.body?.takeIf { it.isNotBlank() } ?: getString(R.string.call_ongoing_text)
        val notification =
            NotificationCompat
                .Builder(this, CALL_ONGOING_CHANNEL_ID)
                .setSmallIcon(R.drawable.ic_stat_notification)
                .setContentTitle(title)
                .setContentText(body)
                .setContentIntent(openCallPendingIntent(call))
                .setCategory(NotificationCompat.CATEGORY_CALL)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setSilent(true)
                .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
                .build()
        val type =
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
            } else {
                0
            }
        ServiceCompat.startForeground(this, ONGOING_NOTIFICATION_ID, notification, type)
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }

    private fun callFrom(intent: Intent?): CallLaunch? {
        val callSid = intent?.getStringExtra(CallLaunch.EXTRA_CALL_SID)?.takeIf { it.isNotBlank() } ?: return null
        return CallLaunch(
            callSid = callSid,
            callId = intent.getStringExtra(CallLaunch.EXTRA_CALL_ID)?.takeIf { isCallId(it) },
            title = intent.getStringExtra(CallLaunch.EXTRA_TITLE).orEmpty(),
            body = intent.getStringExtra(CallLaunch.EXTRA_BODY).orEmpty(),
        )
    }

    private fun openCallPendingIntent(call: CallLaunch?): PendingIntent {
        val intent =
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
                if (call != null) {
                    action = CallLaunch.ACTION_OPEN_CALL
                    putExtra(CallLaunch.EXTRA_CALL_SID, call.callSid)
                    call.callId?.let { putExtra(CallLaunch.EXTRA_CALL_ID, it) }
                    putExtra(CallLaunch.EXTRA_TITLE, call.title)
                    putExtra(CallLaunch.EXTRA_BODY, call.body)
                }
            }
        return PendingIntent.getActivity(
            this,
            ONGOING_NOTIFICATION_ID,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    companion object {
        /** Ongoing notification id (separate from call/alarm tag hashes). */
        const val ONGOING_NOTIFICATION_ID = 2026

        private const val ACTION_START_CALL = "com.drusty.app.action.SERVICE_START_CALL"

        /** Builds the start intent carrying the deep-link extras for [call]. */
        fun intent(
            context: Context,
            call: CallLaunch,
        ): Intent =
            Intent(context, CallForegroundService::class.java).apply {
                action = ACTION_START_CALL
                putExtra(CallLaunch.EXTRA_CALL_SID, call.callSid)
                call.callId?.let { putExtra(CallLaunch.EXTRA_CALL_ID, it) }
                putExtra(CallLaunch.EXTRA_TITLE, call.title)
                putExtra(CallLaunch.EXTRA_BODY, call.body)
            }
    }
}
