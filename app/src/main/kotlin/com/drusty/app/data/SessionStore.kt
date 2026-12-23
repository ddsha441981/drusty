package com.drusty.app.data

import android.content.Context

/** A logged-in server session: base URL + panel session token (never the password). */
data class Session(
    val baseUrl: String,
    val sessionToken: String,
)

/** App-private persistence for the current [Session]. */
interface SessionStore {
    fun load(): Session?

    fun save(session: Session)

    fun clear()
}

/** SharedPreferences-backed store; the token lives in app-private storage only. */
class PrefsSessionStore(
    context: Context,
) : SessionStore {
    private val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    override fun load(): Session? {
        val baseUrl = prefs.getString(KEY_BASE_URL, null)
        val token = prefs.getString(KEY_SESSION_TOKEN, null)
        return if (baseUrl.isNullOrBlank() || token.isNullOrBlank()) null else Session(baseUrl, token)
    }

    override fun save(session: Session) {
        prefs
            .edit()
            .putString(KEY_BASE_URL, session.baseUrl)
            .putString(KEY_SESSION_TOKEN, session.sessionToken)
            .apply()
    }

    override fun clear() {
        prefs
            .edit()
            .remove(KEY_BASE_URL)
            .remove(KEY_SESSION_TOKEN)
            .apply()
    }

    private companion object {
        const val PREFS_NAME = "drusty_session"
        const val KEY_BASE_URL = "base_url"
        const val KEY_SESSION_TOKEN = "session_token"
    }
}
