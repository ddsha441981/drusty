package com.drusty.app.ui.navigation

import android.net.Uri
import com.drusty.app.call.CallLaunch

/** Navigation route names. */
object Routes {
    const val LOGIN = "login"
    const val HOME = "home"
    const val CONTACTS = "contacts"
    const val DIGEST = "digest"
    const val NOTIFICATIONS = "notifications"
    const val CALL = "call/{callSid}?callId={callId}&title={title}&body={body}"

    const val ARG_CALL_SID = "callSid"
    const val ARG_CALL_ID = "callId"
    const val ARG_TITLE = "title"
    const val ARG_BODY = "body"

    /** Builds the encoded call route for a notification/deep-link [launch]. */
    fun callRoute(launch: CallLaunch): String {
        val callSid = Uri.encode(launch.callSid)
        val callId = Uri.encode(launch.callId.orEmpty())
        val title = Uri.encode(launch.title)
        val body = Uri.encode(launch.body)
        return "call/$callSid?callId=$callId&title=$title&body=$body"
    }
}
