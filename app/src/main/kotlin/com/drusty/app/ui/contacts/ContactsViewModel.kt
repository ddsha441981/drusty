package com.drusty.app.ui.contacts

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.drusty.app.data.ContactRow
import com.drusty.app.data.ContactsError
import com.drusty.app.data.ContactsRepository
import com.drusty.app.data.SyncResult
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** UI-facing contacts errors, mapped to string resources by the screen. */
sealed interface ContactsUiError {
    /** `READ_CONTACTS` not granted. */
    data object PermissionDenied : ContactsUiError

    /** Stored session missing or rejected (`401`). */
    data object Unauthorized : ContactsUiError

    /** Saved server URL did not parse. */
    data object InvalidUrl : ContactsUiError

    /** Could not reach the server. */
    data object Network : ContactsUiError

    /** Device contacts could not be read. */
    data object LoadFailed : ContactsUiError

    /** Server answered with an unexpected status. */
    data class Server(
        val status: Int,
    ) : ContactsUiError
}

/** State rendered by the contacts screen. */
data class ContactsUiState(
    val contacts: List<ContactRow> = emptyList(),
    val isLoading: Boolean = false,
    val isSyncing: Boolean = false,
    val syncedCount: Int? = null,
    val error: ContactsUiError? = null,
)

/** Drives the contacts screen: load, label edits, alias-based sync. */
class ContactsViewModel(
    private val repository: ContactsRepository,
) : ViewModel() {
    private val _state = MutableStateFlow(ContactsUiState())

    /** Current contacts screen state. */
    val state: StateFlow<ContactsUiState> = _state.asStateFlow()

    /** Loads device contacts merged with locally saved labels. */
    fun load() {
        _state.update { it.copy(isLoading = true, error = null) }
        viewModelScope.launch {
            try {
                val rows = repository.loadContacts()
                _state.update { it.copy(contacts = rows, isLoading = false) }
            } catch (ignored: SecurityException) {
                _state.update { it.copy(isLoading = false, error = ContactsUiError.PermissionDenied) }
            }
        }
    }

    /** Records a denied `READ_CONTACTS` prompt. */
    fun onPermissionDenied() {
        _state.update { it.copy(error = ContactsUiError.PermissionDenied) }
    }

    /** Saves or removes a contact label locally; next sync uploads it. */
    fun saveLabel(
        contactId: String,
        label: String?,
        pinnedMode: String?,
    ) {
        viewModelScope.launch {
            repository.saveLabel(contactId, label, pinnedMode)
            refreshAfterChange()
        }
    }

    /** Uploads labeled contacts (aliases after first sync; numbers only once). */
    fun sync() {
        if (_state.value.isSyncing) return
        _state.update { it.copy(isSyncing = true, error = null, syncedCount = null) }
        viewModelScope.launch {
            when (val result = repository.sync()) {
                is SyncResult.Success -> {
                    val rows = repository.loadContacts()
                    _state.update {
                        it.copy(isSyncing = false, syncedCount = result.contacts.size, contacts = rows)
                    }
                }
                is SyncResult.Failure ->
                    _state.update { it.copy(isSyncing = false, error = result.error.toUiError()) }
            }
        }
    }

    /** Clears the displayed error banner. */
    fun clearError() {
        _state.update { it.copy(error = null) }
    }

    private suspend fun refreshAfterChange() {
        val rows = repository.loadContacts()
        _state.update { it.copy(contacts = rows, syncedCount = null) }
    }
}

private fun ContactsError.toUiError(): ContactsUiError =
    when (this) {
        ContactsError.Unauthorized -> ContactsUiError.Unauthorized
        ContactsError.InvalidUrl -> ContactsUiError.InvalidUrl
        ContactsError.Network -> ContactsUiError.Network
        is ContactsError.Server -> ContactsUiError.Server(status)
    }
