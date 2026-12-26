package com.drusty.app.data

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONException
import org.json.JSONObject
import java.io.IOException

private const val HTTP_UNAUTHORIZED = 401
private const val HTTP_NOT_FOUND = 404
private const val HTTP_CONFLICT = 409
private const val HTTP_UNAVAILABLE = 503
private const val HTTP_SERVER_ERROR = 500
private val TOKEN_JSON = "application/json; charset=utf-8".toMediaType()

/** Short-lived room-scoped LiveKit join token returned by T-088. */
data class VoiceToken(
    val room: String,
    val token: String,
    val url: String,
    val expiresInSeconds: Int,
) {
    /** Never expose the join token through logs or string interpolation. */
    override fun toString(): String =
        "VoiceToken(room=$room, url=$url, expiresInSeconds=$expiresInSeconds, token=<redacted>)"
}

/** Typed failures when minting a voice-room token. */
sealed interface VoiceTokenError {
    /** Stored server URL is not a valid http(s) URL. */
    data object InvalidUrl : VoiceTokenError

    /** Session expired / missing; owner must log in again. */
    data object Unauthorized : VoiceTokenError

    /** No call row matches the notification's `call_sid`. */
    data object NotFound : VoiceTokenError

    /** Call already ended on the server. */
    data object NotActive : VoiceTokenError

    /** Server has no LiveKit voice room configured (T-088 503). */
    data object Unconfigured : VoiceTokenError

    /** Unexpected HTTP status from the admin API. */
    data class Server(
        val status: Int,
    ) : VoiceTokenError

    /** Could not reach the server (Tailscale down, timeout). */
    data object Network : VoiceTokenError
}

/** Outcome of minting a voice-room token. */
sealed interface VoiceTokenResult {
    /** Token ready for `room.connect(url, token)`. */
    data class Success(
        val token: VoiceToken,
    ) : VoiceTokenResult

    /** Token could not be minted. */
    data class Failure(
        val error: VoiceTokenError,
    ) : VoiceTokenResult
}

/** Mints short-lived LiveKit room tokens through T-088. */
interface VoiceTokenSource {
    /** Mints a room token for [callSid] using the saved session [baseUrl]/[token]. */
    suspend fun mint(
        baseUrl: String,
        token: String,
        callSid: String,
        callIdHint: String?,
    ): VoiceTokenResult
}

/** True when retrying the same request cannot succeed until something changes. */
internal fun VoiceTokenError.isPermanent(): Boolean =
    when (this) {
        VoiceTokenError.InvalidUrl,
        VoiceTokenError.Unauthorized,
        VoiceTokenError.NotFound,
        VoiceTokenError.NotActive,
        VoiceTokenError.Unconfigured,
        -> true
        is VoiceTokenError.Server -> status < HTTP_SERVER_ERROR
        VoiceTokenError.Network -> false
    }

/**
 * Resolves the call id (when the push has no valid UUID) and mints a
 * short-lived LiveKit join token via `POST /calls/{call_id}/voice-token`.
 * The token is never logged.
 */
class VoiceTokenApi(
    private val client: OkHttpClient,
) : VoiceTokenSource {
    override suspend fun mint(
        baseUrl: String,
        token: String,
        callSid: String,
        callIdHint: String?,
    ): VoiceTokenResult {
        val cleanBase = baseUrl.trimEnd('/')
        if ("$cleanBase/calls".toHttpUrlOrNull() == null) {
            return VoiceTokenResult.Failure(VoiceTokenError.InvalidUrl)
        }
        return when (val lookup = lookupCallId(client, cleanBase, token, callSid, callIdHint)) {
            is CallLookupResult.Found -> postToken(cleanBase, token, lookup.callId)
            CallLookupResult.NotFound -> VoiceTokenResult.Failure(VoiceTokenError.NotFound)
            CallLookupResult.Unauthorized -> VoiceTokenResult.Failure(VoiceTokenError.Unauthorized)
            CallLookupResult.InvalidUrl -> VoiceTokenResult.Failure(VoiceTokenError.InvalidUrl)
            CallLookupResult.Network -> VoiceTokenResult.Failure(VoiceTokenError.Network)
            is CallLookupResult.HttpError -> VoiceTokenResult.Failure(VoiceTokenError.Server(lookup.status))
        }
    }

    private suspend fun postToken(
        baseUrl: String,
        token: String,
        callId: String,
    ): VoiceTokenResult {
        val url =
            "$baseUrl/calls/$callId/voice-token"
                .toHttpUrlOrNull()
                ?: return VoiceTokenResult.Failure(VoiceTokenError.InvalidUrl)
        val request =
            Request
                .Builder()
                .url(url)
                .header("Cookie", "$SESSION_COOKIE=$token")
                .post("{}".toRequestBody(TOKEN_JSON))
                .build()
        return try {
            withContext(Dispatchers.IO) {
                client.newCall(request).execute().use { response ->
                    when {
                        response.isSuccessful -> parseToken(response.body?.string().orEmpty())
                        response.code == HTTP_UNAUTHORIZED -> VoiceTokenResult.Failure(VoiceTokenError.Unauthorized)
                        response.code == HTTP_NOT_FOUND -> VoiceTokenResult.Failure(VoiceTokenError.NotFound)
                        response.code == HTTP_CONFLICT -> VoiceTokenResult.Failure(VoiceTokenError.NotActive)
                        response.code == HTTP_UNAVAILABLE -> VoiceTokenResult.Failure(VoiceTokenError.Unconfigured)
                        else -> VoiceTokenResult.Failure(VoiceTokenError.Server(response.code))
                    }
                }
            }
        } catch (e: IOException) {
            VoiceTokenResult.Failure(VoiceTokenError.Network)
        }
    }

    private fun parseToken(body: String): VoiceTokenResult {
        val json =
            try {
                JSONObject(body)
            } catch (ignored: JSONException) {
                return VoiceTokenResult.Failure(VoiceTokenError.Server(HTTP_SERVER_ERROR))
            }
        val room = json.optString("room").takeIf { it.isNotBlank() }
        val token = json.optString("token").takeIf { it.isNotBlank() }
        val url = json.optString("url").takeIf { it.isNotBlank() }
        val expires = json.optInt("expires_in", 0)
        val complete = room != null && token != null && url != null
        return if (!complete || expires <= 0) {
            VoiceTokenResult.Failure(VoiceTokenError.Server(HTTP_SERVER_ERROR))
        } else {
            VoiceTokenResult.Success(
                VoiceToken(
                    room = room.orEmpty(),
                    token = token.orEmpty(),
                    url = url.orEmpty(),
                    expiresInSeconds = expires,
                ),
            )
        }
    }
}
