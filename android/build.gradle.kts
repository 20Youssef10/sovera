// Top-level build file for the SOVERA Android shell.
//
// Gradle never invokes Cargo: Rust .so artefacts are produced by cargo-ndk in
// CI and uploaded before this project is assembled (ADR-0016 D1/D6).

plugins {
    id("com.android.application") version "8.7.0" apply false
}

tasks.register<Delete>("clean") {
    delete(rootProject.layout.buildDirectory)
}
