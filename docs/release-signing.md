# Android release signing — alpha key (M4)

## Scope and status

This documents the **alpha** signing material prepared for M4 (for a future public alpha on GitHub Releases). Read this before building a signed Android artefact; publishing is gated on explicit owner approval.

> **Caveat:** the alpha is **prepared only, not published**. No tag or GitHub Release is created until the owner gives explicit approval. Every publish-flavoured step below (including any `.sha256` upload and any future `gh release create`) is conditional on that approval; do not publish by default.

- **No production key is claimed here.** This is a throwaway/alpha identity, not a GA or store identity.
- **The alpha key is self-signed.** Its certificate chains to no CA, so it provides integrity and a stable development identity, not third-party trust. Sideloaded alpha builds require the user to accept an unknown source.
- A distinct production key with controlled custody, backup and an explicit rotation plan must be generated before GA (M6/M7). Do **not** reuse `sovera-alpha` for production or for Play Store / IzzyOnDroid submission.

## Local artefacts (gitignored)

| Path | Purpose |
| --- | --- |
| `secrets/sovera-alpha.jks` | JKS keystore containing one `PrivateKeyEntry` |
| `secrets/sovera-alpha.env` | dotenv file with the real values; **never commit or print** |

Parameters of the generated key (non-secret):

- Alias: `sovera-alpha`
- Algorithm: RSA 2048, `SHA256withRSA`
- Store type: JKS (matches the `.jks` filename)
- Validity: 10,950 days from 2026-12-05 (30 years)
- Distinguished name: `CN=SOVERA Alpha, OU=Mobile, O=SOVERA, L=Unknown, ST=Unknown, C=US`

Both files are created with mode `0600` inside a `0700` directory. `.gitignore` contains `/secrets/`, `*.jks`, `*.keystore` and `secrets/*.env` so neither the keystore nor any env dump can be staged.

`secrets/sovera-alpha.env` defines:

```
SOVERA_KEYSTORE_PASSWORD
SOVERA_KEY_ALIAS
SOVERA_KEY_PASSWORD
SOVERA_KEYSTORE_BASE64
SOVERA_KEYSTORE_SHA256
```

The base64 value is the keystore itself and is therefore secret in exactly the same way as the `.jks` file. The SHA-256 value is a fingerprint used for integrity checks.

## GitHub Actions secrets to configure

Create these as **repository Actions secrets** (or on a protected Environment for the release job):

| Secret | Source value in `secrets/sovera-alpha.env` |
| --- | --- |
| `ANDROID_KEYSTORE_BASE64` | `SOVERA_KEYSTORE_BASE64` |
| `ANDROID_KEYSTORE_PASSWORD` | `SOVERA_KEYSTORE_PASSWORD` |
| `ANDROID_KEY_ALIAS` | `SOVERA_KEY_ALIAS` |
| `ANDROID_KEY_PASSWORD` | `SOVERA_KEY_PASSWORD` |
| `ANDROID_KEYSTORE_SHA256` (optional, recommended) | `SOVERA_KEYSTORE_SHA256` |

### Populate them without printing values

Run from the repo root. The dotenv file is sourced into the shell; each value is piped to `gh` on **stdin**, so it never appears in the command line, in a log, or in this document. `gh secret set` prints only the secret name, not its value.

```bash
set -a
. ./secrets/sovera-alpha.env
set +a
set +x          # never enable xtrace while secret variables are in scope

printf '%s' "$SOVERA_KEYSTORE_BASE64"  | gh secret set ANDROID_KEYSTORE_BASE64
printf '%s' "$SOVERA_KEYSTORE_PASSWORD" | gh secret set ANDROID_KEYSTORE_PASSWORD
printf '%s' "$SOVERA_KEY_ALIAS"        | gh secret set ANDROID_KEY_ALIAS
printf '%s' "$SOVERA_KEY_PASSWORD"     | gh secret set ANDROID_KEY_PASSWORD
printf '%s' "$SOVERA_KEYSTORE_SHA256"  | gh secret set ANDROID_KEYSTORE_SHA256
```

Do not use `gh secret set NAME --body "$VALUE"`, do not run `env`/`set` afterwards, and do not paste these values into issues, PR descriptions or workflow files. GitHub masks registered secrets in logs, but a value printed before it is registered is not masked.

## Gradle signing config shape

Use the Kotlin DSL (`app/build.gradle.kts`, AGP 8.x). Signing credentials come from the environment; **only the release build type is wired**. Debug is deliberately left alone so it keeps AGP's default `~/.android/debug.keystore`.

```kotlin
android {
    signingConfigs {
        create("release") {
            storeFile = System.getenv("ANDROID_KEYSTORE_FILE")
                ?.let(::File)
                ?: rootProject.file("secrets/sovera-alpha.jks") // local only, gitignored
            storePassword = System.getenv("ANDROID_KEYSTORE_PASSWORD")
                ?: error("ANDROID_KEYSTORE_PASSWORD is required for release builds")
            keyAlias = System.getenv("ANDROID_KEY_ALIAS") ?: "sovera-alpha"
            keyPassword = System.getenv("ANDROID_KEY_PASSWORD")
                ?: error("ANDROID_KEY_PASSWORD is required for release builds")
            enableV1Signing = true
            enableV2Signing = true
        }
    }

    buildTypes {
        getByName("release") {
            signingConfig = signingConfigs.getByName("release")
        }
        // getByName("debug") intentionally unchanged: AGP default debug keystore.
    }
}
```

For local release builds, map the local dotenv names into the Gradle environment without printing anything:

```bash
set -a
. ./secrets/sovera-alpha.env
set +a
export ANDROID_KEYSTORE_PASSWORD="$SOVERA_KEYSTORE_PASSWORD"
export ANDROID_KEY_ALIAS="$SOVERA_KEY_ALIAS"
export ANDROID_KEY_PASSWORD="$SOVERA_KEY_PASSWORD"
export ANDROID_KEYSTORE_FILE="$PWD/secrets/sovera-alpha.jks"
```

## CI: materialise the keystore from base64

`openssl base64 -d -A` is used instead of `base64` flags so the step works on Linux and macOS runners alike.

```yaml
- name: Materialise Android signing keystore
  shell: bash
  env:
    ANDROID_KEYSTORE_BASE64: ${{ secrets.ANDROID_KEYSTORE_BASE64 }}
    ANDROID_KEYSTORE_SHA256: ${{ secrets.ANDROID_KEYSTORE_SHA256 }}
  run: |
    set -euo pipefail
    umask 077
    KS="$RUNNER_TEMP/sovera-alpha.jks"
    printf '%s' "$ANDROID_KEYSTORE_BASE64" | openssl base64 -d -A > "$KS"
    echo "$ANDROID_KEYSTORE_SHA256  $KS" | sha256sum --check --status
    echo "ANDROID_KEYSTORE_FILE=$KS" >> "$GITHUB_ENV"
```

Supply `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` and `ANDROID_KEY_PASSWORD` to the Gradle step through `env:`/`${{ secrets.* }}` as well. Never write them to `$GITHUB_ENV`, never pass them as Gradle `-P` properties on the command line, and never commit a decoded `.jks` from a runner.

## Verification

### 1. apksigner

```bash
APKSIGNER="$(find "$ANDROID_HOME/build-tools" -type f -name apksigner -perm -u+x | sort -V | tail -n1)"
"$APKSIGNER" verify --verbose --print-certs app-release.apk
```

Require: `verified using v1 scheme ... true`, `verified using v2 scheme ... true`, a single signer with subject `CN=SOVERA Alpha, ...`, and a certificate SHA-256 digest matching the keystore. Compute the expected digest from the keystore (this prints only the public certificate fingerprint, which is not a secret):

```bash
keytool -list -v -keystore "$ANDROID_KEYSTORE_FILE" \
  -alias "$ANDROID_KEY_ALIAS" -storepass:env ANDROID_KEYSTORE_PASSWORD \
  | grep -i 'SHA256:' | head -n1
```

### 2. SHA-256 checksum of the release artefact

Linux:

```bash
sha256sum app-release.apk > app-release.apk.sha256
sha256sum --check app-release.apk.sha256
```

macOS: use `shasum -a 256 app-release.apk > app-release.apk.sha256` and `shasum -a 256 --check app-release.apk.sha256`. Only after explicit owner approval, publish the `.sha256` file alongside the APK on the GitHub Release, and check it again on the download side before installing; until then retain both files as prepared artefacts only.

### 3. Keystore integrity after decode

In CI the `sha256sum --check --status` step above already compares the decoded keystore with `ANDROID_KEYSTORE_SHA256`. Locally, `SOVERA_KEYSTORE_SHA256` in the dotenv file serves the same purpose. If the checksums differ, stop: the base64 value was truncated or corrupted.

## Rotation and recovery

- Generate a **new keystore and a new alias** (for example `sovera-alpha-2027`) rather than replacing the key in place. Reuse of an alias with a different key breaks existing installs.
- Publish the new four Actions secrets together, then, subject to explicit owner approval, cut a fresh release. Because GitHub Actions secrets are read at job start, do not rotate halfway through a release job.
- Android's APK Signature Scheme v3 allows key rotation only on Android 9+ and only when a signed proof-of-rotation chain is present (`apksigner rotate`). For store-free alpha distribution, assume users must uninstall and reinstall when the signing identity changes; state this clearly in the release notes.
- Keep the old keystore and its passwords in an offline, access-controlled backup. You cannot re-sign or verify historical builds without them, and a lost key is unrecoverable.
- If a secret is suspected leaked: rotate all four values immediately, invalidate old alpha artefacts by rebuilding, and record the incident. Do not "fix" it by disabling the verification or signing gate.
- Before GA, generate a production key under controlled custody and repeat the secret wiring with production secret names; never promote the alpha key to production.

## Hygiene checklist

- [ ] `git status --short` shows no file under `secrets/`.
- [ ] `git check-ignore -v secrets/sovera-alpha.jks secrets/sovera-alpha.env` resolves both files.
- [ ] No password, base64 blob or passphrase appears in a committed file, workflow, log or issue.
- [ ] Debug builds remain signed with the default debug keystore; release uses `signingConfigs.release` only.
- [ ] `apksigner verify` and `sha256sum --check` both pass before publishing an artefact (publication only after explicit owner approval).
