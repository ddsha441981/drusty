package com.drusty.app

import android.app.Application
import com.drusty.app.di.appModule
import org.koin.android.ext.koin.androidContext
import org.koin.core.context.startKoin

/** Application entry point: starts the Koin DI graph. */
class DrustyApp : Application() {
    override fun onCreate() {
        super.onCreate()
        startKoin {
            androidContext(this@DrustyApp)
            modules(appModule)
        }
    }
}
