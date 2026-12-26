package com.drusty.app.notifications

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import com.drusty.app.R
import com.drusty.app.data.SessionStore
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import org.koin.core.context.GlobalContext

/** Handles notification action taps off the main thread via goAsync. */
class CallActionReceiver : BroadcastReceiver() {
    override fun onReceive(
        context: Context,
        intent: Intent,
    ) {
        val action = CallAction.fromSlug(intent.getStringExtra(EXTRA_ACTION)) ?: return
        val callSid = intent.getStringExtra(EXTRA_CALL_SID) ?: return
        val tag = intent.getStringExtra(EXTRA_TAG) ?: callSid
        val title = intent.getStringExtra(EXTRA_TITLE) ?: context.getString(R.string.app_name)
        val callIdHint = intent.getStringExtra(EXTRA_CALL_ID)
        val pendingResult = goAsync()
        val appContext = context.applicationContext
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        scope.launch {
            try {
                val koin = GlobalContext.get()
                val session = koin.get<SessionStore>().load()
                val result =
                    if (session == null) {
                        CallActionResult.Failure(CallActionError.Unauthorized)
                    } else {
                        koin
                            .get<CallActionApi>()
                            .perform(session.baseUrl, session.sessionToken, callSid, callIdHint, action)
                    }
                CallNotifier(appContext).showActionResult(
                    tag = tag,
                    title = title,
                    message = actionResultMessage(appContext, action, result),
                )
            } finally {
                pendingResult.finish()
                scope.cancel()
            }
        }
    }

    private fun actionResultMessage(
        context: Context,
        action: CallAction,
        result: CallActionResult,
    ): String =
        when (result) {
            is CallActionResult.Success ->
                context.getString(
                    R.string.notification_action_applied,
                    context.getString(action.labelRes),
                    result.state,
                )
            is CallActionResult.Failure ->
                when (val error = result.error) {
                    CallActionError.InvalidUrl -> context.getString(R.string.notification_error_invalid_url)
                    CallActionError.Unauthorized -> context.getString(R.string.notification_error_unauthorized)
                    CallActionError.NotFound -> context.getString(R.string.notification_error_not_found)
                    CallActionError.NotLive -> context.getString(R.string.notification_error_not_live)
                    CallActionError.Network -> context.getString(R.string.notification_error_network)
                    is CallActionError.InvalidState ->
                        context.getString(
                            R.string.notification_error_invalid_state,
                            error.state ?: context.getString(R.string.notification_state_unknown),
                        )
                    is CallActionError.Server ->
                        context.getString(R.string.notification_error_server, error.status)
                }
        }

    companion object {
        private const val EXTRA_ACTION = "com.drusty.app.extra.CALL_ACTION"
        private const val EXTRA_CALL_SID = "com.drusty.app.extra.CALL_SID"
        private const val EXTRA_CALL_ID = "com.drusty.app.extra.CALL_ID"
        private const val EXTRA_TAG = "com.drusty.app.extra.TAG"
        private const val EXTRA_TITLE = "com.drusty.app.extra.TITLE"

        /** Builds the explicit broadcast intent for one notification action button. */
        fun intent(
            context: Context,
            data: CallNotificationData,
            action: CallAction,
        ): Intent =
            Intent(context, CallActionReceiver::class.java).apply {
                putExtra(EXTRA_ACTION, action.slug)
                putExtra(EXTRA_CALL_SID, data.callSid)
                putExtra(EXTRA_CALL_ID, data.callId)
                putExtra(EXTRA_TAG, data.tag)
                putExtra(EXTRA_TITLE, data.title)
            }
    }
}
