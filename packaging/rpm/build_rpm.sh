#!/usr/bin/env bash
# Build an .rpm from an already-built bindir.
#
# Usage: build_rpm.sh <version> <bindir> <outdir>
#   <bindir> must contain: sovera, sovera-extwasm
# Output: <outdir>/sovera-<version>-1.<arch>.rpm
set -euo pipefail

version=${1:?version required}
bindir=${2:?bindir required}
outdir=${3:?outdir required}
here=$(cd "$(dirname "$0")" && pwd -P)
bindir=$(cd "$bindir" && pwd -P)

for bin in sovera sovera-extwasm; do
  [ -f "$bindir/$bin" ] || { echo "error: missing $bindir/$bin" >&2; exit 1; }
done
command -v rpmbuild >/dev/null 2>&1 || { echo "error: rpmbuild not found (install 'rpm' package)" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
topdir="$work/rpmbuild"
mkdir -p "$topdir"/{BUILD,RPMS,SOURCES,SPECS,SRPMS}

stage="$work/stage"
mkdir -p "$stage"
cp "$bindir/sovera" "$bindir/sovera-extwasm" "$stage/"
tar -czf "$topdir/SOURCES/sovera-${version}.tar.gz" -C "$stage" .

sed "s/%{version}/${version}/g" "$here/sovera.spec" > "$topdir/SPECS/sovera.spec"

rpmbuild -bb --define "_topdir $topdir" "$topdir/SPECS/sovera.spec"

mkdir -p "$outdir"
find "$topdir/RPMS" -name '*.rpm' -exec cp {} "$outdir/" \;
ls "$outdir"/*.rpm
