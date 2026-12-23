package com.drusty.app.data

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import java.io.IOException

private val CONTACTS_JSON = "application/json; charset=utf-8".toMediaType()

/** Serializes labeled contacts for `POST /contacts/sync` (alias or number per entry). */
internal fun syncEntriesJson(entries: List<SyncEntry>): JSONObject {
    val array = JSONArray()
    for (entry in entries) {
        val item = JSONObject()
        entry.alias?.let { item.put("alias", it) }
        entry.number?.let { item.put("number", it) }
        item.put("label", entry.label)
        entry.pinnedMode?.let { item.put("pinned_mode", it) }
        item.put("blocked", entry.blocked)
        array.put(item)
    }
    return JSONObject().put("contacts", array)
}

/**
 * Talks to the admin-api contact label endpoints over OkHttp using the
 * stored panel session cookie.
 */
class ContactsApi(
    private val client: OkHttpClient,
) {
    /**
     * `POST /contacts/sync` — uploads labeled contacts only. Number entries
     * are tokenized into the server's PII vault; the response carries the
     * minted aliases in request order.
     */
    suspend fun sync(
        baseUrl: String,
        token: String,
        entries: List<SyncEntry>,
    ): SyncResult {
        val url = "$baseUrl/contacts/sync".toHttpUrlOrNull() ?: return SyncResult.Failure(ContactsError.InvalidUrl)
        val payload = syncEntriesJson(entries).toString().toRequestBody(CONTACTS_JSON)
        val request =
            Request
                .Builder()
                .url(url)
                .header("Cookie", "$SESSION_COOKIE=$token")
                .post(payload)
                .build()
        return try {
            withContext(Dispatchers.IO) {
                client.newCall(request).execute().use { response -> handleSyncResponse(response) }
            }
        } catch (e: IOException) {
            SyncResult.Failure(ContactsError.Network)
        }
    }

    private fun handleSyncResponse(response: Response): SyncResult =
        when {
            response.isSuccessful -> parseContacts(response.body?.string().orEmpty())
            response.code == HTTP_UNAUTHORIZED -> SyncResult.Failure(ContactsError.Unauthorized)
            else -> SyncResult.Failure(ContactsError.Server(response.code))
        }

    private fun parseContacts(body: String): SyncResult =
        try {
            val array = JSONObject(body).getJSONArray("contacts")
            val contacts =
                (0 until array.length()).map { index ->
                    val item = array.getJSONObject(index)
                    SyncedContact(
                        alias = item.getString("alias"),
                        label = item.getString("label"),
                        pinnedMode = if (item.isNull("pinned_mode")) null else item.optString("pinned_mode"),
                        blocked = item.optBoolean("blocked", false),
                    )
                }
            SyncResult.Success(contacts)
        } catch (ignored: JSONException) {
            SyncResult.Failure(ContactsError.Server(HTTP_SERVER_ERROR))
        }

    private companion object {
        const val HTTP_UNAUTHORIZED = 401
        const val HTTP_SERVER_ERROR = 500
    }
}
