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
import java.util.concurrent.atomic.AtomicBoolean

class AuthApiTest {
    private lateinit var server: MockWebServer
    private lateinit var api: AuthApi

    @Before
    fun setUp() {
        server = MockWebServer()
        server.start()
        api = AuthApi(OkHttpClient.Builder().retryOnConnectionFailure(false).build())
    }

    @After
    fun tearDown() {
        server.shutdown()
    }

    private fun baseUrl(): String = server.url("/").toString().trimEnd('/')

    @Test
    fun loginReturnsSessionTokenFromSetCookie() =
        runTest {
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setHeader("Set-Cookie", "$SESSION_COOKIE=abc123; HttpOnly; Secure; Path=/; Max-Age=43200")
                    .setBody("""{"ok":true}"""),
            )
            val result = api.login(baseUrl(), "secret-pass")
            assertEquals(AuthResult.Success("abc123"), result)
            val request = server.takeRequest()
            assertEquals("POST", request.method)
            assertEquals("/auth/login", request.path)
            assertTrue(request.body.readUtf8().contains("\"password\":\"secret-pass\""))
        }

    @Test
    fun loginMapsUnauthorizedToInvalidCredentials() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(401).setBody("""{"error":"invalid credentials"}"""))
            val result = api.login(baseUrl(), "wrong")
            assertEquals(AuthResult.Failure(AuthError.InvalidCredentials), result)
        }

    @Test
    fun loginMapsRateLimitWithRetryAfter() =
        runTest {
            server.enqueue(
                MockResponse()
                    .setResponseCode(429)
                    .setHeader("Retry-After", "42")
                    .setBody("""{"error":"too many attempts"}"""),
            )
            val result = api.login(baseUrl(), "wrong")
            assertEquals(AuthResult.Failure(AuthError.RateLimited(42)), result)
        }

    @Test
    fun loginWithoutSessionCookieFails() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(200).setBody("""{"ok":true}"""))
            val result = api.login(baseUrl(), "secret")
            assertEquals(AuthResult.Failure(AuthError.MissingSession), result)
        }

    @Test
    fun loginRetriesOnceOnConnectionFailure() =
        runTest {
            val failFirst = AtomicBoolean(true)
            val flakyClient =
                OkHttpClient
                    .Builder()
                    .retryOnConnectionFailure(false)
                    .addInterceptor { chain ->
                        if (failFirst.getAndSet(false)) throw IOException("simulated connection reset")
                        chain.proceed(chain.request())
                    }.build()
            val flakyApi = AuthApi(flakyClient)
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setHeader("Set-Cookie", "$SESSION_COOKIE=retry-ok; Path=/")
                    .setBody("""{"ok":true}"""),
            )
            val result = flakyApi.login(baseUrl(), "secret")
            assertEquals(AuthResult.Success("retry-ok"), result)
            assertEquals(1, server.requestCount)
        }

    @Test
    fun loginReturnsNetworkErrorAfterBothAttemptsFail() =
        runTest {
            val downClient =
                OkHttpClient
                    .Builder()
                    .retryOnConnectionFailure(false)
                    .addInterceptor { throw IOException("network down") }
                    .build()
            val result = AuthApi(downClient).login(baseUrl(), "secret")
            assertEquals(AuthResult.Failure(AuthError.Network), result)
            assertEquals(0, server.requestCount)
        }

    @Test
    fun checkSessionSendsCookieAndReportsSuccess() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(200).setBody("""{"authenticated":true}"""))
            assertTrue(api.checkSession(baseUrl(), "tok-1"))
            val request = server.takeRequest()
            assertEquals("GET", request.method)
            assertEquals("/auth/session", request.path)
            assertEquals("$SESSION_COOKIE=tok-1", request.getHeader("Cookie"))
        }

    @Test
    fun checkSessionReportsFalseOnUnauthorized() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(401).setBody("""{"error":"unauthorized"}"""))
            assertFalse(api.checkSession(baseUrl(), "stale"))
        }
}
