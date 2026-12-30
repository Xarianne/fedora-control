use anyhow::{Context, Result};
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

pub const APP_ID: &str = "io.github.xarianne.FedoraControl";
pub const DEFAULT_CONFIG_TOML: &str = include_str!("../config.toml");

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default = "default_title")]
    pub title: String,
    #[serde(default)]
    pub pages: Vec<Page>,
}

fn default_title() -> String {
    "Fedora Control".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct Page {
    pub id: String,
    pub title: String,
    #[serde(default = "default_icon")]
    pub icon: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub groups: Vec<Group>,
}

fn default_icon() -> String {
    "preferences-system-symbolic".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct Group {
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Show a batch "Install All" / "Enable All" button in this group's header.
    /// Defaults to true when the group has 2+ dnf/flatpak items.
    #[serde(default)]
    pub install_all: Option<bool>,
    #[serde(default)]
    pub install_all_label: Option<String>,
    #[serde(default)]
    pub items: Vec<Item>,
}

impl Group {
    pub fn show_install_all(&self) -> bool {
        if let Some(explicit) = self.install_all {
            return explicit;
        }
        let pkg_count = self
            .items
            .iter()
            .filter(|i| matches!(i.kind, ItemKind::Dnf { .. } | ItemKind::Flatpak { .. }))
            .count();
        pkg_count >= 2
    }

    pub fn batch_label(&self) -> &str {
        if let Some(label) = &self.install_all_label {
            return label;
        }
        let all_pkgs = self
            .items
            .iter()
            .filter(|i| !matches!(i.kind, ItemKind::Action { .. }))
            .all(|i| matches!(i.kind, ItemKind::Dnf { .. } | ItemKind::Flatpak { .. }));
        if all_pkgs {
            "Install All"
        } else {
            "Enable All"
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Item {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(flatten)]
    pub kind: ItemKind,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemKind {
    /// Native Fedora / Terra / COPR RPM packages managed with dnf.
    Dnf {
        packages: Vec<String>,
        /// Optional RPM repo ID (e.g. "terra") required before installing.
        #[serde(default)]
        requires_repo: Option<String>,
    },
    /// Flatpak application.
    Flatpak {
        app_id: String,
        #[serde(default = "default_flathub")]
        remote: String,
        #[serde(default = "default_system_scope")]
        scope: Scope,
    },
    /// Flatpak remote (e.g. flathub, fedora).
    FlatpakRemote {
        remote: String,
        #[serde(default)]
        url: Option<String>,
        #[serde(default = "default_system_scope")]
        scope: Scope,
    },
    /// Fedora COPR repository (e.g. "xariann/tools").
    Copr { repo: String },
    /// Systemd service or timer unit.
    Systemd {
        unit: String,
        #[serde(default = "default_system_scope")]
        scope: Scope,
    },
    /// GNOME GSettings boolean or value toggle.
    Gsettings {
        schema: String,
        key: String,
        #[serde(default = "default_true_val")]
        on_value: String,
        #[serde(default = "default_false_val")]
        off_value: String,
    },
    /// Firewalld zone port/service or default-zone toggle.
    Firewall {
        #[serde(default = "default_zone")]
        zone: String,
        #[serde(default)]
        ports: Vec<String>,
        #[serde(default)]
        service: Option<String>,
        #[serde(default)]
        set_default_zone: bool,
    },
    /// Arbitrary stateful shell toggle (check exits 0 when enabled).
    Custom {
        check: String,
        enable: String,
        #[serde(default)]
        disable: Option<String>,
        #[serde(default)]
        root: bool,
    },
    /// One-off action button (not an on/off toggle).
    Action {
        command: String,
        #[serde(default = "default_button_label")]
        button_label: String,
        #[serde(default)]
        root: bool,
        #[serde(default)]
        show_output: bool,
    },
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    System,
    User,
}

fn default_flathub() -> String {
    "flathub".to_string()
}

fn default_system_scope() -> Scope {
    Scope::System
}

fn default_true_val() -> String {
    "true".to_string()
}

fn default_false_val() -> String {
    "false".to_string()
}

fn default_zone() -> String {
    "public".to_string()
}

fn default_button_label() -> String {
    "Run".to_string()
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: Config,
    /// The file's contents, to notice changes made elsewhere before editing.
    pub text: String,
    pub source_path: Option<PathBuf>,
}

pub fn user_config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("fedora-control")
        .join("config.toml")
}

/// Search order:
/// 1. ~/.config/fedora-control/config.toml (user override)
/// 2. /etc/fedora-control/config.toml (system admin override)
/// 3. /usr/share/fedora-control/config.toml (package default)
/// 4. ./config.toml (local dev fallback)
/// 5. Embedded compile-time default
pub fn load_config() -> Result<LoadedConfig> {
    let candidates = [
        user_config_path(),
        PathBuf::from("/etc/fedora-control/config.toml"),
        PathBuf::from("/usr/share/fedora-control/config.toml"),
        PathBuf::from("config.toml"),
    ];

    for path in candidates {
        if path.is_file() {
            let content = fs::read_to_string(&path)
                .with_context(|| format!("Failed to read {}", path.display()))?;
            let config: Config = toml::from_str(&content)
                .with_context(|| format!("Failed to parse TOML in {}", path.display()))?;
            return Ok(LoadedConfig {
                config,
                text: content,
                source_path: Some(path),
            });
        }
    }

    let config: Config =
        toml::from_str(DEFAULT_CONFIG_TOML).context("Failed to parse embedded default config")?;
    Ok(LoadedConfig {
        config,
        text: DEFAULT_CONFIG_TOML.to_string(),
        source_path: None,
    })
}

/// Ensures ~/.config/fedora-control/config.toml exists (copying the active or default config)
/// and returns its path so the user can edit it easily.
pub fn ensure_user_config(current_source: Option<&Path>) -> Result<PathBuf> {
    let dest = user_config_path();
    if !dest.exists() {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let seed = match current_source {
            Some(src) if src.is_file() => fs::read_to_string(src)?,
            _ => DEFAULT_CONFIG_TOML.to_string(),
        };
        fs::write(&dest, seed)?;
    }
    Ok(dest)
}

/// Resets ~/.config/fedora-control/config.toml back to the shipped default.
pub fn reset_user_config() -> Result<PathBuf> {
    let dest = user_config_path();
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let system_default = Path::new("/usr/share/fedora-control/config.toml");
    let seed = if system_default.is_file() {
        fs::read_to_string(system_default)?
    } else {
        DEFAULT_CONFIG_TOML.to_string()
    };
    fs::write(&dest, seed)?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_parses_cleanly() {
        let cfg: Config =
            toml::from_str(DEFAULT_CONFIG_TOML).expect("default config.toml must be valid TOML");
        assert!(!cfg.pages.is_empty(), "default config should define pages");
        let mut ids = std::collections::HashSet::new();
        for page in &cfg.pages {
            assert!(!page.groups.is_empty(), "page {} has no groups", page.id);
            for group in &page.groups {
                for item in &group.items {
                    assert!(
                        ids.insert(item.id.clone()),
                        "duplicate item id: {}",
                        item.id
                    );
                }
            }
        }
    }
}
