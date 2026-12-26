package com.drusty.app.call

import android.content.Context
import android.content.Intent
import androidx.core.content.ContextCompat
import com.drusty.app.notifications.CallNotifier

/** Android side effects for a live call: foreground service + notifications. */
interface CallSessionRuntime {
    /** Starts the microphone foreground service for [call]. */
    fun startForeground(call: CallLaunch)

    /** Stops the foreground service (no-op when not running). */
    fun stopForeground()

    /** Cancels incoming-call and alarm notifications for [callSid]. */
    fun clearNotification(callSid: String)
}

/** Default runtime wired to [CallForegroundService] and [CallNotifier]. */
class AndroidCallSessionRuntime(
    context: Context,
) : CallSessionRuntime {
    private val appContext = context.applicationContext

    override fun startForeground(call: CallLaunch) {
        runCatching {
            ContextCompat.startForegroundService(appContext, CallForegroundService.intent(appContext, call))
        }
    }

    override fun stopForeground() {
        appContext.stopService(Intent(appContext, CallForegroundService::class.java))
    }

    override fun clearNotification(callSid: String) {
        CallNotifier(appContext).cancelForCall(callSid)
    }
}
