package com.drusty.app.data

/** Digest feed + feedback entry point for the UI layer. */
interface DigestRepository {
    /**
     * Loads the call feed; on a network failure falls back to the last cached
     * feed ([DigestLoad.Cached]) so the screen works offline.
     */
    suspend fun load(): DigestLoad

    /** Posts 👍/👎 for one call and updates the cached feed rating. */
    suspend fun sendFeedback(
        callId: String,
        rating: String,
    ): FeedbackResult
}

/** Default implementation over the digest API and offline cache. */
class DefaultDigestRepository(
    private val api: DigestApi,
    private val cache: DigestCache,
    private val sessions: SessionStore,
) : DigestRepository {
    override suspend fun load(): DigestLoad {
        val session = sessions.load() ?: return DigestLoad.Failure(DigestError.Unauthorized)
        return when (val result = api.fetchCalls(session.baseUrl, session.sessionToken)) {
            is DigestResult.Success -> {
                cache.save(result.calls, result.fetchedAt)
                DigestLoad.Fresh(result.calls, result.fetchedAt)
            }
            is DigestResult.Failure -> cachedFallback(result.error)
        }
    }

    override suspend fun sendFeedback(
        callId: String,
        rating: String,
    ): FeedbackResult {
        val session = sessions.load() ?: return FeedbackResult.Failure(DigestError.Unauthorized)
        val result = api.sendFeedback(session.baseUrl, session.sessionToken, callId, rating)
        if (result is FeedbackResult.Success) {
            updateCachedFeedback(callId, rating)
        }
        return result
    }

    private fun cachedFallback(error: DigestError): DigestLoad {
        val cached = if (error == DigestError.Network) cache.load() else null
        return if (cached != null) {
            DigestLoad.Cached(cached.calls, cached.fetchedAt)
        } else {
            DigestLoad.Failure(error)
        }
    }

    private fun updateCachedFeedback(
        callId: String,
        rating: String,
    ) {
        val cached = cache.load() ?: return
        val updated = cached.calls.map { call -> if (call.id == callId) call.copy(feedback = rating) else call }
        cache.save(updated, cached.fetchedAt)
    }
}
