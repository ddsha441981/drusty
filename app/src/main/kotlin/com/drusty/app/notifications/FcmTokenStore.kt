package com.drusty.app.notifications

import android.content.Context

/** App-private persistence for the FCM registration token. */
interface FcmTokenStore {
    /** Returns the last saved token, if any. */
    fun load(): String?

    /** Saves a refreshed token. */
    fun save(token: String)
}

/** SharedPreferences-backed token store (app-private storage only). */
class PrefsFcmTokenStore(
    context: Context,
) : FcmTokenStore {
    private val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    override fun load(): String? = prefs.getString(KEY_TOKEN, null)?.takeIf { it.isNotBlank() }

    override fun save(token: String) {
        prefs.edit().putString(KEY_TOKEN, token).apply()
    }

    private companion object {
        const val PREFS_NAME = "drusty_fcm"
        const val KEY_TOKEN = "registration_token"
    }
}
