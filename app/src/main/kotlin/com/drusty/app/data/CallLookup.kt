package com.drusty.app.data

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.OkHttpClient
import okhttp3.Request
import org.json.JSONException
import org.json.JSONObject
import java.io.IOException

internal const val CALL_LIST_LIMIT = 50

private const val HTTP_UNAUTHORIZED = 401
private val UUID_PATTERN = Regex("^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$")

/** Returns true when the value looks like a database call id (UUID). */
internal fun isCallId(value: String?): Boolean = value != null && UUID_PATTERN.matches(value)

/** Typed outcome of resolving a push's `call_sid` to a server call id. */
internal sealed interface CallLookupResult {
    /** Matching call row found. */
    data class Found(
        val callId: String,
    ) : CallLookupResult

    /** Listing succeeded but no row matched the call sid. */
    data object NotFound : CallLookupResult

    /** Session cookie expired or missing. */
    data object Unauthorized : CallLookupResult

    /** Stored server URL did not parse as http(s). */
    data object InvalidUrl : CallLookupResult

    /** Listing failed (Tailscale down, timeout). */
    data object Network : CallLookupResult

    /** Unexpected non-2xx status from `GET /calls`. */
    data class HttpError(
        val status: Int,
    ) : CallLookupResult
}

/**
 * Resolves [callSid] to a call id: a valid UUID [callIdHint] skips the network,
 * otherwise lists recent calls and matches `call_sid`. Shared by the action and
 * voice-token APIs.
 */
internal suspend fun lookupCallId(
    client: OkHttpClient,
    baseUrl: String,
    sessionToken: String,
    callSid: String,
    callIdHint: String?,
): CallLookupResult {
    val hint = callIdHint?.takeIf { isCallId(it) }
    val url = "$baseUrl/calls?limit=$CALL_LIST_LIMIT".toHttpUrlOrNull()
    val request =
        url?.let {
            Request
                .Builder()
                .url(it)
                .header("Cookie", "$SESSION_COOKIE=$sessionToken")
                .get()
                .build()
        }
    return when {
        hint != null -> CallLookupResult.Found(hint)
        request == null -> CallLookupResult.InvalidUrl
        else ->
            try {
                withContext(Dispatchers.IO) {
                    client.newCall(request).execute().use { response ->
                        when {
                            response.isSuccessful ->
                                findCallId(response.body?.string().orEmpty(), callSid)
                                    ?.let { CallLookupResult.Found(it) }
                                    ?: CallLookupResult.NotFound
                            response.code == HTTP_UNAUTHORIZED -> CallLookupResult.Unauthorized
                            else -> CallLookupResult.HttpError(response.code)
                        }
                    }
                }
            } catch (e: IOException) {
                CallLookupResult.Network
            }
    }
}

private fun findCallId(
    body: String,
    callSid: String,
): String? {
    return try {
        val calls = JSONObject(body).optJSONArray("calls") ?: return null
        (0 until calls.length()).firstNotNullOfOrNull { index ->
            val item = calls.optJSONObject(index) ?: return@firstNotNullOfOrNull null
            item.optString("id").takeIf { item.optString("call_sid") == callSid && isCallId(it) }
        }
    } catch (ignored: JSONException) {
        null
    }
}
