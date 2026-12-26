package com.drusty.app.notifications

import android.content.Context
import com.drusty.app.BuildConfig
import com.google.firebase.FirebaseApp
import com.google.firebase.FirebaseOptions
import com.google.firebase.messaging.FirebaseMessaging
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlin.coroutines.resume

/** Initializes Firebase from build-time google-services.json values (never committed). */
object FirebaseSetup {
    /** True when the local build carries a real google-services.json config. */
    fun isConfigured(): Boolean =
        BuildConfig.FIREBASE_APP_ID.isNotBlank() &&
            BuildConfig.FIREBASE_API_KEY.isNotBlank() &&
            BuildConfig.FIREBASE_PROJECT_ID.isNotBlank() &&
            BuildConfig.FIREBASE_SENDER_ID.isNotBlank()

    /** Ensures a default FirebaseApp exists; returns false without local config. */
    fun initialize(context: Context): Boolean {
        if (FirebaseApp.getApps(context).isEmpty() && isConfigured()) {
            val options =
                FirebaseOptions
                    .Builder()
                    .setApplicationId(BuildConfig.FIREBASE_APP_ID)
                    .setApiKey(BuildConfig.FIREBASE_API_KEY)
                    .setProjectId(BuildConfig.FIREBASE_PROJECT_ID)
                    .setGcmSenderId(BuildConfig.FIREBASE_SENDER_ID)
                    .setStorageBucket(BuildConfig.FIREBASE_STORAGE_BUCKET)
                    .build()
            FirebaseApp.initializeApp(context, options)
        }
        return FirebaseApp.getApps(context).isNotEmpty()
    }

    /** Fetches the current FCM registration token, or null when unavailable. */
    suspend fun fetchToken(context: Context): String? {
        if (!initialize(context)) return null
        return suspendCancellableCoroutine { continuation ->
            FirebaseMessaging.getInstance().token.addOnCompleteListener { task ->
                if (task.isSuccessful) {
                    continuation.resume(task.result)
                } else {
                    continuation.resume(null)
                }
            }
        }
    }
}
