package com.drusty.app.data

import kotlinx.coroutines.test.runTest
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.io.IOException

class DigestApiTest {
    private lateinit var server: MockWebServer
    private lateinit var api: DigestApi

    @Before
    fun setUp() {
        server = MockWebServer()
        server.start()
        api = DigestApi(OkHttpClient.Builder().retryOnConnectionFailure(false).build())
    }

    @After
    fun tearDown() {
        server.shutdown()
    }

    private fun baseUrl(): String = server.url("/").toString().trimEnd('/')

    private val feedBody =
        """{"calls":[""" +
            """{"id":"11111111-1111-1111-1111-111111111111","call_sid":"CA1","alias":"CALLER-1",""" +
            """"mode":"normal","flow":"screened","started_at":"2026-12-24 04:00:00+00","ended_at":null,""" +
            """"consent_note":"This call is recorded","urgency_max":0,"summary":null,""" +
            """"action_items":[],"reason":null,"feedback":null},""" +
            """{"id":"22222222-2222-2222-2222-222222222222","call_sid":"CA2","alias":"CALLER-2",""" +
            """"mode":"interview","flow":"screened","started_at":"2026-12-24 10:00:00+00","ended_at":null,""" +
            """"consent_note":"This call is recorded","urgency_max":3,"summary":"Called about interview",""" +
            """"action_items":["Send resume","Share JD"],"reason":"job","feedback":"up"}],""" +
            """"total":2,"limit":50,"offset":0}"""

    @Test
    fun fetchCallsParsesFeedAndSendsCookie() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(200).setBody(feedBody))
            val result = api.fetchCalls(baseUrl(), "tok-digest")
            assertTrue(result is DigestResult.Success)
            val success = result as DigestResult.Success
            assertEquals(2, success.calls.size)
            val first = success.calls[0]
            assertEquals("11111111-1111-1111-1111-111111111111", first.id)
            assertEquals("CALLER-1", first.alias)
            assertEquals("normal", first.mode)
            assertEquals("2026-12-24 04:00:00+00", first.startedAt)
            assertEquals(0, first.urgencyMax)
            assertNull(first.summary)
            assertTrue(first.actionItems.isEmpty())
            assertNull(first.reason)
            assertNull(first.feedback)
            val second = success.calls[1]
            assertEquals("Called about interview", second.summary)
            assertEquals(listOf("Send resume", "Share JD"), second.actionItems)
            assertEquals("job", second.reason)
            assertEquals("up", second.feedback)
            val request = server.takeRequest()
            assertEquals("GET", request.method)
            assertEquals("/calls?limit=50", request.path)
            assertEquals("$SESSION_COOKIE=tok-digest", request.getHeader("Cookie"))
        }

    @Test
    fun fetchCallsMapsUnauthorized() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(401).setBody("""{"error":"unauthorized"}"""))
            assertEquals(DigestResult.Failure(DigestError.Unauthorized), api.fetchCalls(baseUrl(), "stale"))
        }

    @Test
    fun fetchCallsMapsServerError() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(500).setBody("""{"error":"boom"}"""))
            assertEquals(DigestResult.Failure(DigestError.Server(500)), api.fetchCalls(baseUrl(), "tok"))
        }

    @Test
    fun fetchCallsMapsNetworkFailureAndInvalidUrl() =
        runTest {
            val failing = OkHttpClient.Builder().addInterceptor { throw IOException("offline") }.build()
            assertEquals(DigestResult.Failure(DigestError.Network), DigestApi(failing).fetchCalls(baseUrl(), "tok"))
            assertEquals(DigestResult.Failure(DigestError.InvalidUrl), api.fetchCalls("not a url", "tok"))
        }

    @Test
    fun sendFeedbackPostsRating() =
        runTest {
            val callId = "11111111-1111-1111-1111-111111111111"
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setBody("""{"call_id":"$callId","mode":"normal","prompt_version":"abc","rating":"up"}"""),
            )
            val result = api.sendFeedback(baseUrl(), "tok-fb", callId, "up")
            assertEquals(FeedbackResult.Success("up"), result)
            val request = server.takeRequest()
            assertEquals("POST", request.method)
            assertEquals("/calls/$callId/feedback", request.path)
            assertEquals("$SESSION_COOKIE=tok-fb", request.getHeader("Cookie"))
            assertEquals("up", JSONObject(request.body.readUtf8()).getString("rating"))
        }

    @Test
    fun sendFeedbackMapsErrors() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(404).setBody("""{"error":"call not found"}"""))
            val notFound = api.sendFeedback(baseUrl(), "tok", "missing-id", "down")
            assertEquals(FeedbackResult.Failure(DigestError.Server(404)), notFound)
            server.enqueue(MockResponse().setResponseCode(401).setBody("""{"error":"unauthorized"}"""))
            val unauthorized = api.sendFeedback(baseUrl(), "stale", "missing-id", "down")
            assertEquals(FeedbackResult.Failure(DigestError.Unauthorized), unauthorized)
        }
}
