#!/usr/bin/env bash
# Build a .deb from an already-built bindir (prepare-only packaging).
#
# Usage: build_deb.sh <version> <arch> <bindir> <outdir>
#   <bindir> must contain: sovera, sovera-extwasm
# Output: <outdir>/sovera_<version>_<arch>.deb
set -euo pipefail

version=${1:?version required}
arch=${2:?arch required, e.g. amd64}
bindir=${3:?bindir required}
outdir=${4:?outdir required}
here=$(cd "$(dirname "$0")" && pwd -P)
bindir=$(cd "$bindir" && pwd -P)

for bin in sovera sovera-extwasm; do
  [ -f "$bindir/$bin" ] || { echo "error: missing $bindir/$bin" >&2; exit 1; }
done

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
pkg="$work/pkg"
mkdir -p "$pkg/usr/bin" "$pkg/usr/share/doc/sovera" "$pkg/DEBIAN"

install -m 0755 "$bindir/sovera" "$pkg/usr/bin/sovera"
install -m 0755 "$bindir/sovera-extwasm" "$pkg/usr/bin/sovera-extwasm"
cp "$here/../../LICENSE" "$pkg/usr/share/doc/sovera/copyright" 2>/dev/null || \
  printf 'License: GPL-3.0-or-later\n' > "$pkg/usr/share/doc/sovera/copyright"
printf 'sovera %s\n\nSee the GitHub release notes for this version.\n' "$version" \
  > "$pkg/usr/share/doc/sovera/changelog"
gzip -n -9 "$pkg/usr/share/doc/sovera/changelog"

installed_kb=$(du -sk "$pkg/usr" | cut -f1)
sed -e "s/@VERSION@/${version}/g" \
    -e "s/@ARCH@/${arch}/g" \
    -e "s/@INSTALLED_SIZE@/${installed_kb}/g" \
    "$here/control.tmpl" > "$pkg/DEBIAN/control"

mkdir -p "$outdir"
out="$outdir/sovera_${version}_${arch}.deb"
dpkg-deb --root-owner-group --build "$pkg" "$out"
printf '%s\n' "$out"
