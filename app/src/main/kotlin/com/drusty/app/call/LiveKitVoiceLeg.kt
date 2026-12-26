package com.drusty.app.call

import android.content.Context
import io.livekit.android.AudioOptions
import io.livekit.android.AudioType
import io.livekit.android.ConnectOptions
import io.livekit.android.LiveKit
import io.livekit.android.LiveKitOverrides
import io.livekit.android.events.DisconnectReason
import io.livekit.android.events.RoomEvent
import io.livekit.android.room.Room
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.mapNotNull

/**
 * LiveKit Android SDK implementation of [VoiceLeg] (ADR-023). Uses the SDK
 * default call audio stack: `CallAudioType` (MODE_IN_COMMUNICATION,
 * USAGE_VOICE_COMMUNICATION) + `AudioSwitchHandler` (audio focus
 * `AUDIOFOCUS_GAIN`, earpiece/Bluetooth/wired routing, focus release on stop).
 * LiveKit logging stays at its default OFF level so tokens never reach logcat.
 */
class LiveKitVoiceLeg(
    context: Context,
) : VoiceLeg {
    private val room: Room =
        LiveKit.create(
            appContext = context.applicationContext,
            overrides = LiveKitOverrides(audioOptions = AudioOptions(audioOutputType = AudioType.CallAudioType())),
        )

    override val events: Flow<VoiceLegEvent> = room.events.events.mapNotNull(::toVoiceLegEvent)

    override suspend fun connect(
        url: String,
        token: String,
    ): Boolean {
        val result = runCatching { room.connect(url, token, ConnectOptions(audio = true)) }
        currentCoroutineContext().ensureActive()
        return result.isSuccess
    }

    override fun disconnect() {
        room.disconnect()
    }

    override fun release() {
        room.release()
    }
}

/** Creates LiveKit-backed voice legs for call sessions. */
class AndroidVoiceLegFactory(
    context: Context,
) : VoiceLegFactory {
    private val appContext = context.applicationContext

    override fun create(): VoiceLeg = LiveKitVoiceLeg(appContext)
}

private fun toVoiceLegEvent(event: RoomEvent): VoiceLegEvent? =
    when (event) {
        is RoomEvent.Connected -> VoiceLegEvent.Connected
        is RoomEvent.Reconnecting -> VoiceLegEvent.Reconnecting
        is RoomEvent.Reconnected -> VoiceLegEvent.Reconnected
        is RoomEvent.Disconnected -> disconnectedEvent(event.reason)
        else -> null
    }

private fun disconnectedEvent(reason: DisconnectReason): VoiceLegEvent? =
    when (reason) {
        // Our own room.disconnect() call; lifecycle is handled by the ViewModel.
        DisconnectReason.CLIENT_INITIATED -> null
        DisconnectReason.DUPLICATE_IDENTITY,
        DisconnectReason.PARTICIPANT_REMOVED,
        DisconnectReason.ROOM_DELETED,
        DisconnectReason.ROOM_CLOSED,
        DisconnectReason.USER_REJECTED,
        DisconnectReason.USER_UNAVAILABLE,
        DisconnectReason.JOIN_FAILURE,
        -> VoiceLegEvent.Disconnected(recoverable = false)
        else -> VoiceLegEvent.Disconnected(recoverable = true)
    }
