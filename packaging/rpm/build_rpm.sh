#!/usr/bin/env bash
# Build an .rpm from an already-built bindir.
#
# Usage: build_rpm.sh <version> <bindir> <outdir> [arch]
#   <bindir> must contain: sovera, sovera-extwasm
#   [arch] is the RPM architecture (x86_64 or aarch64); it defaults to the
#   host architecture (uname -m), preserving the original three-argument
#   callers. The arch is written into the spec's BuildArch line below:
#   sovera.spec hard-coded `BuildArch: x86_64`, which would label an
#   aarch64 payload as an x86_64 package. release.yml passes the arch per
#   target leg (x86_64-unknown-linux-gnu -> x86_64,
#   aarch64-unknown-linux-gnu -> aarch64) and builds each leg natively.
# Output: <outdir>/sovera-<version>-1.<arch>.rpm
set -euo pipefail

version=${1:?version required}
bindir=${2:?bindir required}
outdir=${3:?outdir required}
arch=${4:-$(uname -m)}
case "$arch" in
  x86_64|aarch64) ;;
  *) echo "error: unsupported RPM arch '$arch' (expected x86_64 or aarch64)" >&2; exit 1 ;;
esac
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

sed -e "s/%{version}/${version}/g" -e "s/^BuildArch:.*/BuildArch:        ${arch}/" "$here/sovera.spec" > "$topdir/SPECS/sovera.spec"

rpmbuild -bb --define "_topdir $topdir" "$topdir/SPECS/sovera.spec"

mkdir -p "$outdir"
find "$topdir/RPMS" -name '*.rpm' -exec cp {} "$outdir/" \;
ls "$outdir"/*.rpm
