# SOVERA RPM spec. Built by packaging/rpm/build_rpm.sh, which stages the
# two binaries into the Source0 tarball (sovera-<version>.tar.gz holding
# `sovera` and `sovera-extwasm` at its root).
#
# No debuginfo subpackage: both shipped binaries are stripped (and the
# packaging-validation dry-runs use script dummies), so rpmbuild's
# find-debuginfo step would generate an empty debugfiles.list and fail.
%define debug_package %{nil}
Name:           sovera
Version:        %{version}
Release:        1%{?dist}
Summary:        Accessible, keyboard-first file manager
License:        GPL-3.0-or-later
URL:            https://github.com/20Youssef10/sovera
Source0:        sovera-%{version}.tar.gz
BuildArch:      x86_64

%description
SOVERA is a file manager with terminal CLI and TUI faces, built on a
shared virtual-filesystem core with a sandboxed extension host. This
package ships the terminal faces only: the `sovera` CLI/TUI binary and
the `sovera-extwasm` companion used by WebAssembly extensions. The
Slint GUI binary (`sovera-gui`) is not in this package; it ships in the
desktop archives on the GitHub release page.

%prep
%setup -q -c -T
tar -xzf %{SOURCE0}

%install
install -d -m 0755 %{buildroot}%{_bindir}
install -m 0755 sovera %{buildroot}%{_bindir}/sovera
install -m 0755 sovera-extwasm %{buildroot}%{_bindir}/sovera-extwasm

%files
%license
%doc
%{_bindir}/sovera
%{_bindir}/sovera-extwasm

%changelog
* Tue Dec 01 2026 SOVERA contributors - %{version}-1
- Prepare-only M6 package built by CI (release.yml linux-packages job).
