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

private val DIGEST_JSON = "application/json; charset=utf-8".toMediaType()

/** Network client for the digest feed (`GET /calls`) and thumbs feedback. */
class DigestApi(
    private val client: OkHttpClient,
) {
    /** `GET /calls?limit={limit}` — newest calls with summaries and feedback. */
    suspend fun fetchCalls(
        baseUrl: String,
        token: String,
        limit: Int = DEFAULT_FEED_LIMIT,
    ): DigestResult {
        val url =
            "$baseUrl/calls?limit=$limit".toHttpUrlOrNull()
                ?: return DigestResult.Failure(DigestError.InvalidUrl)
        val request =
            Request
                .Builder()
                .url(url)
                .header("Cookie", "$SESSION_COOKIE=$token")
                .get()
                .build()
        return try {
            withContext(Dispatchers.IO) {
                client.newCall(request).execute().use { response ->
                    if (response.isSuccessful) {
                        parseFeed(response.body?.string().orEmpty())
                    } else {
                        DigestResult.Failure(errorFor(response.code))
                    }
                }
            }
        } catch (e: IOException) {
            DigestResult.Failure(DigestError.Network)
        }
    }

    /** `POST /calls/{callId}/feedback` with `{"rating":"up"|"down"}`. */
    suspend fun sendFeedback(
        baseUrl: String,
        token: String,
        callId: String,
        rating: String,
    ): FeedbackResult {
        val url =
            "$baseUrl/calls/$callId/feedback".toHttpUrlOrNull()
                ?: return FeedbackResult.Failure(DigestError.InvalidUrl)
        val payload = JSONObject().put("rating", rating).toString().toRequestBody(DIGEST_JSON)
        val request =
            Request
                .Builder()
                .url(url)
                .header("Cookie", "$SESSION_COOKIE=$token")
                .post(payload)
                .build()
        return try {
            withContext(Dispatchers.IO) {
                client.newCall(request).execute().use { response ->
                    if (response.isSuccessful) {
                        FeedbackResult.Success(rating)
                    } else {
                        FeedbackResult.Failure(errorFor(response.code))
                    }
                }
            }
        } catch (e: IOException) {
            FeedbackResult.Failure(DigestError.Network)
        }
    }

    private fun parseFeed(body: String): DigestResult =
        try {
            val array = JSONObject(body).getJSONArray("calls")
            val calls = (0 until array.length()).map { index -> parseDigestCall(array.getJSONObject(index)) }
            DigestResult.Success(calls, System.currentTimeMillis())
        } catch (ignored: JSONException) {
            DigestResult.Failure(DigestError.Server(HTTP_SERVER_ERROR))
        }

    private fun errorFor(status: Int): DigestError =
        if (status == HTTP_UNAUTHORIZED) DigestError.Unauthorized else DigestError.Server(status)

    companion object {
        /** Feed page size requested by the app (server caps at 100). */
        const val DEFAULT_FEED_LIMIT = 50
        private const val HTTP_UNAUTHORIZED = 401
        private const val HTTP_SERVER_ERROR = 500
    }
}
