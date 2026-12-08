pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    // The app module declares its own repositories; PREFER_PROJECT keeps that
    // declaration legal (FAIL_ON_PROJECT_REPOS would fail configuration).
    repositoriesMode.set(RepositoriesMode.PREFER_PROJECT)
    repositories {
        google()
        mavenCentral()
    }
}

rootProject.name = "sovera-android"
include(":app")
