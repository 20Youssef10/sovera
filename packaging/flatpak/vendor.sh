#!/usr/bin/env bash
# Vendor the Cargo dependency tree into a tarball for offline Flatpak builds.
#
# Usage: vendor.sh <version> <outdir>
# Output: <outdir>/sovera-vendor-<version>.tar.gz (+ SHA-256 printed)
set -euo pipefail

version=${1:?version required}
outdir=${2:?outdir required}
root=$(cd "$(dirname "$0")/../.." && pwd -P)

cd "$root"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cargo vendor "$work/vendor" >/dev/null
mkdir -p "$outdir"
outdir=$(cd "$outdir" && pwd -P)
tar -czf "$outdir/sovera-vendor-${version}.tar.gz" -C "$work" vendor
sha256sum "$outdir/sovera-vendor-${version}.tar.gz"
