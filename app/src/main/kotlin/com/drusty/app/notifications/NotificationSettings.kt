package com.drusty.app.notifications

import android.app.NotificationManager
import android.content.Context

/** Read/sync bridge between notification UI and Android notification state. */
interface NotificationSettingsGateway {
    /** True when app notifications are enabled for the owner. */
    fun notificationsAllowed(): Boolean

    /** True when the owner granted Do Not Disturb access to Drusty. */
    fun dndAccessGranted(): Boolean

    /** Creates/updates channels based on current permissions. */
    fun syncChannels()
}

/** Android implementation using NotificationManager. */
class AndroidNotificationSettingsGateway(
    private val context: Context,
) : NotificationSettingsGateway {
    private val manager = context.getSystemService(NotificationManager::class.java)

    override fun notificationsAllowed(): Boolean = manager?.areNotificationsEnabled() == true

    override fun dndAccessGranted(): Boolean = manager?.isNotificationPolicyAccessGranted == true

    override fun syncChannels() {
        ensureNotificationChannels(context)
    }
}
