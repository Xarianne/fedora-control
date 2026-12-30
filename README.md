# Fedora Control [![Copr build status](https://copr.fedorainfracloud.org/coprs/xariann/tools/package/fedora-control/status_image/last_build.png)](https://copr.fedorainfracloud.org/coprs/xariann/tools/package/fedora-control/)

A GTK4/Libadwaita GUI for managing Fedora repositories, native DNF packages, Flatpak apps, codecs, systemd units, and firewall rules. Configurable also from a TOML file.

## Install

Install from the [xariann/tools](https://copr.fedorainfracloud.org/coprs/xariann/tools/) Copr repository:

```bash
sudo dnf copr enable xariann/tools
sudo dnf install fedora-control
```

## Search and add

Use the search button or Ctrl+F to find Fedora packages and Flatpak apps. **Install** shows the preview described below. **Add to…** saves the app as a switch in a tab and section you choose, without installing it. Comments and layout in your config file are kept.

## Edit your tabs

**Edit Tabs** lets you add, rename, reorder and remove tabs, sections and items, or move an item to another section. This only changes your config file; it never installs or uninstalls anything. Each change can be undone right after making it. Comments directly above an entry move with it, and are removed with it. New scripts (`custom` and `action` items) can only be written in the config file.

## Preview before changes

Before installing or removing anything, the app lists every package and Flatpak involved, including dependencies, and asks first. Only the listed changes are made; if the system changed in the meantime, DNF refuses and you get a new preview. Scripts (`custom` and `action` items) can't be predicted, so their text is shown instead.

## Configuration

Loaded from the first file found:

1. `~/.config/fedora-control/config.toml`
2. `/etc/fedora-control/config.toml`
3. `/usr/share/fedora-control/config.toml`

Use **Open Config File** in the app menu to copy the active config into `~/.config/fedora-control/config.toml` and open it.

Item kinds: `dnf`, `flatpak`, `flatpak_remote`, `copr`, `systemd`, `gsettings`, `firewall`, `custom`, `action`.

## Build from source

```bash
cargo build --release
```

Dependencies match Fedora's packaged `rust-*-devel` crates (`gtk4`, `libadwaita`, `serde`, `serde_json`, `toml`, `toml_edit`, `dirs`, `anyhow`, `libc`), so the RPM builds unvendored with standard Fedora Rust macros (`%cargo_generate_buildrequires`).

Build an SRPM locally:

```bash
make -f .copr/Makefile srpm outdir=. spec=fedora-control.spec
```

## License

GPL-3.0-or-later.
