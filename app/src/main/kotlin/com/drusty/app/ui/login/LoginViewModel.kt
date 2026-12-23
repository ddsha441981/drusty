package com.drusty.app.ui.login

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.drusty.app.data.AuthError
import com.drusty.app.data.AuthRepository
import com.drusty.app.data.AuthResult
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** UI-facing login errors, mapped to string resources by the screen. */
sealed interface LoginError {
    /** Server URL field is empty. */
    data object BlankUrl : LoginError

    /** Password field is empty. */
    data object BlankPassword : LoginError

    /** Server URL could not be parsed. */
    data object InvalidUrl : LoginError

    /** Server answered 401. */
    data object InvalidCredentials : LoginError

    /** Server answered 429 with the optional Retry-After seconds. */
    data class RateLimited(
        val retryAfterSeconds: Int?,
    ) : LoginError

    /** Server answered with an unexpected status. */
    data class Server(
        val status: Int,
    ) : LoginError

    /** Login succeeded but no session cookie came back. */
    data object MissingSession : LoginError

    /** Network failure (Tailscale down, wrong host, timeout). */
    data object Network : LoginError
}

/** State rendered by the login screen. */
data class LoginUiState(
    val serverUrl: String = "",
    val password: String = "",
    val isCheckingSession: Boolean = false,
    val isSubmitting: Boolean = false,
    val error: LoginError? = null,
    val navigateToHome: Boolean = false,
)

/** Drives the login screen: cold-start session check, validation, submit. */
class LoginViewModel(
    private val repository: AuthRepository,
) : ViewModel() {
    private val _state = MutableStateFlow(LoginUiState())

    /** Current login screen state. */
    val state: StateFlow<LoginUiState> = _state.asStateFlow()

    init {
        val saved = repository.savedSession()
        if (saved != null) {
            _state.update { it.copy(serverUrl = saved.baseUrl, isCheckingSession = true) }
            viewModelScope.launch {
                val valid = repository.verifySavedSession()
                _state.update { it.copy(isCheckingSession = false, navigateToHome = valid) }
            }
        }
    }

    /** Updates the server URL field and clears any stale error. */
    fun onServerUrlChange(value: String) {
        _state.update { it.copy(serverUrl = value, error = null) }
    }

    /** Updates the password field and clears any stale error. */
    fun onPasswordChange(value: String) {
        _state.update { it.copy(password = value, error = null) }
    }

    /** Resets the navigation flag after the screen has navigated to home. */
    fun onNavigated() {
        _state.update { it.copy(navigateToHome = false) }
    }

    /** Validates the form and submits the login. */
    fun submitLogin() {
        val current = _state.value
        if (current.isSubmitting || current.isCheckingSession) return
        val validation = validate(current.serverUrl, current.password)
        if (validation != null) {
            _state.update { it.copy(error = validation) }
            return
        }
        _state.update { it.copy(isSubmitting = true, error = null) }
        viewModelScope.launch {
            when (val result = repository.login(current.serverUrl.trim(), current.password)) {
                is AuthResult.Success ->
                    _state.update { it.copy(isSubmitting = false, navigateToHome = true) }
                is AuthResult.Failure ->
                    _state.update { it.copy(isSubmitting = false, error = result.error.toLoginError()) }
            }
        }
    }

    private fun validate(
        serverUrl: String,
        password: String,
    ): LoginError? =
        when {
            serverUrl.isBlank() -> LoginError.BlankUrl
            password.isBlank() -> LoginError.BlankPassword
            else -> null
        }
}

private fun AuthError.toLoginError(): LoginError =
    when (this) {
        AuthError.InvalidUrl -> LoginError.InvalidUrl
        AuthError.InvalidCredentials -> LoginError.InvalidCredentials
        is AuthError.RateLimited -> LoginError.RateLimited(retryAfterSeconds)
        is AuthError.Server -> LoginError.Server(status)
        AuthError.MissingSession -> LoginError.MissingSession
        AuthError.Network -> LoginError.Network
    }
