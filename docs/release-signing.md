# Android release signing — published alphas use the GA-labelled keystore

## Scope and status

> **Corrected 2026-12-11 (documentation honesty pass).** This page previously described only the M4-preparation `CN=SOVERA Alpha` keystore and said the alpha was "prepared only, not published". Both statements are stale: pre-releases **alpha.1–alpha.4 were published** on GitHub Releases on 2026-12-10, and the single truth for their signing — checked against `.github/workflows/release.yml` and `android/app/build.gradle.kts` — is as follows.

- **Published alpha APKs are signed with the GA-labelled keystore.** `release.yml` signs from the five `ANDROID_KEYSTORE_*` CI secrets when all are present, and the release notes / `MANIFEST.json` it generates say so explicitly: "Signed Android APKs (GA keystore, CN=SOVERA GA)" / `"android_apks": "ga-keystore CN=SOVERA GA"`. That is the identity users should expect on published pre-release APKs, and it is the identity recorded in [../SECURITY.md](../SECURITY.md). (The certificate of a downloaded APK is always the final arbiter: verify with `apksigner verify --print-certs` — see Verification below.)
- **Without the secrets there is no GA signing.** `android/app/build.gradle.kts` falls back to the AGP **debug** signing config when any `ANDROID_KEYSTORE_*` variable is missing (lines 78–92 at audit time), so a locally or CI-built release APK with no secrets is debug-signed, not GA-signed; `release.yml` likewise notes "UNSIGNED in this run" when the secrets are absent. Never describe such an artefact as signed. See [../android/README.md](../android/README.md), which has always described this fallback correctly.
- **The M4 `CN=SOVERA Alpha` keystore below is legacy local material.** It was the throwaway, self-signed alpha identity prepared before any publication. It is retained here (parameters only, never secret values) so the history is auditable, but it is **not** the signing identity of published release APKs, and SECURITY.md no longer tells users to expect it.
- Publishing remains gated: `release.yml` is `workflow_dispatch`-only and creates a GitHub Release only when dispatched with `publish=true`.

## Legacy M4 alpha keystore (local material, not the published identity)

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

The committed config (`android/app/build.gradle.kts`, AGP 8.7.0) is env-driven with a **debug-signing fallback** — this replaces an earlier snippet in this document that `error(...)`ed on missing passwords and did not match the tree:

```kotlin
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
            signingConfigs.getByName("debug") // silent fallback: NOT GA-signed
        }
    }
}
```

Consequence to internalise: **`assembleRelease` without the env vars succeeds silently with debug signing.** Anyone describing such an APK as a signed release is wrong; check the signer before believing any notes.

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

Require: `verified using v1 scheme ... true`, `verified using v2 scheme ... true`, a single signer with subject **`CN=SOVERA GA, ...`** for published release APKs (the legacy `CN=SOVERA Alpha` subject applies only to the retired M4 local keystore above), and a certificate SHA-256 digest matching the keystore. A debug-signed artefact (see the Gradle fallback above) will fail this check — that is the point. Compute the expected digest from the keystore (this prints only the public certificate fingerprint, which is not a secret):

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

macOS: use `shasum -a 256 app-release.apk > app-release.apk.sha256` and `shasum -a 256 --check app-release.apk.sha256`. Published releases carry `SHA256SUMS` alongside the APKs (plus Ed25519 `.sig` sidecars when the registry key secret is configured); check it again on the download side before installing.

### 3. Keystore integrity after decode

In CI the `sha256sum --check --status` step above already compares the decoded keystore with `ANDROID_KEYSTORE_SHA256`. Locally, `SOVERA_KEYSTORE_SHA256` in the dotenv file serves the same purpose. If the checksums differ, stop: the base64 value was truncated or corrupted.

## Rotation and recovery

- Generate a **new keystore and a new alias** (for example `sovera-alpha-2027`) rather than replacing the key in place. Reuse of an alias with a different key breaks existing installs.
- Publish the new four Actions secrets together, then, subject to explicit owner approval, cut a fresh release. Because GitHub Actions secrets are read at job start, do not rotate halfway through a release job.
- Android's APK Signature Scheme v3 allows key rotation only on Android 9+ and only when a signed proof-of-rotation chain is present (`apksigner rotate`). For store-free alpha distribution, assume users must uninstall and reinstall when the signing identity changes; state this clearly in the release notes.
- Keep the old keystore and its passwords in an offline, access-controlled backup. You cannot re-sign or verify historical builds without them, and a lost key is unrecoverable.
- If a secret is suspected leaked: rotate all four values immediately, invalidate old alpha artefacts by rebuilding, and record the incident. Do not "fix" it by disabling the verification or signing gate.
- The published-alpha keystore labelled `CN=SOVERA GA` above is already the production-labelled identity in CI use; before GA, confirm its custody/backup/rotation plan explicitly and record it here — do not silently promote the legacy `sovera-alpha` keystore, and do not re-label consumed key material in the docs without re-checking `release.yml`.

## Hygiene checklist

- [ ] `git status --short` shows no file under `secrets/`.
- [ ] `git check-ignore -v secrets/sovera-alpha.jks secrets/sovera-alpha.env` resolves both files.
- [ ] No password, base64 blob or passphrase appears in a committed file, workflow, log or issue.
- [ ] Debug builds remain signed with the default debug keystore; release uses `signingConfigs.release` only.
- [ ] `apksigner verify` and `sha256sum --check` both pass before publishing an artefact (publication only after explicit owner approval).
