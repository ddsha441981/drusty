import groovy.json.JsonSlurper

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.android)
    alias(libs.plugins.kotlin.compose)
    alias(libs.plugins.detekt)
    alias(libs.plugins.ktlint)
}

val firebaseConfig: Map<String, String> =
    run {
        val file = rootProject.file("google-services.json")
        if (!file.exists()) {
            mapOf(
                "appId" to "",
                "apiKey" to "",
                "projectId" to "",
                "senderId" to "",
                "storageBucket" to "",
            )
        } else {
            val json = JsonSlurper().parse(file) as? Map<*, *> ?: emptyMap<Any, Any>()
            val projectInfo = json["project_info"] as? Map<*, *> ?: emptyMap<Any, Any>()
            val client = (json["client"] as? List<*>)?.firstOrNull() as? Map<*, *> ?: emptyMap<Any, Any>()
            val clientInfo = client["client_info"] as? Map<*, *> ?: emptyMap<Any, Any>()
            val apiKey =
                ((client["api_key"] as? List<*>)?.firstOrNull() as? Map<*, *>)
                    ?.get("current_key") as? String ?: ""
            mapOf(
                "appId" to (clientInfo["mobilesdk_app_id"] as? String ?: ""),
                "apiKey" to apiKey,
                "projectId" to (projectInfo["project_id"] as? String ?: ""),
                "senderId" to (projectInfo["project_number"] as? String ?: ""),
                "storageBucket" to (projectInfo["storage_bucket"] as? String ?: ""),
            )
        }
    }

fun buildConfigString(value: String): String = "\"" + value.replace("\\", "\\\\").replace("\"", "\\\"") + "\""

android {
    namespace = "com.drusty.app"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.drusty.app"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
        buildConfigField("String", "FIREBASE_APP_ID", buildConfigString(firebaseConfig["appId"].orEmpty()))
        buildConfigField("String", "FIREBASE_API_KEY", buildConfigString(firebaseConfig["apiKey"].orEmpty()))
        buildConfigField("String", "FIREBASE_PROJECT_ID", buildConfigString(firebaseConfig["projectId"].orEmpty()))
        buildConfigField("String", "FIREBASE_SENDER_ID", buildConfigString(firebaseConfig["senderId"].orEmpty()))
        buildConfigField(
            "String",
            "FIREBASE_STORAGE_BUCKET",
            buildConfigString(firebaseConfig["storageBucket"].orEmpty()),
        )
    }

    buildTypes {
        release {
            isMinifyEnabled = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    lint {
        abortOnError = true
        warningsAsErrors = true
        checkReleaseBuilds = true
        checkDependencies = false
        // OldTargetApi: targetSdk 35 is the max AGP 8.7.3 is tested against; bump
        // toolchain (AGP + compileSdk/targetSdk 36) together in a later ticket.
        disable += setOf("GradleDependency", "AndroidGradlePluginVersion", "NewerVersionAvailable", "OldTargetApi")
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
    }
}

ktlint {
    version.set(libs.versions.ktlint.get())
}

// CI G-app runs `./gradlew ktlint detekt lint test`; alias the aggregate check task.
tasks.register("ktlint") {
    group = "verification"
    description = "Runs ktlint checks over all source sets."
    dependsOn("ktlintCheck")
}

detekt {
    config.setFrom(files("config/detekt/detekt.yml"))
    buildUponDefaultConfig = true
    parallel = true
    basePath = projectDir.absolutePath
    source.setFrom(files("src/main/kotlin", "src/test/kotlin"))
}

dependencies {
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.lifecycle.runtime.ktx)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    implementation(libs.androidx.activity.compose)
    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.compose.material3)
    implementation(libs.androidx.navigation.compose)
    implementation(libs.koin.android)
    implementation(libs.koin.compose)
    implementation(libs.koin.androidx.compose)
    implementation(libs.okhttp)
    implementation(libs.kotlinx.coroutines.android)
    implementation(platform(libs.firebase.bom))
    implementation(libs.firebase.messaging)
    implementation(libs.livekit.android)

    testImplementation(libs.junit)
    testImplementation(libs.kotlinx.coroutines.test)
    testImplementation(libs.okhttp.mockwebserver)
    testImplementation(libs.json)
}
