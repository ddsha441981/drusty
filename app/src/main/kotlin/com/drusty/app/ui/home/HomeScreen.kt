package com.drusty.app.ui.home

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import com.drusty.app.R
import com.drusty.app.data.AuthRepository
import com.drusty.app.ui.theme.Spacing
import org.koin.compose.koinInject

/** Home screen shown after a successful login: server, contacts, logout. */
@Composable
fun HomeScreen(
    onLoggedOut: () -> Unit,
    onOpenContacts: () -> Unit,
    onOpenDigest: () -> Unit,
    onOpenNotifications: () -> Unit,
    repository: AuthRepository = koinInject(),
) {
    val session = remember { repository.savedSession() }
    Scaffold { padding ->
        Column(
            modifier =
                Modifier
                    .fillMaxSize()
                    .padding(padding)
                    .padding(Spacing.Lg),
            verticalArrangement = Arrangement.Center,
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text(
                text = stringResource(R.string.home_title),
                style = MaterialTheme.typography.headlineSmall,
            )
            Spacer(Modifier.height(Spacing.Lg))
            Text(
                text = stringResource(R.string.home_server_label),
                style = MaterialTheme.typography.labelMedium,
            )
            Text(
                text = session?.baseUrl ?: stringResource(R.string.home_unknown_server),
                style = MaterialTheme.typography.bodyLarge,
            )
            Spacer(Modifier.height(Spacing.Lg))
            Button(
                onClick = onOpenContacts,
                modifier = Modifier.fillMaxWidth().heightIn(min = Spacing.TouchTarget),
            ) {
                Text(stringResource(R.string.home_contacts_button))
            }
            Spacer(Modifier.height(Spacing.Sm))
            Button(
                onClick = onOpenDigest,
                modifier = Modifier.fillMaxWidth().heightIn(min = Spacing.TouchTarget),
            ) {
                Text(stringResource(R.string.home_digest_button))
            }
            Spacer(Modifier.height(Spacing.Sm))
            Button(
                onClick = onOpenNotifications,
                modifier = Modifier.fillMaxWidth().heightIn(min = Spacing.TouchTarget),
            ) {
                Text(stringResource(R.string.home_notifications_button))
            }
            Spacer(Modifier.height(Spacing.Sm))
            Button(
                onClick = {
                    repository.logout()
                    onLoggedOut()
                },
                modifier = Modifier.fillMaxWidth().heightIn(min = Spacing.TouchTarget),
            ) {
                Text(stringResource(R.string.logout_button))
            }
        }
    }
}
