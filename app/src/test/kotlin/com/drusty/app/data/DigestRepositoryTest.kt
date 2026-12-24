package com.drusty.app.data

import kotlinx.coroutines.test.runTest
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.io.IOException

private class FakeDigestCache(
    var cached: CachedDigest? = null,
) : DigestCache {
    override fun load(): CachedDigest? = cached

    override fun save(
        calls: List<DigestCall>,
        fetchedAt: Long,
    ) {
        cached = CachedDigest(calls, fetchedAt)
    }
}

private class DigestFakeSessions(
    var session: Session?,
) : SessionStore {
    override fun load(): Session? = session

    override fun save(session: Session) {
        this.session = session
    }

    override fun clear() {
        session = null
    }
}

class DigestRepositoryTest {
    private lateinit var server: MockWebServer
    private lateinit var cache: FakeDigestCache
    private lateinit var repository: DefaultDigestRepository

    private val call =
        DigestCall(
            id = "11111111-1111-1111-1111-111111111111",
            alias = "CALLER-1",
            mode = "normal",
            startedAt = "2026-12-24 04:00:00+00",
            urgencyMax = 0,
            summary = "Delivery call",
            actionItems = listOf("Call back"),
            reason = "delivery",
            feedback = null,
        )

    private val feedBody =
        """{"calls":[{"id":"${call.id}","call_sid":"CA1","alias":"CALLER-1","mode":"normal",""" +
            """"flow":"screened","started_at":"${call.startedAt}","ended_at":null,""" +
            """"consent_note":"rec","urgency_max":0,"summary":"Delivery call",""" +
            """"action_items":["Call back"],"reason":"delivery","feedback":null}],""" +
            """"total":1,"limit":50,"offset":0}"""

    @Before
    fun setUp() {
        server = MockWebServer()
        server.start()
        cache = FakeDigestCache()
        val baseUrl = server.url("/").toString().trimEnd('/')
        repository =
            DefaultDigestRepository(
                api = DigestApi(OkHttpClient.Builder().retryOnConnectionFailure(false).build()),
                cache = cache,
                sessions = DigestFakeSessions(Session(baseUrl, "tok")),
            )
    }

    @After
    fun tearDown() {
        server.shutdown()
    }

    @Test
    fun freshLoadSavesCache() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(200).setBody(feedBody))
            val result = repository.load()
            assertTrue(result is DigestLoad.Fresh)
            val fresh = result as DigestLoad.Fresh
            assertEquals(listOf(call), fresh.calls)
            val saved = cache.cached
            assertEquals(fresh.calls, saved?.calls)
            assertEquals(fresh.fetchedAt, saved?.fetchedAt)
            assertTrue(fresh.fetchedAt > 0L)
        }

    @Test
    fun networkFailureFallsBackToCachedFeed() =
        runTest {
            cache.cached = CachedDigest(listOf(call), 1234L)
            val offline =
                DefaultDigestRepository(
                    api = DigestApi(OkHttpClient.Builder().addInterceptor { throw IOException("offline") }.build()),
                    cache = cache,
                    sessions = DigestFakeSessions(Session("http://offline.invalid", "tok")),
                )
            val result = offline.load()
            assertEquals(DigestLoad.Cached(listOf(call), 1234L), result)
        }

    @Test
    fun networkFailureWithoutCacheFails() =
        runTest {
            val offline =
                DefaultDigestRepository(
                    api = DigestApi(OkHttpClient.Builder().addInterceptor { throw IOException("offline") }.build()),
                    cache = cache,
                    sessions = DigestFakeSessions(Session("http://offline.invalid", "tok")),
                )
            assertEquals(DigestLoad.Failure(DigestError.Network), offline.load())
        }

    @Test
    fun unauthorizedDoesNotUseCacheAndMissingSessionFails() =
        runTest {
            cache.cached = CachedDigest(listOf(call), 1234L)
            server.enqueue(MockResponse().setResponseCode(401).setBody("""{"error":"unauthorized"}"""))
            assertEquals(DigestLoad.Failure(DigestError.Unauthorized), repository.load())
            val noSession = DefaultDigestRepository(DigestApi(OkHttpClient()), cache, DigestFakeSessions(null))
            assertEquals(DigestLoad.Failure(DigestError.Unauthorized), noSession.load())
            assertEquals(1, server.requestCount)
        }

    @Test
    fun feedbackSuccessUpdatesCachedRow() =
        runTest {
            val other = call.copy(id = "22222222-2222-2222-2222-222222222222", alias = "CALLER-2")
            cache.cached = CachedDigest(listOf(call, other), 1234L)
            server.enqueue(
                MockResponse().setResponseCode(200).setBody("""{"call_id":"${call.id}","rating":"down"}"""),
            )
            val result = repository.sendFeedback(call.id, "down")
            assertEquals(FeedbackResult.Success("down"), result)
            val saved = cache.cached
            assertEquals("down", saved?.calls?.first { it.id == call.id }?.feedback)
            assertNull(saved?.calls?.first { it.id == other.id }?.feedback)
            assertEquals(1234L, saved?.fetchedAt)
            assertEquals("/calls/${call.id}/feedback", server.takeRequest().path)
        }

    @Test
    fun feedbackFailureKeepsCacheUnchanged() =
        runTest {
            cache.cached = CachedDigest(listOf(call), 1234L)
            server.enqueue(MockResponse().setResponseCode(500).setBody("""{"error":"boom"}"""))
            val result = repository.sendFeedback(call.id, "up")
            assertEquals(FeedbackResult.Failure(DigestError.Server(500)), result)
            assertNull(
                cache.cached
                    ?.calls
                    ?.first()
                    ?.feedback,
            )
        }
}
