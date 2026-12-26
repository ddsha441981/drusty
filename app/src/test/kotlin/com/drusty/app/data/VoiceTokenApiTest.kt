package com.drusty.app.data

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

class VoiceTokenApiTest {
    private lateinit var server: MockWebServer
    private lateinit var api: VoiceTokenApi

    private val callId = "22222222-2222-2222-2222-222222222222"
    private val roomToken = "jwt.secret-room-token"

    @Before
    fun setUp() {
        server = MockWebServer()
        server.start()
        api = VoiceTokenApi(OkHttpClient.Builder().retryOnConnectionFailure(false).build())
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
        """{"calls":[{"id":"$id","call_sid":"$callSid","alias":"CALLER-1"}],""" +
            """"total":1,"limit":50,"offset":0}"""

    private fun tokenBody(
        room: String = "call-CA123",
        token: String = roomToken,
        url: String = "wss://livekit.example",
        expiresIn: Int = 300,
    ): String = """{"room":"$room","token":"$token","url":"$url","expires_in":$expiresIn}"""

    @Test
    fun resolvesCallIdThenPostsTokenWithCookie() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(200).setBody(callsBody("CA123", callId)))
            server.enqueue(MockResponse().setResponseCode(200).setBody(tokenBody()))
            val result = api.mint(baseUrl(), "tok-1", "CA123", null)
            assertEquals(
                VoiceTokenResult.Success(
                    VoiceToken("call-CA123", roomToken, "wss://livekit.example", 300),
                ),
                result,
            )
            val listRequest = server.takeRequest()
            assertEquals("GET", listRequest.method)
            assertEquals("/calls?limit=50", listRequest.path)
            assertEquals("$SESSION_COOKIE=tok-1", listRequest.getHeader("Cookie"))
            val tokenRequest = server.takeRequest()
            assertEquals("POST", tokenRequest.method)
            assertEquals("/calls/$callId/voice-token", tokenRequest.path)
            assertEquals("$SESSION_COOKIE=tok-1", tokenRequest.getHeader("Cookie"))
            assertEquals("{}", tokenRequest.body.readUtf8())
        }

    @Test
    fun usesValidCallIdHintWithoutListingCalls() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(200).setBody(tokenBody()))
            val result = api.mint(baseUrl(), "tok-2", "CA9", callId)
            assertTrue(result is VoiceTokenResult.Success)
            val request = server.takeRequest()
            assertEquals("POST", request.method)
            assertEquals("/calls/$callId/voice-token", request.path)
            assertEquals(1, server.requestCount)
        }

    @Test
    fun tokenNeverLeaksThroughToString() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(200).setBody(tokenBody()))
            val result = api.mint(baseUrl(), "tok", "CA123", callId)
            val rendered = result.toString()
            assertFalse(rendered.contains(roomToken))
            val success = result as VoiceTokenResult.Success
            val tokenText = success.token.toString()
            assertFalse(tokenText.contains(roomToken))
            assertTrue(tokenText.contains("<redacted>"))
            assertTrue(tokenText.contains("call-CA123"))
        }

    @Test
    fun mapsHttpErrorStatuses() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(401).setBody("""{"error":"unauthorized"}"""))
            assertEquals(
                VoiceTokenResult.Failure(VoiceTokenError.Unauthorized),
                api.mint(baseUrl(), "tok", "CA1", callId),
            )
            server.enqueue(MockResponse().setResponseCode(404).setBody("""{"error":"not found"}"""))
            assertEquals(
                VoiceTokenResult.Failure(VoiceTokenError.NotFound),
                api.mint(baseUrl(), "tok", "CA1", callId),
            )
            server.enqueue(MockResponse().setResponseCode(409).setBody("""{"error":"call not active"}"""))
            assertEquals(
                VoiceTokenResult.Failure(VoiceTokenError.NotActive),
                api.mint(baseUrl(), "tok", "CA1", callId),
            )
            server.enqueue(MockResponse().setResponseCode(503).setBody("""{"error":"voice unavailable"}"""))
            assertEquals(
                VoiceTokenResult.Failure(VoiceTokenError.Unconfigured),
                api.mint(baseUrl(), "tok", "CA1", callId),
            )
            server.enqueue(MockResponse().setResponseCode(500).setBody("""{"error":"boom"}"""))
            assertEquals(
                VoiceTokenResult.Failure(VoiceTokenError.Server(500)),
                api.mint(baseUrl(), "tok", "CA1", callId),
            )
        }

    @Test
    fun rejectsMalformedOrIncompleteSuccessBody() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(200).setBody("not json"))
            assertEquals(
                VoiceTokenResult.Failure(VoiceTokenError.Server(500)),
                api.mint(baseUrl(), "tok", "CA1", callId),
            )
            server.enqueue(MockResponse().setResponseCode(200).setBody(tokenBody(token = "")))
            assertEquals(
                VoiceTokenResult.Failure(VoiceTokenError.Server(500)),
                api.mint(baseUrl(), "tok", "CA1", callId),
            )
            server.enqueue(MockResponse().setResponseCode(200).setBody(tokenBody(expiresIn = 0)))
            assertEquals(
                VoiceTokenResult.Failure(VoiceTokenError.Server(500)),
                api.mint(baseUrl(), "tok", "CA1", callId),
            )
        }

    @Test
    fun mapsNetworkInvalidUrlAndMissingCall() =
        runTest {
            val failing = OkHttpClient.Builder().addInterceptor { throw IOException("offline") }.build()
            assertEquals(
                VoiceTokenResult.Failure(VoiceTokenError.Network),
                VoiceTokenApi(failing).mint(baseUrl(), "tok", "CA1", callId),
            )
            assertEquals(
                VoiceTokenResult.Failure(VoiceTokenError.InvalidUrl),
                api.mint("not a url", "tok", "CA1", callId),
            )
            server.enqueue(MockResponse().setResponseCode(200).setBody(callsBody("CA-OTHER", callId)))
            assertEquals(
                VoiceTokenResult.Failure(VoiceTokenError.NotFound),
                api.mint(baseUrl(), "tok", "CA1", null),
            )
            assertEquals(1, server.requestCount)
        }

    @Test
    fun permanentErrorsAreNotRetried() {
        assertTrue(VoiceTokenError.InvalidUrl.isPermanent())
        assertTrue(VoiceTokenError.Unauthorized.isPermanent())
        assertTrue(VoiceTokenError.NotFound.isPermanent())
        assertTrue(VoiceTokenError.NotActive.isPermanent())
        assertTrue(VoiceTokenError.Unconfigured.isPermanent())
        assertTrue(VoiceTokenError.Server(400).isPermanent())
        assertFalse(VoiceTokenError.Server(500).isPermanent())
        assertFalse(VoiceTokenError.Server(503).isPermanent())
        assertFalse(VoiceTokenError.Network.isPermanent())
    }
}
