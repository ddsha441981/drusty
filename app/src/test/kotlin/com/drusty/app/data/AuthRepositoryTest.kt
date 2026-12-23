package com.drusty.app.data

import kotlinx.coroutines.test.runTest
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

private class MemorySessionStore : SessionStore {
    var saved: Session? = null

    override fun load(): Session? = saved

    override fun save(session: Session) {
        saved = session
    }

    override fun clear() {
        saved = null
    }
}

class AuthRepositoryTest {
    private lateinit var server: MockWebServer
    private lateinit var store: MemorySessionStore
    private lateinit var repository: DefaultAuthRepository

    @Before
    fun setUp() {
        server = MockWebServer()
        server.start()
        store = MemorySessionStore()
        repository = DefaultAuthRepository(AuthApi(OkHttpClient()), store)
    }

    @After
    fun tearDown() {
        server.shutdown()
    }

    private fun baseUrl(): String = server.url("/").toString().trimEnd('/')

    @Test
    fun successfulLoginNormalizesUrlAndStoresSession() =
        runTest {
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setHeader("Set-Cookie", "$SESSION_COOKIE=stored-token; Path=/")
                    .setBody("""{"ok":true}"""),
            )
            val result = repository.login(" ${baseUrl()}/ ", "secret")
            assertEquals(AuthResult.Success("stored-token"), result)
            assertEquals(Session(baseUrl(), "stored-token"), store.saved)
        }

    @Test
    fun failedLoginDoesNotStoreSession() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(401).setBody("""{"error":"invalid credentials"}"""))
            val result = repository.login(baseUrl(), "wrong")
            assertEquals(AuthResult.Failure(AuthError.InvalidCredentials), result)
            assertNull(store.saved)
        }

    @Test
    fun invalidUrlFailsBeforeAnyNetworkCall() =
        runTest {
            val result = repository.login("   ", "secret")
            assertEquals(AuthResult.Failure(AuthError.InvalidUrl), result)
            assertEquals(0, server.requestCount)
        }

    @Test
    fun verifySavedSessionClearsStaleSession() =
        runTest {
            store.saved = Session(baseUrl(), "stale")
            server.enqueue(MockResponse().setResponseCode(401).setBody("""{"error":"unauthorized"}"""))
            assertFalse(repository.verifySavedSession())
            assertNull(store.saved)
        }

    @Test
    fun verifySavedSessionKeepsValidSession() =
        runTest {
            store.saved = Session(baseUrl(), "fresh")
            server.enqueue(MockResponse().setResponseCode(200).setBody("""{"authenticated":true}"""))
            assertTrue(repository.verifySavedSession())
            assertNotNull(store.saved)
        }

    @Test
    fun logoutClearsStoredSession() {
        store.saved = Session(baseUrl(), "tok")
        repository.logout()
        assertNull(store.saved)
    }
}
