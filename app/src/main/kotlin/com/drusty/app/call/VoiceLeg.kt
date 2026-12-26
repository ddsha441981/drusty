package com.drusty.app.call

import kotlinx.coroutines.flow.Flow

/** SDK-agnostic events emitted by the VoIP media leg. */
sealed interface VoiceLegEvent {
    /** Room joined and audio is flowing. */
    data object Connected : VoiceLegEvent

    /** SDK started reconnecting the transport. */
    data object Reconnecting : VoiceLegEvent

    /** SDK transport reconnect succeeded. */
    data object Reconnected : VoiceLegEvent

    /** Room disconnected; [recoverable] is true when a fresh token retry makes sense. */
    data class Disconnected(
        val recoverable: Boolean,
    ) : VoiceLegEvent
}

/** Minimal abstraction over the voice SDK room (LiveKit in production). */
interface VoiceLeg {
    /** Hot stream of room events; collect before [connect]. */
    val events: Flow<VoiceLegEvent>

    /** Joins [url] with the short-lived [token] and publishes the mic; false on failure. */
    suspend fun connect(
        url: String,
        token: String,
    ): Boolean

    /** Leaves the room synchronously (safe to call repeatedly). */
    fun disconnect()

    /** Releases SDK resources; no further calls after this. */
    fun release()
}

/** Creates one [VoiceLeg] per call session. */
fun interface VoiceLegFactory {
    fun create(): VoiceLeg
}
