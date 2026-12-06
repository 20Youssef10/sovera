#!/usr/bin/env bash
# Create a release archive plus a .sha256 sidecar for one built binary.
#
# Usage: make_archive.sh <binary-path> <target-triple> <version> <output-dir>
#
# This is the prepare-only fallback for the pinned cargo-dist 0.32.0 shape in
# dist-workspace.toml. No unverified dist flags are invented; at M7 the verified
# `cargo dist` invocation can replace this step without changing artefact names.
set -euo pipefail

binary=${1:?binary path required}
target=${2:?target triple required}
version=${3:?version required}
outdir=${4:?output dir required}

mkdir -p "$outdir"
# The tar/zip branches cd into the binary's directory before writing the
# archive. Both paths must be absolute, or a relative $outdir would resolve
# under target/<triple>/release/ and the checksum step would miss the archive.
outdir=$(cd "$outdir" && pwd -P)
binary=$(cd "$(dirname "$binary")" && pwd -P)/$(basename "$binary")
base=$(basename "$binary")
name="sovera-${version}-${target}"

case "$target" in
  *windows*) ext="zip" ;;
  *)         ext="tar.gz" ;;
esac
archive="${outdir}/${name}.${ext}"

if [ "$ext" = "zip" ] && ! command -v zip >/dev/null 2>&1; then
  # windows-latest Git Bash has no `zip`; PowerShell's Compress-Archive is present.
  # $archive is now an absolute POSIX path; give PowerShell native Windows paths
  # when cygpath is available (it is on windows-latest). No secrets involved.
  bin_path=$binary
  archive_path=$archive
  if command -v cygpath >/dev/null 2>&1; then
    bin_path=$(cygpath -w "$binary")
    archive_path=$(cygpath -w "$archive")
  fi
  powershell.exe -NoProfile -Command \
    "Compress-Archive -LiteralPath '${bin_path}' -DestinationPath '${archive_path}' -Force"
elif [ "$ext" = "zip" ]; then
  (cd "$(dirname "$binary")" && zip -q -9 "$archive" "$base")
else
  (cd "$(dirname "$binary")" && tar -czf "$archive" "$base")
fi

(cd "$outdir" && sha256sum "${name}.${ext}" > "${name}.${ext}.sha256")
printf '%s\n' "$archive"
