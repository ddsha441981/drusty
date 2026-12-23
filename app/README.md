# drusty companion app (Kotlin / Android)

Android companion app for the drusty AI call secretary (T-067 scaffold):
Kotlin 2.0, Jetpack Compose + Material3, Navigation Compose, Koin DI, OkHttp.
minSdk 26, targetSdk/compileSdk 35. Single Gradle project rooted at `app/`.

## Connect over Tailscale

The app logs into the same admin API the browser panel uses
(`POST /auth/login`, session cookie `drusty_session`, 12 h TTL). The server is
never exposed publicly — reach it over your tailnet:

1. Install Tailscale on the phone and sign in to the same tailnet as the server.
2. Expose admin-api on the tailnet, either:
   - `tailscale serve --bg 8081` on the server → enter
     `https://<host>.<tailnet>.ts.net` in the app, or
   - reach the tailnet IP directly → enter `http://100.x.y.z:8081`.
3. Enter the admin password (`ADMIN_PASSWORD` on the server) and tap **Log in**.

The app stores the server URL + session token in app-private SharedPreferences
(never the password). On cold start a stored session is verified against
`GET /auth/session`; logout clears it. Wrong password → 401 message; five
failures per minute → 429 with a "try again in N s" message.

Debug builds allow cleartext HTTP (`src/debug/AndroidManifest.xml`) so an
emulator can hit a dev server via `http://10.0.2.2:8081`; release expects HTTPS.

## Build and checks

Requires JDK 17 and the Android SDK (platform 35, build-tools 35).

```bash
cd app
./gradlew ktlint detekt lint test      # CI G-app gate
./gradlew assembleDebug                # app/build/outputs/apk/debug/drusty-app-debug.apk
./gradlew ktlintFormat                 # auto-format
```

Lints: ktlint (official style, 120 cols, `.editorconfig`), detekt
(`config/detekt/detekt.yml`: LongMethod 60, TooManyFunctions, MagicNumber
tuned, ForbiddenMethodCall `print`/`println`/`Log.e`/`Log.w` to keep PII out of
logcat), Android lint with `warningsAsErrors`.

## Layout

```
src/main/kotlin/com/drusty/app/
  DrustyApp.kt          Application: startKoin(appModule)
  MainActivity.kt       single activity, edge-to-edge Compose host
  di/AppModule.kt       Koin graph (OkHttp, session store, auth, view model)
  data/                 SessionStore, AuthApi (OkHttp), AuthRepository
  ui/theme/             Material3 theme + Spacing tokens
  ui/navigation/        Routes + DrustyNavHost (login ↔ home)
  ui/login/             LoginViewModel + LoginScreen
  ui/home/              HomeScreen (connected + logout)
src/test/kotlin/com/drusty/app/   JVM unit tests (MockWebServer, fake repo)
```
