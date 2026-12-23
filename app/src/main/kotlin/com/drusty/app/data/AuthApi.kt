package com.drusty.app.data

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import org.json.JSONObject
import java.io.IOException

/** Session cookie name issued by admin-api (`POST /auth/login`). */
const val SESSION_COOKIE = "drusty_session"

private const val MAX_ATTEMPTS = 2
private const val RETRY_DELAY_MS = 250L
private val JSON_MEDIA_TYPE = "application/json; charset=utf-8".toMediaType()

/** Typed login/session failures the UI can branch on. */
sealed interface AuthError {
    /** Server URL did not parse as http(s). */
    data object InvalidUrl : AuthError

    /** `401` from `/auth/login` — wrong admin password. */
    data object InvalidCredentials : AuthError

    /** `429` with the optional `Retry-After` seconds. */
    data class RateLimited(
        val retryAfterSeconds: Int?,
    ) : AuthError

    /** Unexpected non-2xx status. */
    data class Server(
        val status: Int,
    ) : AuthError

    /** Login succeeded but the response carried no `drusty_session` cookie. */
    data object MissingSession : AuthError

    /** Could not reach the server (Tailscale down, wrong URL, timeout). */
    data object Network : AuthError
}

/** Result of a login or session check. */
sealed interface AuthResult {
    data class Success(
        val sessionToken: String,
    ) : AuthResult

    data class Failure(
        val error: AuthError,
    ) : AuthResult
}

/**
 * Normalizes user-typed server addresses: trims, defaults to `http://` when no
 * scheme is given, rejects query/fragment, and drops the trailing slash.
 */
fun normalizeBaseUrl(raw: String): String? {
    val trimmed = raw.trim().trimEnd('/')
    val withScheme =
        if (trimmed.startsWith("http://") || trimmed.startsWith("https://")) {
            trimmed
        } else {
            "http://$trimmed"
        }
    val url = withScheme.toHttpUrlOrNull() ?: return null
    return if (url.query != null || url.fragment != null) null else url.toString().trimEnd('/')
}

/** Extracts the `drusty_session` token from `Set-Cookie` header values. */
internal fun sessionTokenFrom(setCookies: List<String>): String? {
    for (cookie in setCookies) {
        val pair = cookie.substringBefore(';').trim()
        val name = pair.substringBefore('=')
        val value = pair.substringAfter('=', "")
        if (name == SESSION_COOKIE && value.isNotEmpty()) return value
    }
    return null
}

/**
 * Talks to admin-api auth endpoints over OkHttp with explicit timeouts and a
 * single retry on connection failures.
 */
class AuthApi(
    private val client: OkHttpClient,
) {
    /** `POST /auth/login` with `{ "password": … }`; returns the session token on 200. */
    suspend fun login(
        baseUrl: String,
        password: String,
    ): AuthResult {
        val url = "$baseUrl/auth/login".toHttpUrlOrNull() ?: return AuthResult.Failure(AuthError.InvalidUrl)
        val payload = JSONObject().put("password", password).toString().toRequestBody(JSON_MEDIA_TYPE)
        val request =
            Request
                .Builder()
                .url(url)
                .post(payload)
                .build()
        return try {
            executeWithRetry(request).use { response ->
                handleLoginResponse(response)
            }
        } catch (e: IOException) {
            AuthResult.Failure(AuthError.Network)
        }
    }

    /** `GET /auth/session` with the stored session cookie; true when still authenticated. */
    suspend fun checkSession(
        baseUrl: String,
        token: String,
    ): Boolean {
        val url = "$baseUrl/auth/session".toHttpUrlOrNull() ?: return false
        val request =
            Request
                .Builder()
                .url(url)
                .header("Cookie", "$SESSION_COOKIE=$token")
                .get()
                .build()
        return try {
            executeWithRetry(request).use { response -> response.isSuccessful }
        } catch (e: IOException) {
            false
        }
    }

    private fun handleLoginResponse(response: Response): AuthResult =
        when {
            response.isSuccessful -> {
                val token = sessionTokenFrom(response.headers.values("Set-Cookie"))
                if (token == null) {
                    AuthResult.Failure(AuthError.MissingSession)
                } else {
                    AuthResult.Success(token)
                }
            }
            response.code == HTTP_UNAUTHORIZED -> AuthResult.Failure(AuthError.InvalidCredentials)
            response.code == HTTP_TOO_MANY_REQUESTS ->
                AuthResult.Failure(AuthError.RateLimited(response.header("Retry-After")?.toIntOrNull()))
            else -> AuthResult.Failure(AuthError.Server(response.code))
        }

    private suspend fun executeWithRetry(request: Request): Response {
        var lastFailure: IOException? = null
        repeat(MAX_ATTEMPTS) { attempt ->
            try {
                return withContext(Dispatchers.IO) { client.newCall(request).execute() }
            } catch (e: IOException) {
                lastFailure = e
                if (attempt < MAX_ATTEMPTS - 1) delay(RETRY_DELAY_MS)
            }
        }
        throw lastFailure ?: IOException("request failed without an exception")
    }

    private companion object {
        const val HTTP_UNAUTHORIZED = 401
        const val HTTP_TOO_MANY_REQUESTS = 429
    }
}
