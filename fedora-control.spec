Name:           fedora-control
Version:        0.1.0
Release:        %autorelease
Summary:        Libadwaita control center for declarative Fedora system setup and packages

# Upstream license: GPL-3.0-or-later
# Statically linked Rust crate dependencies:
#   Apache-2.0 OR MIT
#   MIT
#   MPL-2.0
#   Unlicense OR MIT
License:        GPL-3.0-or-later AND MIT AND MPL-2.0 AND (Apache-2.0 OR MIT) AND (Unlicense OR MIT)
URL:            https://github.com/Xarianne/fedora-control
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  cargo-rpm-macros >= 24
BuildRequires:  desktop-file-utils
BuildRequires:  appstream
BuildRequires:  gtk4-devel
BuildRequires:  libadwaita-devel

Requires:       polkit
Requires:       xdg-utils
Recommends:     flatpak
Recommends:     firewalld

%description
Fedora Control is a Libadwaita desktop utility for managing Fedora Workstation
repositories, native DNF packages, Flatpak applications, codecs, systemd units,
GSettings, and firewalld rules from a declarative TOML configuration.

%prep
%autosetup -p1
%cargo_prep

%generate_buildrequires
%cargo_generate_buildrequires

%build
%cargo_build
%{cargo_license_summary}
%{cargo_license} > LICENSE.dependencies

%install
%cargo_install
install -D -p -m 0644 config.toml \
    %{buildroot}%{_datadir}/%{name}/config.toml
install -D -p -m 0644 data/io.github.xarianne.FedoraControl.desktop \
    %{buildroot}%{_datadir}/applications/io.github.xarianne.FedoraControl.desktop
install -D -p -m 0644 data/io.github.xarianne.FedoraControl.metainfo.xml \
    %{buildroot}%{_datadir}/metainfo/io.github.xarianne.FedoraControl.metainfo.xml
install -D -p -m 0644 data/io.github.xarianne.FedoraControl.svg \
    %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/io.github.xarianne.FedoraControl.svg

%check
%cargo_test
desktop-file-validate \
    %{buildroot}%{_datadir}/applications/io.github.xarianne.FedoraControl.desktop
appstreamcli validate --no-net \
    %{buildroot}%{_datadir}/metainfo/io.github.xarianne.FedoraControl.metainfo.xml

%files
%license LICENSE
%license LICENSE.dependencies
%doc README.md
%{_bindir}/%{name}
%dir %{_datadir}/%{name}
%{_datadir}/%{name}/config.toml
%{_datadir}/applications/io.github.xarianne.FedoraControl.desktop
%{_datadir}/metainfo/io.github.xarianne.FedoraControl.metainfo.xml
%{_datadir}/icons/hicolor/scalable/apps/io.github.xarianne.FedoraControl.svg

%changelog
%autochangelog
