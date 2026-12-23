package com.drusty.app.data

/** Contacts + label sync entry point for the UI layer. */
interface ContactsRepository {
    /** Loads device contacts merged with their locally saved labels. */
    suspend fun loadContacts(): List<ContactRow>

    /**
     * Saves a label for one contact locally ([label] `null` removes the
     * label). Spam marks force `blocked = true` and pinned mode `spam`.
     */
    suspend fun saveLabel(
        contactId: String,
        label: String?,
        pinnedMode: String?,
    )

    /**
     * Uploads labeled contacts only: contacts with a known vault alias send
     * labels + aliases; never-synced labeled contacts send their raw number
     * once for the vault mapping. Unlabeled contacts are never uploaded.
     */
    suspend fun sync(): SyncResult
}

/** Default implementation over device contacts, label store and sync API. */
class DefaultContactsRepository(
    private val source: ContactsSource,
    private val store: ContactsStore,
    private val api: ContactsApi,
    private val sessions: SessionStore,
) : ContactsRepository {
    override suspend fun loadContacts(): List<ContactRow> {
        val mappings = store.load()
        return source.load().map { contact ->
            ContactRow(
                id = contact.id,
                displayName = contact.displayName,
                number = contact.number,
                mapping = mappings[contact.id],
            )
        }
    }

    override suspend fun saveLabel(
        contactId: String,
        label: String?,
        pinnedMode: String?,
    ) {
        val mappings = store.load().toMutableMap()
        if (label == null) {
            mappings.remove(contactId)
        } else {
            val spam = label.equals(SPAM_LABEL, ignoreCase = true)
            mappings[contactId] =
                ContactMapping(
                    alias = mappings[contactId]?.alias,
                    label = label,
                    pinnedMode = if (spam) SPAM_MODE else pinnedMode,
                    blocked = spam,
                    synced = false,
                )
        }
        store.save(mappings)
    }

    override suspend fun sync(): SyncResult {
        val session = sessions.load()
        val mappings = store.load()
        // ponytail: mappings for contacts deleted from the device are skipped;
        // prune or alias-sync them when the app grows a contact-removal flow.
        val labeled =
            if (session == null || mappings.isEmpty()) {
                emptyList()
            } else {
                source.load().filter { mappings.containsKey(it.id) }
            }
        val entries =
            labeled.map { contact ->
                val mapping = mappings.getValue(contact.id)
                SyncEntry(
                    alias = mapping.alias,
                    number = if (mapping.alias == null) contact.number else null,
                    label = mapping.label,
                    pinnedMode = mapping.pinnedMode,
                    blocked = mapping.blocked,
                )
            }
        return when {
            session == null -> SyncResult.Failure(ContactsError.Unauthorized)
            entries.isEmpty() -> SyncResult.Success(emptyList())
            else -> upload(session, entries, labeled)
        }
    }

    private suspend fun upload(
        session: Session,
        entries: List<SyncEntry>,
        labeled: List<DeviceContact>,
    ): SyncResult {
        val result = api.sync(session.baseUrl, session.sessionToken, entries)
        if (result is SyncResult.Success) {
            val updated = store.load().toMutableMap()
            result.contacts.zip(labeled).forEach { (synced, contact) ->
                val current = updated[contact.id] ?: return@forEach
                updated[contact.id] = current.copy(alias = synced.alias, synced = true)
            }
            store.save(updated)
        }
        return result
    }
}
