package com.drusty.app.call

import android.content.Intent
import com.drusty.app.data.isCallId

/** Deep-link payload that opens the call screen for one call. */
data class CallLaunch(
    val callSid: String,
    val callId: String? = null,
    val title: String = "",
    val body: String = "",
) {
    companion object {
        /** Intent action used by call/ongoing notifications to open the call UI. */
        const val ACTION_OPEN_CALL = "com.drusty.app.action.OPEN_CALL"

        const val EXTRA_CALL_SID = "com.drusty.app.extra.CALL_SID"
        const val EXTRA_CALL_ID = "com.drusty.app.extra.CALL_ID"
        const val EXTRA_TITLE = "com.drusty.app.extra.TITLE"
        const val EXTRA_BODY = "com.drusty.app.extra.BODY"

        /** Parses a call-start/notification intent; null for any other intent. */
        fun fromIntent(intent: Intent?): CallLaunch? =
            intent
                ?.takeIf { it.action == ACTION_OPEN_CALL }
                ?.let { openIntent ->
                    val callSid = openIntent.getStringExtra(EXTRA_CALL_SID)?.takeIf { it.isNotBlank() }
                    callSid?.let {
                        CallLaunch(
                            callSid = it,
                            callId = openIntent.getStringExtra(EXTRA_CALL_ID)?.takeIf { id -> isCallId(id) },
                            title = openIntent.getStringExtra(EXTRA_TITLE).orEmpty(),
                            body = openIntent.getStringExtra(EXTRA_BODY).orEmpty(),
                        )
                    }
                }
    }
}
