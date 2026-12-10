#!/usr/bin/env bash
# Collect Gradle-built APKs into a flat directory, sign/verify when the four
# signing variables are present, and write SHA-256SUMS.
#
# Usage: collect_apks.sh <repo-root> <output-dir>
#
# Signing env (all four required to sign):
#   ANDROID_KEYSTORE_FILE, ANDROID_KEYSTORE_PASSWORD,
#   ANDROID_KEY_ALIAS, ANDROID_KEY_PASSWORD
# Optional: EXPECTED_SIGNER_CN overrides the accepted signer CN pattern
# (an extended-regex alternation fragment matched against "CN=...").
# Defaults to the two known SOVERA signers: SOVERA Alpha|SOVERA GA.
# Any other signer CN fails closed below.
# Passwords are passed to apksigner with its `env:` source so they never appear
# in process arguments or logs. set -x is deliberately never enabled here.
set -euo pipefail

root=${1:-.}
out=${2:-android-apks}
cd "$root"
mkdir -p "$out"

raw=$(mktemp -d)
trap 'rm -rf "$raw"' EXIT

count=0
while IFS= read -r apk; do
  cp "$apk" "$raw/$(basename "$apk")"
  count=$((count + 1))
done < <(find android/app/build/outputs/apk -type f -name '*.apk' | sort)

if [ "$count" -ne 3 ]; then
  echo "ERROR: expected 3 per-ABI APKs from Gradle, found $count." >&2
  echo "Confirm android/app/build.gradle.kts enables ABI splits for arm64-v8a, armeabi-v7a and x86_64." >&2
  exit 1
fi

signing=0
if [ -n "${ANDROID_KEYSTORE_FILE:-}" ] && [ -n "${ANDROID_KEYSTORE_PASSWORD:-}" ] \
   && [ -n "${ANDROID_KEY_ALIAS:-}" ] && [ -n "${ANDROID_KEY_PASSWORD:-}" ]; then
  signing=1
fi

tools="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}/build-tools/35.0.0"
expected_digest=""
# Empty/unset override falls back to the default (fail-closed): only the
# alpha and GA SOVERA cert subjects are accepted unless explicitly pinned.
expected_signer_cn="${EXPECTED_SIGNER_CN:-SOVERA Alpha|SOVERA GA}"

for apk in "$raw"/*.apk; do
  name=$(basename "$apk")
  if [ "$signing" -eq 1 ]; then
    aligned="$raw/aligned-$name"
    "$tools/zipalign" -p -f 4 "$apk" "$aligned"
    "$tools/apksigner" sign \
      --ks "$ANDROID_KEYSTORE_FILE" \
      --ks-key-alias "$ANDROID_KEY_ALIAS" \
      --ks-pass env:ANDROID_KEYSTORE_PASSWORD \
      --key-pass env:ANDROID_KEY_PASSWORD \
      --out "$out/$name" "$aligned"

    # Only certificate metadata is captured below; no signing secret is printed.
    if ! verify_out=$("$tools/apksigner" verify --print-certs --min-sdk-version 26 "$out/$name" 2>&1); then
      printf '%s\n' "$verify_out" >&2
      echo "ERROR: $name: apksigner verify failed." >&2
      exit 1
    fi
    printf '%s\n' "$verify_out"

    # Exactly one signer: trust both the explicit count (newer build-tools) and
    # the number of "Signer #N certificate DN" records (all versions).
    stated=$(printf '%s\n' "$verify_out" | sed -n 's/^Number of signers:[[:space:]]*\([0-9][0-9]*\).*/\1/p' | head -n1)
    if [ -n "$stated" ] && [ "$stated" -ne 1 ]; then
      echo "ERROR: $name: expected 1 signer, apksigner reports $stated." >&2
      exit 1
    fi
    dn_count=$(printf '%s\n' "$verify_out" | grep -cE '^Signer #[0-9]+ certificate DN:' || true)
    if [ "$dn_count" -ne 1 ]; then
      echo "ERROR: $name: expected exactly one signer certificate, found $dn_count." >&2
      exit 1
    fi

    if ! printf '%s\n' "$verify_out" | grep -qE "^Signer #1 certificate DN: .*CN=(${expected_signer_cn})([[:space:]]*,|$)"; then
      echo "ERROR: $name: signer subject CN does not match expected signer CN pattern '${expected_signer_cn}'." >&2
      exit 1
    fi

    digest=$(printf '%s\n' "$verify_out" | sed -n 's/^Signer #1 certificate SHA-256 digest:[[:space:]]*\([0-9a-fA-F]\{64\}\).*/\1/p' | head -n1 | tr 'A-F' 'a-f')
    if [ -z "$digest" ]; then
      echo "ERROR: $name: no SHA-256 certificate digest in apksigner output." >&2
      exit 1
    fi
    if [ -n "$expected_digest" ] && [ "$digest" != "$expected_digest" ]; then
      echo "ERROR: $name: certificate digest differs from the first APK." >&2
      exit 1
    fi
    expected_digest=$digest
  else
    cp "$apk" "$out/$name"
    echo "Unsigned APK: $name (signing secrets not all present; prepare-only)"
  fi
done

(cd "$out" && sha256sum *.apk > SHA-256SUMS)
cat "$out/SHA-256SUMS"
