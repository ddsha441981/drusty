package com.drusty.app.notifications

/** Dispatches a T-048 call action using the saved session. */
interface CallActions {
    /** Performs [action] for [callSid] against the admin API. */
    suspend fun perform(
        baseUrl: String,
        token: String,
        callSid: String,
        callIdHint: String?,
        action: CallAction,
    ): CallActionResult
}
