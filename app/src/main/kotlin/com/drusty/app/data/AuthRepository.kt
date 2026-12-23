package com.drusty.app.data

/** Authentication entry point for the UI layer. */
interface AuthRepository {
    /** Returns the persisted session, if any. */
    fun savedSession(): Session?

    /** Validates the inputs, logs in, and persists the session on success. */
    suspend fun login(
        rawUrl: String,
        password: String,
    ): AuthResult

    /** Re-checks the stored session against `/auth/session`; clears it when stale. */
    suspend fun verifySavedSession(): Boolean

    /** Drops the stored session. */
    fun logout()
}

/** Default implementation wiring [AuthApi] to [SessionStore]. */
class DefaultAuthRepository(
    private val api: AuthApi,
    private val store: SessionStore,
) : AuthRepository {
    override fun savedSession(): Session? = store.load()

    override suspend fun login(
        rawUrl: String,
        password: String,
    ): AuthResult {
        val baseUrl = normalizeBaseUrl(rawUrl) ?: return AuthResult.Failure(AuthError.InvalidUrl)
        val result = api.login(baseUrl, password)
        if (result is AuthResult.Success) {
            store.save(Session(baseUrl, result.sessionToken))
        }
        return result
    }

    override suspend fun verifySavedSession(): Boolean {
        val session = store.load()
        val valid = session != null && api.checkSession(session.baseUrl, session.sessionToken)
        if (!valid) store.clear()
        return valid
    }

    override fun logout() {
        store.clear()
    }
}
