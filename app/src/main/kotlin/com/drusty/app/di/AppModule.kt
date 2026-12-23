package com.drusty.app.di

import com.drusty.app.data.AuthApi
import com.drusty.app.data.AuthRepository
import com.drusty.app.data.DefaultAuthRepository
import com.drusty.app.data.PrefsSessionStore
import com.drusty.app.data.SessionStore
import com.drusty.app.ui.login.LoginViewModel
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
        viewModel { LoginViewModel(get()) }
    }
