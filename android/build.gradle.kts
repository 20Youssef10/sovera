// Top-level build file for the SOVERA Android shell.
//
// Gradle never invokes Cargo: Rust .so artefacts are produced by cargo-ndk in
// CI and uploaded before this project is assembled (ADR-0016 D1/D6).

plugins {
    // AGP 8.13.x is the compileSdk/targetSdk 36 (Android 16) generation and
    // pairs with Gradle 8.13 below (WS8 HIGH-2). Play requires targetSdk 36
    // for new apps/updates since 31 Aug 2026, extensions to 1 Nov 2026.
    id("com.android.application") version "8.13.2" apply false
}

tasks.register<Delete>("clean") {
    delete(rootProject.layout.buildDirectory)
}
