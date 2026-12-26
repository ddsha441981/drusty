package com.drusty.app.notifications

import com.drusty.app.data.SESSION_COOKIE
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import org.json.JSONException
import org.json.JSONObject
import java.io.IOException
import java.util.UUID

private const val HTTP_BAD_REQUEST = 400
private const val HTTP_UNAUTHORIZED = 401
private const val HTTP_NOT_FOUND = 404
private const val HTTP_CONFLICT = 409
private const val HTTP_SERVER_ERROR = 500
private const val CALL_LIST_LIMIT = 50
private val ACTION_JSON = "application/json; charset=utf-8".toMediaType()

/** Typed failures when a notification action is dispatched. */
sealed interface CallActionError {
    /** Stored server URL is not a valid http(s) URL. */
    data object InvalidUrl : CallActionError

    /** Session expired / missing; owner must log in again. */
    data object Unauthorized : CallActionError

    /** No call row matches the notification's `call_sid`. */
    data object NotFound : CallActionError

    /** Call row exists but has no live session control channel. */
    data object NotLive : CallActionError

    /** Server rejected the action for the current call state. */
    data class InvalidState(
        val state: String?,
    ) : CallActionError

    /** Unexpected HTTP status from the admin API. */
    data class Server(
        val status: Int,
    ) : CallActionError

    /** Could not reach the server (Tailscale down, timeout). */
    data object Network : CallActionError
}

/** Outcome of tapping Accept / Message / Decline on a notification. */
sealed interface CallActionResult {
    /** Server applied (or deduplicated) the action and returned the new state. */
    data class Success(
        val state: String,
        val status: String,
    ) : CallActionResult

    /** Action could not be dispatched. */
    data class Failure(
        val error: CallActionError,
    ) : CallActionResult
}

/**
 * Resolves the call row id (via `GET /calls` when the push has no `call_id`)
 * and posts the T-048 action endpoint with the stored session cookie.
 */
class CallActionApi(
    private val client: OkHttpClient,
) {
    /** Performs [action] for [callSid] using the saved session [baseUrl]/[token]. */
    suspend fun perform(
        baseUrl: String,
        token: String,
        callSid: String,
        callIdHint: String?,
        action: CallAction,
    ): CallActionResult {
        val cleanBase = baseUrl.trimEnd('/')
        if ("$cleanBase/calls".toHttpUrlOrNull() == null) {
            return CallActionResult.Failure(CallActionError.InvalidUrl)
        }
        return try {
            withContext(Dispatchers.IO) {
                val callId = callIdHint?.takeIf { isCallId(it) } ?: resolveCallId(cleanBase, token, callSid)
                if (callId == null) return@withContext CallActionResult.Failure(CallActionError.NotFound)
                postAction(cleanBase, token, callId, action)
            }
        } catch (e: IOException) {
            CallActionResult.Failure(CallActionError.Network)
        }
    }

    private fun resolveCallId(
        baseUrl: String,
        token: String,
        callSid: String,
    ): String? {
        val url = "$baseUrl/calls?limit=$CALL_LIST_LIMIT".toHttpUrlOrNull() ?: return null
        val request =
            Request
                .Builder()
                .url(url)
                .header("Cookie", "$SESSION_COOKIE=$token")
                .get()
                .build()
        return client.newCall(request).execute().use { response ->
            if (response.isSuccessful) findCallId(response.body?.string().orEmpty(), callSid) else null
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

    private fun postAction(
        baseUrl: String,
        token: String,
        callId: String,
        action: CallAction,
    ): CallActionResult {
        val url =
            "$baseUrl/calls/$callId/${action.slug}"
                .toHttpUrlOrNull()
                ?: return CallActionResult.Failure(CallActionError.InvalidUrl)
        val request =
            Request
                .Builder()
                .url(url)
                .header("Cookie", "$SESSION_COOKIE=$token")
                .header("Idempotency-Key", UUID.randomUUID().toString())
                .post("{}".toRequestBody(ACTION_JSON))
                .build()
        client.newCall(request).execute().use { response -> return parseActionResponse(response) }
    }

    private fun parseActionResponse(response: Response): CallActionResult =
        when {
            response.isSuccessful -> parseSuccess(response.body?.string().orEmpty())
            response.code == HTTP_UNAUTHORIZED -> CallActionResult.Failure(CallActionError.Unauthorized)
            response.code == HTTP_NOT_FOUND -> CallActionResult.Failure(CallActionError.NotFound)
            response.code == HTTP_CONFLICT -> parseConflict(response.body?.string().orEmpty())
            response.code == HTTP_BAD_REQUEST -> CallActionResult.Failure(CallActionError.Server(HTTP_BAD_REQUEST))
            else -> CallActionResult.Failure(CallActionError.Server(response.code))
        }

    private fun parseSuccess(body: String): CallActionResult {
        val json =
            try {
                JSONObject(body)
            } catch (ignored: JSONException) {
                return CallActionResult.Failure(CallActionError.Server(HTTP_SERVER_ERROR))
            }
        val state = json.optString("state").takeIf { it.isNotBlank() }
        return if (state == null) {
            CallActionResult.Failure(CallActionError.Server(HTTP_SERVER_ERROR))
        } else {
            CallActionResult.Success(state = state, status = json.optString("status", "applied"))
        }
    }

    private fun parseConflict(body: String): CallActionResult {
        val json =
            try {
                JSONObject(body)
            } catch (ignored: JSONException) {
                return CallActionResult.Failure(CallActionError.Server(HTTP_CONFLICT))
            }
        return when (json.optString("error")) {
            "call not live" -> CallActionResult.Failure(CallActionError.NotLive)
            "invalid state" ->
                CallActionResult.Failure(
                    CallActionError.InvalidState(json.optString("state").takeIf { it.isNotBlank() }),
                )
            else -> CallActionResult.Failure(CallActionError.Server(HTTP_CONFLICT))
        }
    }
}
