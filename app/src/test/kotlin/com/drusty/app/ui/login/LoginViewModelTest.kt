package com.drusty.app.ui.login

import com.drusty.app.data.AuthError
import com.drusty.app.data.AuthRepository
import com.drusty.app.data.AuthResult
import com.drusty.app.data.Session
import com.drusty.app.testing.MainDispatcherRule
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private class FakeAuthRepository(
    var saved: Session? = null,
    var verificationResult: Boolean = false,
) : AuthRepository {
    val loginCalls = mutableListOf<Pair<String, String>>()
    var loginResult: AuthResult = AuthResult.Failure(AuthError.Network)

    override fun savedSession(): Session? = saved

    override suspend fun login(
        rawUrl: String,
        password: String,
    ): AuthResult {
        loginCalls += rawUrl to password
        return loginResult
    }

    override suspend fun verifySavedSession(): Boolean = verificationResult

    override fun logout() {
        saved = null
    }
}

@OptIn(ExperimentalCoroutinesApi::class)
class LoginViewModelTest {
    @get:Rule
    val mainDispatcherRule = MainDispatcherRule()

    @Test
    fun blankUrlShowsErrorWithoutCallingRepository() =
        runTest {
            val repository = FakeAuthRepository()
            val viewModel = LoginViewModel(repository)
            viewModel.onPasswordChange("secret")
            viewModel.submitLogin()
            assertEquals(LoginError.BlankUrl, viewModel.state.value.error)
            assertTrue(repository.loginCalls.isEmpty())
        }

    @Test
    fun blankPasswordShowsError() =
        runTest {
            val repository = FakeAuthRepository()
            val viewModel = LoginViewModel(repository)
            viewModel.onServerUrlChange("100.64.0.10:8081")
            viewModel.submitLogin()
            assertEquals(LoginError.BlankPassword, viewModel.state.value.error)
            assertTrue(repository.loginCalls.isEmpty())
        }

    @Test
    fun successfulLoginNavigatesHomeAndTrimsUrl() =
        runTest {
            val repository = FakeAuthRepository()
            repository.loginResult = AuthResult.Success("token")
            val viewModel = LoginViewModel(repository)
            viewModel.onServerUrlChange("  100.64.0.10:8081  ")
            viewModel.onPasswordChange("secret")
            viewModel.submitLogin()
            advanceUntilIdle()
            val state = viewModel.state.value
            assertTrue(state.navigateToHome)
            assertFalse(state.isSubmitting)
            assertNull(state.error)
            assertEquals(listOf("100.64.0.10:8081" to "secret"), repository.loginCalls)
        }

    @Test
    fun rateLimitedFailureMapsWithRetryAfter() =
        runTest {
            val repository = FakeAuthRepository()
            repository.loginResult = AuthResult.Failure(AuthError.RateLimited(30))
            val viewModel = LoginViewModel(repository)
            viewModel.onServerUrlChange("100.64.0.10:8081")
            viewModel.onPasswordChange("secret")
            viewModel.submitLogin()
            advanceUntilIdle()
            assertEquals(LoginError.RateLimited(30), viewModel.state.value.error)
            assertFalse(viewModel.state.value.navigateToHome)
        }

    @Test
    fun invalidCredentialsMapsToLoginError() =
        runTest {
            val repository = FakeAuthRepository()
            repository.loginResult = AuthResult.Failure(AuthError.InvalidCredentials)
            val viewModel = LoginViewModel(repository)
            viewModel.onServerUrlChange("100.64.0.10:8081")
            viewModel.onPasswordChange("wrong")
            viewModel.submitLogin()
            advanceUntilIdle()
            assertEquals(LoginError.InvalidCredentials, viewModel.state.value.error)
        }

    @Test
    fun savedValidSessionSkipsLogin() =
        runTest {
            val repository =
                FakeAuthRepository(
                    saved = Session("http://100.64.0.10:8081", "token"),
                    verificationResult = true,
                )
            val viewModel = LoginViewModel(repository)
            advanceUntilIdle()
            val state = viewModel.state.value
            assertTrue(state.navigateToHome)
            assertFalse(state.isCheckingSession)
            assertEquals("http://100.64.0.10:8081", state.serverUrl)
        }

    @Test
    fun savedStaleSessionPrefillsServerUrl() =
        runTest {
            val repository =
                FakeAuthRepository(
                    saved = Session("http://100.64.0.10:8081", "token"),
                    verificationResult = false,
                )
            val viewModel = LoginViewModel(repository)
            advanceUntilIdle()
            val state = viewModel.state.value
            assertFalse(state.navigateToHome)
            assertFalse(state.isCheckingSession)
            assertEquals("http://100.64.0.10:8081", state.serverUrl)
        }

    @Test
    fun onNavigatedResetsFlag() =
        runTest {
            val repository = FakeAuthRepository()
            repository.loginResult = AuthResult.Success("token")
            val viewModel = LoginViewModel(repository)
            viewModel.onServerUrlChange("100.64.0.10:8081")
            viewModel.onPasswordChange("secret")
            viewModel.submitLogin()
            advanceUntilIdle()
            viewModel.onNavigated()
            assertFalse(viewModel.state.value.navigateToHome)
        }
}
