# Fedora Control

A GTK4/Libadwaita GUI for managing Fedora repositories, native DNF packages, Flatpak apps, codecs, systemd units, and firewall rules from a TOML file.

## Configuration

Loaded from the first file found:

1. `~/.config/fedora-control/config.toml`
2. `/etc/fedora-control/config.toml`
3. `/usr/share/fedora-control/config.toml`

Use **Edit Config…** in the app menu to copy the active config into `~/.config/fedora-control/config.toml` and open it.

Item kinds: `dnf`, `flatpak`, `flatpak_remote`, `copr`, `systemd`, `gsettings`, `firewall`, `custom`, `action`.

## Building

```bash
cargo build --release
```

Dependencies match Fedora's packaged `rust-*-devel` crates (`gtk4`, `libadwaita`, `serde`, `toml`, `dirs`, `anyhow`), so the RPM builds unvendored with standard Fedora Rust macros (`%cargo_generate_buildrequires`).

## Packaging

Build an SRPM locally:

```bash
make -f .copr/Makefile srpm outdir=. spec=fedora-control.spec
```

## License

GPL-3.0-or-later.
