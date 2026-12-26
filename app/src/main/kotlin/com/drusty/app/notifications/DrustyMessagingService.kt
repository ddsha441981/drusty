package com.drusty.app.notifications

import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage

/** Receives data-only FCM pushes and posts them as call/alarm notifications. */
class DrustyMessagingService : FirebaseMessagingService() {
    override fun onMessageReceived(message: RemoteMessage) {
        val data = message.data
        val fallbackTitle = message.notification?.title
        val fallbackBody = message.notification?.body
        val parsed = parseCallNotification(data, fallbackTitle, fallbackBody) ?: return
        CallNotifier(this).show(parsed)
    }

    override fun onNewToken(token: String) {
        if (token.isNotBlank()) PrefsFcmTokenStore(this).save(token)
    }
}
