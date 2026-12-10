pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    // Repositories are declared exactly once, here (WS8 LOW-2): project
    // build files must not widen resolution. FAIL_ON_PROJECT_REPOS makes
    // any future module-level repositories{} block a configuration error,
    // closing the silent project-injection hole PREFER_PROJECT allowed.
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
    }
}

rootProject.name = "sovera-android"
include(":app")
