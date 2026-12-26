pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
        // Required for LiveKit's audioswitch transitive (T-068, ADR-023).
        maven { url = uri("https://jitpack.io") }
    }
}

rootProject.name = "drusty-app"
