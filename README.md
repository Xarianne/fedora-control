# Fedora Control [![Copr build status](https://copr.fedorainfracloud.org/coprs/xariann/tools/package/fedora-control/status_image/last_build.png)](https://copr.fedorainfracloud.org/coprs/xariann/tools/package/fedora-control/)

A GTK4/Libadwaita GUI for managing Fedora repositories, native DNF packages, Flatpak apps, codecs, systemd units, and firewall rules. Configurable also from a TOML file.

## Install

Install from the [xariann/tools](https://copr.fedorainfracloud.org/coprs/xariann/tools/) Copr repository:

```bash
sudo dnf copr enable xariann/tools
sudo dnf install fedora-control
```

## Configuration

Loaded from the first file found:

1. `~/.config/fedora-control/config.toml`
2. `/etc/fedora-control/config.toml`
3. `/usr/share/fedora-control/config.toml`

Use **Edit Config…** in the app menu to copy the active config into `~/.config/fedora-control/config.toml` and open it.

Item kinds: `dnf`, `flatpak`, `flatpak_remote`, `copr`, `systemd`, `gsettings`, `firewall`, `custom`, `action`.

## Build from source

```bash
cargo build --release
```

Dependencies match Fedora's packaged `rust-*-devel` crates (`gtk4`, `libadwaita`, `serde`, `toml`, `dirs`, `anyhow`), so the RPM builds unvendored with standard Fedora Rust macros (`%cargo_generate_buildrequires`).

Build an SRPM locally:

```bash
make -f .copr/Makefile srpm outdir=. spec=fedora-control.spec
```

## License

GPL-3.0-or-later.
