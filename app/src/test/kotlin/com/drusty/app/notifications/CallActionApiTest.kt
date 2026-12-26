package com.drusty.app.notifications

import com.drusty.app.data.SESSION_COOKIE
import kotlinx.coroutines.test.runTest
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.io.IOException

class CallActionApiTest {
    private lateinit var server: MockWebServer
    private lateinit var api: CallActionApi

    private val callId = "11111111-1111-1111-1111-111111111111"

    @Before
    fun setUp() {
        server = MockWebServer()
        server.start()
        api = CallActionApi(OkHttpClient.Builder().retryOnConnectionFailure(false).build())
    }

    @After
    fun tearDown() {
        server.shutdown()
    }

    private fun baseUrl(): String = server.url("/").toString().trimEnd('/')

    private fun callsBody(
        callSid: String,
        id: String,
    ): String =
        """{"calls":[{"id":"$id","call_sid":"$callSid","alias":"CALLER-1","mode":"normal"}],""" +
            """"total":1,"limit":50,"offset":0}"""

    private fun actionBody(state: String): String =
        """{"action":"accept","status":"applied","state":"$state","events":["state_changed"]}"""

    @Test
    fun resolvesCallIdThenPostsActionWithCookieAndIdempotencyKey() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(200).setBody(callsBody("CA123", callId)))
            server.enqueue(MockResponse().setResponseCode(200).setBody(actionBody("transferring")))
            val result = api.perform(baseUrl(), "tok-1", "CA123", null, CallAction.Accept)
            assertEquals(CallActionResult.Success("transferring", "applied"), result)
            val listRequest = server.takeRequest()
            assertEquals("GET", listRequest.method)
            assertEquals("/calls?limit=50", listRequest.path)
            assertEquals("$SESSION_COOKIE=tok-1", listRequest.getHeader("Cookie"))
            val actionRequest = server.takeRequest()
            assertEquals("POST", actionRequest.method)
            assertEquals("/calls/$callId/accept", actionRequest.path)
            assertEquals("$SESSION_COOKIE=tok-1", actionRequest.getHeader("Cookie"))
            assertFalse(actionRequest.getHeader("Idempotency-Key").isNullOrBlank())
            assertEquals("{}", actionRequest.body.readUtf8())
        }

    @Test
    fun usesValidCallIdHintWithoutListingCalls() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(200).setBody(actionBody("ended")))
            val result = api.perform(baseUrl(), "tok-2", "CA9", callId, CallAction.Decline)
            assertEquals(CallActionResult.Success("ended", "applied"), result)
            val request = server.takeRequest()
            assertEquals("POST", request.method)
            assertEquals("/calls/$callId/decline", request.path)
            assertEquals(1, server.requestCount)
        }

    @Test
    fun invalidHintFallsBackToResolution() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(200).setBody(callsBody("CA7", callId)))
            server.enqueue(MockResponse().setResponseCode(200).setBody(actionBody("message")))
            val result = api.perform(baseUrl(), "tok", "CA7", "not-uuid", CallAction.TakeMessage)
            assertEquals(CallActionResult.Success("message", "applied"), result)
            assertEquals("/calls?limit=50", server.takeRequest().path)
            assertEquals("/calls/$callId/take-message", server.takeRequest().path)
        }

    @Test
    fun missingCallRowReturnsNotFoundWithoutPosting() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(200).setBody(callsBody("CA-OTHER", callId)))
            val result = api.perform(baseUrl(), "tok", "CA123", null, CallAction.Accept)
            assertEquals(CallActionResult.Failure(CallActionError.NotFound), result)
            assertEquals(1, server.requestCount)
        }

    @Test
    fun mapsActionHttpErrors() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(401).setBody("""{"error":"unauthorized"}"""))
            assertEquals(
                CallActionResult.Failure(CallActionError.Unauthorized),
                api.perform(baseUrl(), "stale", "CA1", callId, CallAction.Accept),
            )

            server.enqueue(
                MockResponse().setResponseCode(409).setBody("""{"error":"call not live","call_id":"$callId"}"""),
            )
            assertEquals(
                CallActionResult.Failure(CallActionError.NotLive),
                api.perform(baseUrl(), "tok", "CA1", callId, CallAction.Accept),
            )

            server.enqueue(
                MockResponse()
                    .setResponseCode(409)
                    .setBody("""{"error":"invalid state","state":"greeted","call_id":"$callId"}"""),
            )
            assertEquals(
                CallActionResult.Failure(CallActionError.InvalidState("greeted")),
                api.perform(baseUrl(), "tok", "CA1", callId, CallAction.Accept),
            )

            server.enqueue(MockResponse().setResponseCode(504).setBody("""{"error":"timeout"}"""))
            assertEquals(
                CallActionResult.Failure(CallActionError.Server(504)),
                api.perform(baseUrl(), "tok", "CA1", callId, CallAction.Accept),
            )
        }

    @Test
    fun mapsNetworkInvalidUrlAndMalformedSuccess() =
        runTest {
            val failing = OkHttpClient.Builder().addInterceptor { throw IOException("offline") }.build()
            val failingApi = CallActionApi(failing)
            assertEquals(
                CallActionResult.Failure(CallActionError.Network),
                failingApi.perform(baseUrl(), "tok", "CA1", callId, CallAction.Accept),
            )
            assertEquals(
                CallActionResult.Failure(CallActionError.InvalidUrl),
                api.perform("not a url", "tok", "CA1", callId, CallAction.Accept),
            )
            server.enqueue(MockResponse().setResponseCode(200).setBody("""{"unexpected":true}"""))
            assertEquals(
                CallActionResult.Failure(CallActionError.Server(500)),
                api.perform(baseUrl(), "tok", "CA1", callId, CallAction.Accept),
            )
            assertTrue(server.takeRequest().path?.contains("/calls/$callId/accept") == true)
        }
}
