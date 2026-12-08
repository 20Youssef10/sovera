import java.util.Base64

plugins {
    id("com.android.application")
}

repositories {
    google()
    mavenCentral()
}

/// Reads the single source of truth from the workspace manifest (ADR-0016 D7).
fun workspaceVersion(): String {
    val manifest = file("${rootProject.projectDir.parentFile}/Cargo.toml")
    val pattern = Regex("""^version\s*=\s*"([^"]+)"""", RegexOption.MULTILINE)
    return pattern.find(manifest.readText())?.groupValues?.get(1) ?: "0.0.0"
}

android {
    namespace = "com.exapps.sovera"
    compileSdk = 35
    ndkVersion = "30.0.16248370"

    defaultConfig {
        applicationId = "com.exapps.sovera"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = workspaceVersion()

        // cargo-ndk emits exactly these three ABIs into src/main/jniLibs.
        ndk {
            abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64")
        }
    }

    splits {
        abi {
            isEnable = true
            reset()
            include("arm64-v8a", "armeabi-v7a", "x86_64")
            isUniversalApk = false
        }
    }

    sourceSets {
        getByName("main") {
            jniLibs.srcDirs("src/main/jniLibs")
            // java/ and res/ use the standard locations; the Java bridge agent
            // owns src/main/java and this build script does not create it.
        }
    }

    packagingOptions {
        // Required by the embedded-dex AccessKit bridge (ADR-0013/0016).
        dex {
            useLegacyPackaging = false
        }
    }

    signingConfigs {
        create("release") {
            val keystorePath = System.getenv("ANDROID_KEYSTORE_FILE")
            val keystoreBase64 = System.getenv("ANDROID_KEYSTORE_BASE64")
            if (!keystorePath.isNullOrBlank()) {
                storeFile = file(keystorePath)
            } else if (!keystoreBase64.isNullOrBlank()) {
                val decoded = layout.buildDirectory.file("release-keystore.jks").get().asFile
                decoded.parentFile.mkdirs()
                decoded.writeBytes(Base64.getDecoder().decode(keystoreBase64))
                storeFile = decoded
            }
            storePassword = System.getenv("ANDROID_KEYSTORE_PASSWORD")
            keyAlias = System.getenv("ANDROID_KEY_ALIAS")
            keyPassword = System.getenv("ANDROID_KEY_PASSWORD")
        }
    }

    buildTypes {
        getByName("debug") {
            isDebuggable = true
        }
        getByName("release") {
            isMinifyEnabled = false
            // Unsigned/dev-signed by default so CI and local dev both work.
            // Real signing is exclusively env-driven; no keystore is committed.
            val canSign = !System.getenv("ANDROID_KEYSTORE_PASSWORD").isNullOrBlank() &&
                !System.getenv("ANDROID_KEY_ALIAS").isNullOrBlank() &&
                !System.getenv("ANDROID_KEY_PASSWORD").isNullOrBlank() &&
                (!System.getenv("ANDROID_KEYSTORE_FILE").isNullOrBlank() ||
                    !System.getenv("ANDROID_KEYSTORE_BASE64").isNullOrBlank())
            signingConfig = if (canSign) {
                signingConfigs.getByName("release")
            } else {
                signingConfigs.getByName("debug")
            }
        }
    }

    buildFeatures {
        aidl = false
        buildConfig = false
        resValues = false
        viewBinding = false
    }

    // SafBridge.java uses Java 16+ pattern-matching instanceof; AGP 8.7 still
    // defaults to Java 8 source compatibility. JDK 17 is installed in CI.
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
    // SafBridge.java uses ActivityResultRegistry / ActivityResultContracts /
    // ActivityOptionsCompat and LifecycleOwner / LifecycleRegistry. Versions
    // are pinned to stable releases verified compatible with compileSdk 35
    // and AGP 8.7.
    implementation("androidx.activity:activity:1.9.3")
    implementation("androidx.lifecycle:lifecycle-runtime:2.8.7")
    implementation("androidx.core:core:1.13.1")
}
