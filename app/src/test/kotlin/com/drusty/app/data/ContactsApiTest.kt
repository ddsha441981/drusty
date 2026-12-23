package com.drusty.app.data

import kotlinx.coroutines.test.runTest
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.io.IOException

private fun aliasEntry(
    alias: String? = "CALLER-1",
    number: String? = null,
    label: String = "Friend",
    pinnedMode: String? = null,
    blocked: Boolean = false,
): SyncEntry = SyncEntry(alias, number, label, pinnedMode, blocked)

class ContactsApiTest {
    private lateinit var server: MockWebServer
    private lateinit var api: ContactsApi

    @Before
    fun setUp() {
        server = MockWebServer()
        server.start()
        api = ContactsApi(OkHttpClient.Builder().retryOnConnectionFailure(false).build())
    }

    @After
    fun tearDown() {
        server.shutdown()
    }

    private fun baseUrl(): String = server.url("/").toString().trimEnd('/')

    @Test
    fun syncPostsLabeledContactsWithSessionCookie() =
        runTest {
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setBody(
                        """{"synced":2,"contacts":[""" +
                            """{"alias":"CALLER-1","label":"Family","pinned_mode":"family","blocked":false},""" +
                            """{"alias":"CALLER-2","label":"Spam","pinned_mode":"spam","blocked":true}]}""",
                    ),
            )
            val entries =
                listOf(
                    aliasEntry(alias = null, number = "+919876543210", label = "Family", pinnedMode = "family"),
                    aliasEntry(alias = "CALLER-7", label = "Spam", pinnedMode = "spam", blocked = true),
                )
            val result = api.sync(baseUrl(), "tok-123", entries)
            val expected =
                SyncResult.Success(
                    listOf(
                        SyncedContact("CALLER-1", "Family", "family", blocked = false),
                        SyncedContact("CALLER-2", "Spam", "spam", blocked = true),
                    ),
                )
            assertEquals(expected, result)
            val request = server.takeRequest()
            assertEquals("POST", request.method)
            assertEquals("/contacts/sync", request.path)
            assertEquals("$SESSION_COOKIE=tok-123", request.getHeader("Cookie"))
            val contacts = JSONObject(request.body.readUtf8()).getJSONArray("contacts")
            assertEquals(2, contacts.length())
            val first = contacts.getJSONObject(0)
            assertEquals("+919876543210", first.getString("number"))
            assertFalse(first.has("alias"))
            assertEquals("Family", first.getString("label"))
            assertEquals("family", first.getString("pinned_mode"))
            assertFalse(first.getBoolean("blocked"))
            val second = contacts.getJSONObject(1)
            assertEquals("CALLER-7", second.getString("alias"))
            assertFalse(second.has("number"))
            assertEquals("Spam", second.getString("label"))
            assertEquals("spam", second.getString("pinned_mode"))
            assertTrue(second.getBoolean("blocked"))
        }

    @Test
    fun syncParsesNullPinnedMode() =
        runTest {
            server.enqueue(
                MockResponse()
                    .setResponseCode(200)
                    .setBody(
                        """{"synced":1,"contacts":[""" +
                            """{"alias":"CALLER-3","label":"Friend","pinned_mode":null,"blocked":false}]}""",
                    ),
            )
            val result = api.sync(baseUrl(), "tok", listOf(aliasEntry(alias = "CALLER-3")))
            val expected = SyncResult.Success(listOf(SyncedContact("CALLER-3", "Friend", null, false)))
            assertEquals(expected, result)
        }

    @Test
    fun syncMapsUnauthorized() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(401).setBody("""{"error":"unauthorized"}"""))
            val result = api.sync(baseUrl(), "stale", listOf(aliasEntry()))
            assertEquals(SyncResult.Failure(ContactsError.Unauthorized), result)
        }

    @Test
    fun syncMapsServerError() =
        runTest {
            server.enqueue(MockResponse().setResponseCode(500).setBody("""{"error":"boom"}"""))
            val result = api.sync(baseUrl(), "tok", listOf(aliasEntry()))
            assertEquals(SyncResult.Failure(ContactsError.Server(500)), result)
        }

    @Test
    fun syncMapsNetworkFailure() =
        runTest {
            val failing = OkHttpClient.Builder().addInterceptor { throw IOException("boom") }.build()
            val result = ContactsApi(failing).sync(baseUrl(), "tok", listOf(aliasEntry()))
            assertEquals(SyncResult.Failure(ContactsError.Network), result)
        }

    @Test
    fun syncMapsInvalidUrl() =
        runTest {
            val result = api.sync("not a url", "tok", listOf(aliasEntry()))
            assertEquals(SyncResult.Failure(ContactsError.InvalidUrl), result)
        }
}
