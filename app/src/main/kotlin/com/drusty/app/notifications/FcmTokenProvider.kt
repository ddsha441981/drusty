package com.drusty.app.notifications

import android.content.Context

/** Exposes the device push token to the notification settings screen. */
interface FcmTokenProvider {
    /** Last token saved locally, if any. */
    fun cached(): String?

    /** Fetches a fresh token from Firebase and saves it locally. */
    suspend fun refresh(): String?
}

/** Default provider backed by Firebase Messaging + app-private storage. */
class DefaultFcmTokenProvider(
    private val context: Context,
    private val store: FcmTokenStore,
) : FcmTokenProvider {
    override fun cached(): String? = store.load()

    override suspend fun refresh(): String? {
        val fresh = FirebaseSetup.fetchToken(context)
        if (fresh != null) store.save(fresh)
        return fresh ?: store.load()
    }
}
