package com.drusty.app.di

import com.drusty.app.call.AndroidCallSessionRuntime
import com.drusty.app.call.AndroidVoiceLegFactory
import com.drusty.app.call.CallSessionRuntime
import com.drusty.app.call.VoiceLegFactory
import com.drusty.app.data.AndroidContactsSource
import com.drusty.app.data.AuthApi
import com.drusty.app.data.AuthRepository
import com.drusty.app.data.ContactsApi
import com.drusty.app.data.ContactsRepository
import com.drusty.app.data.ContactsSource
import com.drusty.app.data.ContactsStore
import com.drusty.app.data.DefaultAuthRepository
import com.drusty.app.data.DefaultContactsRepository
import com.drusty.app.data.DefaultDigestRepository
import com.drusty.app.data.DigestApi
import com.drusty.app.data.DigestCache
import com.drusty.app.data.DigestRepository
import com.drusty.app.data.PrefsContactsStore
import com.drusty.app.data.PrefsDigestCache
import com.drusty.app.data.PrefsSessionStore
import com.drusty.app.data.SessionStore
import com.drusty.app.data.VoiceTokenApi
import com.drusty.app.data.VoiceTokenSource
import com.drusty.app.notifications.AndroidNotificationSettingsGateway
import com.drusty.app.notifications.CallActionApi
import com.drusty.app.notifications.CallActions
import com.drusty.app.notifications.DefaultFcmTokenProvider
import com.drusty.app.notifications.FcmTokenProvider
import com.drusty.app.notifications.FcmTokenStore
import com.drusty.app.notifications.NotificationSettingsGateway
import com.drusty.app.notifications.PrefsFcmTokenStore
import com.drusty.app.ui.call.CallViewModel
import com.drusty.app.ui.contacts.ContactsViewModel
import com.drusty.app.ui.digest.DigestViewModel
import com.drusty.app.ui.login.LoginViewModel
import com.drusty.app.ui.notifications.NotificationsViewModel
import okhttp3.OkHttpClient
import org.koin.android.ext.koin.androidContext
import org.koin.androidx.viewmodel.dsl.viewModel
import org.koin.dsl.module
import java.util.concurrent.TimeUnit

private const val TIMEOUT_SECONDS = 10L

/** Koin graph: networking, session storage, repositories, view models. */
val appModule =
    module {
        single {
            OkHttpClient
                .Builder()
                .connectTimeout(TIMEOUT_SECONDS, TimeUnit.SECONDS)
                .readTimeout(TIMEOUT_SECONDS, TimeUnit.SECONDS)
                .writeTimeout(TIMEOUT_SECONDS, TimeUnit.SECONDS)
                .retryOnConnectionFailure(true)
                .build()
        }
        single<SessionStore> { PrefsSessionStore(androidContext()) }
        single { AuthApi(get()) }
        single<AuthRepository> { DefaultAuthRepository(get(), get()) }
        single<ContactsSource> { AndroidContactsSource(androidContext()) }
        single<ContactsStore> { PrefsContactsStore(androidContext()) }
        single { ContactsApi(get()) }
        single<ContactsRepository> { DefaultContactsRepository(get(), get(), get(), get()) }
        viewModel { LoginViewModel(get()) }
        viewModel { ContactsViewModel(get()) }
        single<DigestCache> { PrefsDigestCache(androidContext()) }
        single { DigestApi(get()) }
        single<DigestRepository> { DefaultDigestRepository(get(), get(), get()) }
        viewModel { DigestViewModel(get()) }
        single<FcmTokenStore> { PrefsFcmTokenStore(androidContext()) }
        single<FcmTokenProvider> { DefaultFcmTokenProvider(androidContext(), get()) }
        single<NotificationSettingsGateway> { AndroidNotificationSettingsGateway(androidContext()) }
        single { CallActionApi(get()) }
        single<CallActions> { get<CallActionApi>() }
        single<VoiceTokenSource> { VoiceTokenApi(get()) }
        single<VoiceLegFactory> { AndroidVoiceLegFactory(androidContext()) }
        single<CallSessionRuntime> { AndroidCallSessionRuntime(androidContext()) }
        viewModel { NotificationsViewModel(get(), get()) }
        viewModel { CallViewModel(get(), get(), get(), get(), get()) }
    }
