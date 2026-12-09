#!/usr/bin/env bash
# Create a release archive plus a .sha256 sidecar for one built binary.
#
# Usage: make_archive.sh <binary-path> <target-triple> <version> <output-dir> [extra-binary ...]
# Extra binaries (e.g. sovera-extwasm) are bundled beside the main binary
# in the same archive; they live in the same directory as the main binary.
#
# This is the prepare-only fallback for the pinned cargo-dist 0.32.0 shape in
# dist-workspace.toml. No unverified dist flags are invented; at M7 the verified
# `cargo dist` invocation can replace this step without changing artefact names.
set -euo pipefail

binary=${1:?binary path required}
target=${2:?target triple required}
version=${3:?version required}
outdir=${4:?output dir required}
extra_srcs=()
if [ $# -gt 4 ]; then
  shift 4
  extra_srcs=("$@")
fi

mkdir -p "$outdir"
# The tar/zip branches cd into the binary's directory before writing the
# archive. Both paths must be absolute, or a relative $outdir would resolve
# under target/<triple>/release/ and the checksum step would miss the archive.
outdir=$(cd "$outdir" && pwd -P)
binary=$(cd "$(dirname "$binary")" && pwd -P)/$(basename "$binary")
bindir=$(dirname "$binary")
extras=()
for extra in "${extra_srcs[@]+"${extra_srcs[@]}"}"; do
  extras+=("$(basename "$extra")")
done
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
  bin_paths=("$binary")
  for extra in "${extra_srcs[@]+"${extra_srcs[@]}"}"; do
    bin_paths+=("$(cd "$(dirname "$extra")" && pwd -P)/$(basename "$extra")")
  done
  if command -v cygpath >/dev/null 2>&1; then
    archive_path=$(cygpath -w "$archive")
    converted=()
    for p in "${bin_paths[@]}"; do
      converted+=("$(cygpath -w "$p")")
    done
    bin_paths=("${converted[@]}")
  else
    archive_path=$archive
  fi
  ps_list=""
  for p in "${bin_paths[@]}"; do
    ps_list="${ps_list:+$ps_list,}'${p}'"
  done
  powershell.exe -NoProfile -Command \
    "Compress-Archive -LiteralPath ${ps_list} -DestinationPath '${archive_path}' -Force"
elif [ "$ext" = "zip" ]; then
  (cd "$bindir" && zip -q -9 "$archive" "$base" ${extras[@]+"${extras[@]}"})
else
  (cd "$bindir" && tar -czf "$archive" "$base" ${extras[@]+"${extras[@]}"})
fi

(cd "$outdir" && sha256sum "${name}.${ext}" > "${name}.${ext}.sha256")
printf '%s\n' "$archive"
