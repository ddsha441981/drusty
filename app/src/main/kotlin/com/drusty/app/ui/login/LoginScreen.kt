package com.drusty.app.ui.login

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.drusty.app.R
import com.drusty.app.ui.theme.Spacing
import org.koin.androidx.compose.koinViewModel

/** Login screen: server URL + admin password against admin-api auth. */
@Composable
fun LoginScreen(
    onLoggedIn: () -> Unit,
    viewModel: LoginViewModel = koinViewModel(),
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    LaunchedEffect(state.navigateToHome) {
        if (state.navigateToHome) {
            viewModel.onNavigated()
            onLoggedIn()
        }
    }
    Scaffold { padding ->
        if (state.isCheckingSession) {
            SessionCheck(padding)
        } else {
            LoginForm(state, viewModel, padding)
        }
    }
}

@Composable
private fun SessionCheck(padding: PaddingValues) {
    Box(
        modifier = Modifier.fillMaxSize().padding(padding),
        contentAlignment = Alignment.Center,
    ) {
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
            CircularProgressIndicator()
            Spacer(Modifier.height(Spacing.Sm))
            Text(
                text = stringResource(R.string.session_checking),
                style = MaterialTheme.typography.bodyMedium,
            )
        }
    }
}

@Composable
private fun LoginForm(
    state: LoginUiState,
    viewModel: LoginViewModel,
    padding: PaddingValues,
) {
    Column(
        modifier =
            Modifier
                .fillMaxSize()
                .padding(padding)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = Spacing.Lg, vertical = Spacing.Lg),
        verticalArrangement = Arrangement.Center,
    ) {
        Text(
            text = stringResource(R.string.login_title),
            style = MaterialTheme.typography.headlineSmall,
        )
        Spacer(Modifier.height(Spacing.Xs))
        Text(
            text = stringResource(R.string.login_subtitle),
            style = MaterialTheme.typography.bodyMedium,
        )
        Spacer(Modifier.height(Spacing.Lg))
        OutlinedTextField(
            value = state.serverUrl,
            onValueChange = viewModel::onServerUrlChange,
            label = { Text(stringResource(R.string.server_url_label)) },
            placeholder = { Text(stringResource(R.string.server_url_placeholder)) },
            singleLine = true,
            enabled = !state.isSubmitting,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, imeAction = ImeAction.Next),
            modifier = Modifier.fillMaxWidth(),
        )
        Spacer(Modifier.height(Spacing.Sm))
        OutlinedTextField(
            value = state.password,
            onValueChange = viewModel::onPasswordChange,
            label = { Text(stringResource(R.string.password_label)) },
            singleLine = true,
            enabled = !state.isSubmitting,
            visualTransformation = PasswordVisualTransformation(),
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Done),
            keyboardActions = KeyboardActions(onDone = { viewModel.submitLogin() }),
            modifier = Modifier.fillMaxWidth(),
        )
        val error = state.error
        if (error != null) {
            Spacer(Modifier.height(Spacing.Sm))
            LoginErrorText(error)
        }
        Spacer(Modifier.height(Spacing.Lg))
        Button(
            onClick = viewModel::submitLogin,
            enabled = !state.isSubmitting,
            modifier = Modifier.fillMaxWidth().heightIn(min = Spacing.TouchTarget),
        ) {
            Text(stringResource(if (state.isSubmitting) R.string.login_loading else R.string.login_button))
        }
    }
}

@Composable
private fun LoginErrorText(error: LoginError) {
    Text(
        text = errorMessage(error),
        color = MaterialTheme.colorScheme.error,
        style = MaterialTheme.typography.bodyMedium,
        modifier = Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Assertive },
    )
}

@Composable
private fun errorMessage(error: LoginError): String =
    when (error) {
        LoginError.BlankUrl -> stringResource(R.string.error_blank_url)
        LoginError.BlankPassword -> stringResource(R.string.error_blank_password)
        LoginError.InvalidUrl -> stringResource(R.string.error_invalid_url)
        LoginError.InvalidCredentials -> stringResource(R.string.error_invalid_credentials)
        is LoginError.RateLimited ->
            error.retryAfterSeconds
                ?.let { stringResource(R.string.error_rate_limited, it) }
                ?: stringResource(R.string.error_rate_limited_unknown)
        LoginError.Network -> stringResource(R.string.error_network)
        is LoginError.Server -> stringResource(R.string.error_server, error.status)
        LoginError.MissingSession -> stringResource(R.string.error_missing_session)
    }
