package com.drusty.app.data

import kotlinx.coroutines.test.runTest
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

private class FakeContactsSource(
    var contacts: List<DeviceContact> = emptyList(),
) : ContactsSource {
    override suspend fun load(): List<DeviceContact> = contacts
}

private class FakeContactsStore : ContactsStore {
    var mappings: Map<String, ContactMapping> = emptyMap()
    var savedJsonHistory: MutableList<String> = mutableListOf()

    override fun load(): Map<String, ContactMapping> = mappings

    override fun save(mappings: Map<String, ContactMapping>) {
        this.mappings = mappings.toMap()
        savedJsonHistory += mappings.values.joinToString { "${it.alias}|${it.label}|${it.pinnedMode}|${it.blocked}" }
    }

    override fun clear() {
        mappings = emptyMap()
    }
}

private class FakeSessions(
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

class ContactsRepositoryTest {
    private lateinit var server: MockWebServer
    private lateinit var source: FakeContactsSource
    private lateinit var store: FakeContactsStore
    private lateinit var repository: DefaultContactsRepository

    private val alice = DeviceContact(id = "1", displayName = "Alice", number = "+919876543210")
    private val bob = DeviceContact(id = "2", displayName = "Bob", number = "+919812345678")

    @Before
    fun setUp() {
        server = MockWebServer()
        server.start()
        source = FakeContactsSource(listOf(alice, bob))
        store = FakeContactsStore()
        val baseUrl = server.url("/").toString().trimEnd('/')
        repository =
            DefaultContactsRepository(
                source = source,
                store = store,
                api = ContactsApi(OkHttpClient.Builder().retryOnConnectionFailure(false).build()),
                sessions = FakeSessions(Session(baseUrl, "tok")),
            )
    }

    @After
    fun tearDown() {
        server.shutdown()
    }

    private fun okResponse(
        alias: String,
        label: String,
        pinnedMode: String?,
        blocked: Boolean,
    ): MockResponse =
        MockResponse()
            .setResponseCode(200)
            .setBody(
                """{"synced":1,"contacts":[{"alias":"$alias","label":"$label",""" +
                    """"pinned_mode":${pinnedMode?.let { "\"$it\"" } ?: "null"},"blocked":$blocked}]}""",
            )

    @Test
    fun firstSyncSendsNumberOnlyForLabeledContactAndStoresAlias() =
        runTest {
            repository.saveLabel(alice.id, "Family", "family")
            server.enqueue(okResponse("CALLER-1", "Family", "family", blocked = false))
            val result = repository.sync()
            assertTrue(result is SyncResult.Success)
            val body = JSONObject(server.takeRequest().body.readUtf8()).getJSONArray("contacts")
            assertEquals(1, body.length())
            val entry = body.getJSONObject(0)
            assertEquals(alice.number, entry.getString("number"))
            assertFalse(entry.has("alias"))
            assertEquals("Family", entry.getString("label"))
            assertEquals("family", entry.getString("pinned_mode"))
            val saved = store.load().getValue(alice.id)
            assertEquals("CALLER-1", saved.alias)
            assertTrue(saved.synced)
            assertFalse(store.savedJsonHistory.joinToString().contains(alice.number))
        }

    @Test
    fun resyncSendsAliasOnlyNotNumber() =
        runTest {
            repository.saveLabel(alice.id, "Family", "family")
            server.enqueue(okResponse("CALLER-1", "Family", "family", blocked = false))
            repository.sync()
            server.takeRequest()
            repository.saveLabel(alice.id, "Friend", null)
            server.enqueue(okResponse("CALLER-1", "Friend", null, blocked = false))
            val result = repository.sync()
            assertTrue(result is SyncResult.Success)
            val entry = JSONObject(server.takeRequest().body.readUtf8()).getJSONArray("contacts").getJSONObject(0)
            assertEquals("CALLER-1", entry.getString("alias"))
            assertFalse(entry.has("number"))
            assertEquals("Friend", entry.getString("label"))
            assertFalse(entry.has("pinned_mode"))
            assertEquals("CALLER-1", store.load().getValue(alice.id).alias)
        }

    @Test
    fun spamLabelForcesBlockedAndSpamMode() =
        runTest {
            repository.saveLabel(bob.id, SPAM_LABEL, "normal")
            val mapping = store.load().getValue(bob.id)
            assertEquals(SPAM_LABEL, mapping.label)
            assertEquals(SPAM_MODE, mapping.pinnedMode)
            assertTrue(mapping.blocked)
            server.enqueue(okResponse("CALLER-2", SPAM_LABEL, SPAM_MODE, blocked = true))
            repository.sync()
            val entry = JSONObject(server.takeRequest().body.readUtf8()).getJSONArray("contacts").getJSONObject(0)
            assertEquals(SPAM_MODE, entry.getString("pinned_mode"))
            assertTrue(entry.getBoolean("blocked"))
        }

    @Test
    fun removingLabelStopsUploadingContact() =
        runTest {
            repository.saveLabel(alice.id, "Family", "family")
            repository.saveLabel(alice.id, null, null)
            assertNull(store.load()[alice.id])
            val result = repository.sync()
            assertEquals(SyncResult.Success(emptyList()), result)
            assertEquals(0, server.requestCount)
        }

    @Test
    fun syncWithoutSessionFailsUnauthorized() =
        runTest {
            repository.saveLabel(alice.id, "Family", "family")
            val noSession = DefaultContactsRepository(source, store, ContactsApi(OkHttpClient()), FakeSessions(null))
            val result = noSession.sync()
            assertEquals(SyncResult.Failure(ContactsError.Unauthorized), result)
            assertEquals(0, server.requestCount)
        }

    @Test
    fun failedSyncKeepsMappingUnsyncedAndAliasless() =
        runTest {
            repository.saveLabel(alice.id, "Family", "family")
            server.enqueue(MockResponse().setResponseCode(401).setBody("""{"error":"unauthorized"}"""))
            val result = repository.sync()
            assertEquals(SyncResult.Failure(ContactsError.Unauthorized), result)
            val saved = store.load().getValue(alice.id)
            assertNull(saved.alias)
            assertFalse(saved.synced)
        }

    @Test
    fun loadContactsMergesSavedLabels() =
        runTest {
            repository.saveLabel(bob.id, "HR", "interview")
            val rows = repository.loadContacts()
            assertEquals(listOf(alice, bob), rows.map { DeviceContact(it.id, it.displayName, it.number) })
            assertNull(rows[0].mapping)
            assertEquals("HR", rows[1].mapping?.label)
        }
}
