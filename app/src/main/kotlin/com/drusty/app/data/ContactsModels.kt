package com.drusty.app.data

/** A device contact read on-device; the raw number is never persisted by the app. */
data class DeviceContact(
    val id: String,
    val displayName: String,
    val number: String,
)

/**
 * Locally persisted label state for one contact: the vault alias (once
 * minted) plus label, pinned mode and blacklist intent — never the raw number.
 */
data class ContactMapping(
    val alias: String?,
    val label: String,
    val pinnedMode: String?,
    val blocked: Boolean,
    val synced: Boolean,
)

/**
 * One entry uploaded to `POST /contacts/sync`: a contact's first sync carries
 * its raw [number] (minimal vault mapping upload), later syncs send [alias]
 * only (labels + aliases).
 */
data class SyncEntry(
    val alias: String?,
    val number: String?,
    val label: String,
    val pinnedMode: String?,
    val blocked: Boolean,
)

/** A stored label row returned by the server (alias only, never a raw number). */
data class SyncedContact(
    val alias: String,
    val label: String,
    val pinnedMode: String?,
    val blocked: Boolean,
)

/** One contact row rendered by the Contacts screen. */
data class ContactRow(
    val id: String,
    val displayName: String,
    val number: String,
    val mapping: ContactMapping?,
)

/** Typed contact-sync failures the UI can branch on. */
sealed interface ContactsError {
    /** `401` — the stored session expired. */
    data object Unauthorized : ContactsError

    /** Unexpected non-2xx status. */
    data class Server(
        val status: Int,
    ) : ContactsError

    /** Server URL did not parse. */
    data object InvalidUrl : ContactsError

    /** Could not reach the server (Tailscale down, timeout). */
    data object Network : ContactsError
}

/** Result of one contact label sync. */
sealed interface SyncResult {
    data class Success(
        val contacts: List<SyncedContact>,
    ) : SyncResult

    data class Failure(
        val error: ContactsError,
    ) : SyncResult
}

/** Label choices offered by the contact editor. */
val LABEL_OPTIONS: List<String> = listOf("Family", "Friend", "HR", "Girlfriend", "Spam")

/** Label that marks a contact as spam (blacklist intent). */
const val SPAM_LABEL = "Spam"

/** Pinned mode forced for spam-marked contacts. */
const val SPAM_MODE = "spam"

/** Pinned mode choices (`null` = derive from the label on the server). */
val PINNED_MODE_OPTIONS: List<String?> =
    listOf(null, "normal", "interview", "family", "friend", "anonymous", "girlfriend", "other", "spam")
