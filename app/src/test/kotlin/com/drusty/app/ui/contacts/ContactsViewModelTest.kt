package com.drusty.app.ui.contacts

import com.drusty.app.data.ContactMapping
import com.drusty.app.data.ContactRow
import com.drusty.app.data.ContactsError
import com.drusty.app.data.ContactsRepository
import com.drusty.app.data.SyncResult
import com.drusty.app.data.SyncedContact
import com.drusty.app.testing.MainDispatcherRule
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test

private class FakeContactsRepository : ContactsRepository {
    var rows: List<ContactRow> = emptyList()
    var loadThrows: Throwable? = null
    var syncResult: SyncResult = SyncResult.Success(emptyList())
    val savedLabels = mutableListOf<Triple<String, String?, String?>>()
    var syncCalls: Int = 0

    override suspend fun loadContacts(): List<ContactRow> {
        loadThrows?.let { throw it }
        return rows
    }

    override suspend fun saveLabel(
        contactId: String,
        label: String?,
        pinnedMode: String?,
    ) {
        savedLabels += Triple(contactId, label, pinnedMode)
        rows =
            rows.map { row ->
                if (row.id == contactId) {
                    row.copy(
                        mapping =
                            label?.let { alias ->
                                ContactMapping(row.mapping?.alias, alias, pinnedMode, blocked = false, synced = false)
                            },
                    )
                } else {
                    row
                }
            }
    }

    override suspend fun sync(): SyncResult {
        syncCalls += 1
        return syncResult
    }
}

@OptIn(ExperimentalCoroutinesApi::class)
class ContactsViewModelTest {
    @get:Rule
    val mainDispatcherRule = MainDispatcherRule()

    private val alice =
        ContactRow(
            id = "1",
            displayName = "Alice",
            number = "+919876543210",
            mapping = ContactMapping("CALLER-1", "Family", "family", blocked = false, synced = true),
        )

    @Test
    fun loadPopulatesContacts() =
        runTest {
            val repository = FakeContactsRepository().apply { rows = listOf(alice) }
            val viewModel = ContactsViewModel(repository)
            viewModel.load()
            advanceUntilIdle()
            assertEquals(listOf(alice), viewModel.state.value.contacts)
            assertEquals(false, viewModel.state.value.isLoading)
        }

    @Test
    fun missingPermissionMapsToPermissionDenied() =
        runTest {
            val repository = FakeContactsRepository().apply { loadThrows = SecurityException("denied") }
            val viewModel = ContactsViewModel(repository)
            viewModel.load()
            advanceUntilIdle()
            assertEquals(ContactsUiError.PermissionDenied, viewModel.state.value.error)
            assertEquals(false, viewModel.state.value.isLoading)
        }

    @Test
    fun saveLabelDelegatesAndReloads() =
        runTest {
            val repository = FakeContactsRepository().apply { rows = listOf(alice) }
            val viewModel = ContactsViewModel(repository)
            viewModel.load()
            advanceUntilIdle()
            viewModel.saveLabel("1", "Friend", "friend")
            advanceUntilIdle()
            assertEquals(listOf(Triple("1", "Friend", "friend")), repository.savedLabels)
            assertEquals(
                "Friend",
                viewModel.state.value.contacts
                    .first()
                    .mapping
                    ?.label,
            )
            assertNull(viewModel.state.value.syncedCount)
        }

    @Test
    fun syncSuccessStoresCountAndReloadsContacts() =
        runTest {
            val repository = FakeContactsRepository().apply { rows = listOf(alice) }
            val viewModel = ContactsViewModel(repository)
            viewModel.load()
            advanceUntilIdle()
            repository.syncResult =
                SyncResult.Success(listOf(SyncedContact("CALLER-1", "Family", "family", blocked = false)))
            viewModel.sync()
            advanceUntilIdle()
            assertEquals(1, viewModel.state.value.syncedCount)
            assertEquals(false, viewModel.state.value.isSyncing)
            assertNull(viewModel.state.value.error)
            assertEquals(1, repository.syncCalls)
        }

    @Test
    fun syncFailureMapsErrors() =
        runTest {
            val cases =
                listOf(
                    ContactsError.Unauthorized to ContactsUiError.Unauthorized,
                    ContactsError.InvalidUrl to ContactsUiError.InvalidUrl,
                    ContactsError.Network to ContactsUiError.Network,
                    ContactsError.Server(503) to ContactsUiError.Server(503),
                )
            for ((error, expected) in cases) {
                val repository = FakeContactsRepository().apply { syncResult = SyncResult.Failure(error) }
                val viewModel = ContactsViewModel(repository)
                viewModel.sync()
                advanceUntilIdle()
                assertEquals(expected, viewModel.state.value.error)
                assertEquals(false, viewModel.state.value.isSyncing)
                assertNull(viewModel.state.value.syncedCount)
            }
        }

    @Test
    fun deniedPermissionAndClearError() =
        runTest {
            val viewModel = ContactsViewModel(FakeContactsRepository())
            viewModel.onPermissionDenied()
            assertEquals(ContactsUiError.PermissionDenied, viewModel.state.value.error)
            viewModel.clearError()
            assertNull(viewModel.state.value.error)
        }
}
