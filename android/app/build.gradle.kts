import org.gradle.BuildAdapter
import org.gradle.BuildResult
import java.io.File
import java.nio.file.Files
import java.nio.file.attribute.PosixFilePermissions
import java.util.Base64

plugins {
    id("com.android.application")
}

// ---------------------------------------------------------------------------
// Workspace version + versionCode (WS8 HIGH-3/HIGH-4 companion scheme)
//
// versionName is the single source of truth in the root Cargo.toml
// ([workspace.package] version, e.g. "0.1.0-alpha.5"). versionCode is
// DERIVED deterministically from it — never a permanent 1:
//
//     versionCode = major * 100_000_000
//                 + minor *     100_000
//                 + patch *       1_000
//                 + qualifierNumber            (0..998 for pre-releases)
//
// A plain release ("0.1.0") uses qualifierNumber 999, which sits above
// every pre-release of the same core version, so codes stay strictly
// monotonic along the normal release line:
//
//     0.1.0-alpha.5 -> 100005
//     0.1.0         -> 100999
//     0.1.1-alpha.1 -> 101001
//     1.0.0         -> 100000999
//
// Constraints this scheme assumes (documented, enforced by the ranges
// above): minor < 1000, patch < 100, pre-release qualifier numbers < 999,
// and major < 21 (Play caps versionCode at 2_100_000_000). CI may override
// with -PversionCodeOverride=<int> if a Play-side counter is ever adopted;
// the derived value stays the default.
// ---------------------------------------------------------------------------

/** Reads the [workspace.package] version from the root Cargo.toml (ADR-0016 D7). */
fun workspaceVersion(): String {
    val manifest = file("${rootProject.projectDir.parentFile}/Cargo.toml")
    var inWorkspacePackage = false
    for (raw in manifest.readLines()) {
        val line = raw.trim()
        if (line.startsWith("[")) {
            inWorkspacePackage = line == "[workspace.package]"
            continue
        }
        if (inWorkspacePackage) {
            val match = Regex("""^version\s*=\s*"([^"]+)"""").find(line)
            if (match != null) {
                return match.groupValues[1]
            }
        }
    }
    // Fail configuration loudly (WS8 LOW-4) instead of silently stamping
    // builds with a made-up "0.0.0" version.
    throw GradleException(
        "workspace version not found under [workspace.package] in $manifest"
    )
}

/** Derives the monotonic Play versionCode from [version] (scheme above). */
fun workspaceVersionCode(version: String): Int {
    val core = version.substringBefore('-')
    val parts = core.split('.').map { segment ->
        segment.takeWhile { it.isDigit() }.toIntOrNull() ?: 0
    }
    val major = parts.getOrElse(0) { 0 }
    val minor = parts.getOrElse(1) { 0 }
    val patch = parts.getOrElse(2) { 0 }
    val qualifier = version.substringAfter('-', "")
    val tail = qualifier.substringAfterLast('.')
    val qualifierNumber = when {
        qualifier.isEmpty() -> 999 // plain release: above all its pre-releases
        tail.toIntOrNull() != null -> tail.toInt().coerceIn(0, 998)
        else -> 0 // pre-release without a number, e.g. "0.1.0-alpha"
    }
    return major * 100_000_000 + minor * 100_000 + patch * 1_000 + qualifierNumber
}

val workspaceVersionName = workspaceVersion()
val derivedVersionCode = workspaceVersionCode(workspaceVersionName)
val versionCodeOverride = findProperty("versionCodeOverride")?.toString()?.toIntOrNull()

// ---------------------------------------------------------------------------
// Release signing: FAIL CLOSED (WS8 HIGH-1)
//
// A release build MUST be signed with the env-provided release keystore.
// There is no silent debug-signing fallback: a "release" APK signed with
// the per-machine debug key cannot be updated by a correctly signed build
// and Play rejects/misattributes it. The only escape hatch is the explicit
// -PsoveraAllowUnsignedRelease=true opt-in for local unsigned dev builds,
// which produces an UNSIGNED artefact that must never be uploaded or
// distributed as a release. Debug builds (assembleDebug) are unaffected.
// ---------------------------------------------------------------------------

val allowUnsignedRelease =
    findProperty("soveraAllowUnsignedRelease")?.toString() == "true"

val keystoreFileEnv = System.getenv("ANDROID_KEYSTORE_FILE")
val keystoreBase64Env = System.getenv("ANDROID_KEYSTORE_BASE64")
val canSignRelease =
    !System.getenv("ANDROID_KEYSTORE_PASSWORD").isNullOrBlank() &&
        !System.getenv("ANDROID_KEY_ALIAS").isNullOrBlank() &&
        !System.getenv("ANDROID_KEY_PASSWORD").isNullOrBlank() &&
        (!keystoreFileEnv.isNullOrBlank() || !keystoreBase64Env.isNullOrBlank())

// A decoded keystore is written OUTSIDE the workspace (system temp dir,
// not the build directory), with owner-only permissions where the file
// system supports them, and deleted when the build finishes — success or
// failure (WS8 HIGH-1 compounding finding).
// NB: `java.io.File` must be imported and used unqualified — in a Gradle
// Kotlin DSL script `java` resolves to the Java plugin extension accessor,
// so a fully qualified `java.io.File` fails with "Unresolved reference: io".
var decodedKeystoreFile: File? = null

fun decodedKeystore(): File {
    decodedKeystoreFile?.let { return it }
    val directory = Files.createTempDirectory("sovera-signing-").toFile()
    try {
        Files.setPosixFilePermissions(
            directory.toPath(),
            PosixFilePermissions.fromString("rwx------")
        )
    } catch (ignored: Exception) {
        // Non-POSIX temp filesystem: best effort only.
        logger.warn("could not restrict decoded-keystore directory permissions")
    }
    val decoded = File(directory, "release-keystore.jks")
    decoded.writeBytes(Base64.getDecoder().decode(keystoreBase64Env.orEmpty()))
    try {
        Files.setPosixFilePermissions(
            decoded.toPath(),
            PosixFilePermissions.fromString("rw-------")
        )
    } catch (ignored: Exception) {
        logger.warn("could not restrict decoded-keystore file permissions")
    }
    decodedKeystoreFile = decoded
    return decoded
}

if (!keystoreFileEnv.isNullOrBlank() || !keystoreBase64Env.isNullOrBlank()) {
    // Gradle.buildFinished(Action) is deprecated in Gradle 8.13 (8.13
    // Javadoc, org.gradle.api.invocation.Gradle); the supported
    // registration is addBuildListener(BuildListener) on the same
    // interface, with BuildAdapter as the documented empty-methods base
    // (org.gradle.BuildAdapter, 8.13 Javadoc). Behaviour is identical:
    // the decoded keystore file and its temp directory are removed when
    // the build finishes, success or failure. (BuildListener's
    // buildFinished callback itself is deprecated upstream for
    // configuration-caching builds; this project does not enable the
    // configuration cache, and the alternative FlowProviders API cannot
    // run arbitrary cleanup actions.)
    gradle.addBuildListener(object : BuildAdapter() {
        override fun buildFinished(result: BuildResult) {
            decodedKeystoreFile?.delete()
            decodedKeystoreFile?.parentFile?.delete()
            decodedKeystoreFile = null
        }
    })
}

// Fail release assembly fast, with an actionable message, when signing
// inputs are absent and the unsigned opt-in was not given. Checking the
// task graph (rather than configuration) keeps assembleDebug working with
// no signing environment at all.
gradle.taskGraph.whenReady {
    val releaseRequested = allTasks.any { it.name.contains("Release") }
    if (releaseRequested && !canSignRelease && !allowUnsignedRelease) {
        throw GradleException(
            "Refusing to build a release artefact without signing inputs. " +
                "Set ANDROID_KEYSTORE_FILE (or ANDROID_KEYSTORE_BASE64) plus " +
                "ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_ALIAS and " +
                "ANDROID_KEY_PASSWORD, or pass " +
                "-PsoveraAllowUnsignedRelease=true for an explicitly UNSIGNED " +
                "local dev build (never upload or distribute that artefact)."
        )
    }
}

android {
    namespace = "com.exapps.sovera"
    // WS8 HIGH-2: compileSdk/targetSdk 36 (Android 16) is the Google Play
    // submission floor since 31 Aug 2026. AGP 8.13.2 + Gradle 8.13 (root
    // build file / wrapper) are the paired generators for SDK 36.
    compileSdk = 36
    ndkVersion = "30.0.16248370"

    defaultConfig {
        applicationId = "com.exapps.sovera"
        minSdk = 26
        targetSdk = 36
        versionCode = versionCodeOverride ?: derivedVersionCode
        versionName = workspaceVersionName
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

    // AGP 8.13 renamed packagingOptions {} to packaging {} (contents
    // unchanged); the old name is deprecated and warns at configuration.
    packaging {
        // Required by the embedded-dex AccessKit bridge (ADR-0013/0016).
        dex {
            useLegacyPackaging = false
        }
    }

    signingConfigs {
        create("release") {
            storeFile = when {
                !keystoreFileEnv.isNullOrBlank() -> file(keystoreFileEnv)
                !keystoreBase64Env.isNullOrBlank() -> decodedKeystore()
                else -> null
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
            // FAIL CLOSED (WS8 HIGH-1): always the release signing config
            // (the task-graph guard above refuses the build, with a clear
            // message, before this can produce anything unsigned). The
            // signingConfigs.getByName("debug") fallback is gone. The sole
            // exception is the explicit unsigned-dev opt-in, which leaves
            // the artefact unsigned rather than debug-signed.
            signingConfig = if (allowUnsignedRelease && !canSignRelease) {
                null
            } else {
                signingConfigs.getByName("release")
            }
        }
    }

    buildFeatures {
        aidl = false
        buildConfig = false
        resValues = false
        viewBinding = false
    }

    // SafBridge.java uses Java 16+ pattern-matching instanceof; AGP 8.13 still
    // defaults to Java 8 source compatibility. JDK 17 is installed in CI.
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
    // SafBridge.java uses ActivityResultRegistry / ActivityResultContracts /
    // ActivityOptionsCompat and LifecycleOwner / LifecycleRegistry. Versions
    // are pinned to stable releases verified compatible with compileSdk 36
    // and AGP 8.13. Repositories are declared once, in settings.gradle.kts
    // (FAIL_ON_PROJECT_REPOS, WS8 LOW-2) — not duplicated here.
    implementation("androidx.activity:activity:1.9.3")
    implementation("androidx.lifecycle:lifecycle-runtime:2.8.7")
    implementation("androidx.core:core:1.13.1")
}
