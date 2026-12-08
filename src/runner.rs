use crate::config::{Item, ItemKind, Scope};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

#[derive(Debug, Clone)]
pub struct CommandResult {
    pub success: bool,
    pub cancelled: bool,
    pub output: String,
}

impl CommandResult {
    fn from_output(out: Result<Output, std::io::Error>, uses_pkexec: bool) -> Self {
        match out {
            Ok(output) => {
                let code = output.status.code().unwrap_or(-1);
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                let mut combined = String::new();
                if !stdout.trim().is_empty() {
                    combined.push_str(stdout.trim_end());
                }
                if !stderr.trim().is_empty() {
                    if !combined.is_empty() {
                        combined.push('\n');
                    }
                    combined.push_str(stderr.trim_end());
                }
                let cancelled = uses_pkexec && code == 126;
                Self {
                    success: output.status.success(),
                    cancelled,
                    output: if combined.is_empty() {
                        format!("Exited with status {code}")
                    } else {
                        combined
                    },
                }
            }
            Err(err) => Self {
                success: false,
                cancelled: false,
                output: format!("Failed to launch command: {err}"),
            },
        }
    }

    fn err(msg: impl Into<String>) -> Self {
        Self {
            success: false,
            cancelled: false,
            output: msg.into(),
        }
    }
}

fn scope_flag(scope: Scope) -> &'static str {
    match scope {
        Scope::System => "--system",
        Scope::User => "--user",
    }
}

fn current_user_and_home() -> (String, String) {
    let user = env::var("USER").unwrap_or_else(|_| "root".to_string());
    let home = env::var("HOME").unwrap_or_else(|_| format!("/home/{user}"));
    (user, home)
}

fn run_shell(script: &str, root: bool) -> CommandResult {
    if root {
        let (user, home) = current_user_and_home();
        let out = Command::new("pkexec")
            .args([
                "env",
                &format!("TARGET_USER={user}"),
                &format!("TARGET_HOME={home}"),
                "bash",
                "-euo",
                "pipefail",
                "-c",
                script,
            ])
            .output();
        CommandResult::from_output(out, true)
    } else {
        let out = Command::new("bash")
            .args(["-euo", "pipefail", "-c", script])
            .output();
        CommandResult::from_output(out, false)
    }
}

fn copr_repo_enabled(repo: &str) -> bool {
    let Some((owner, project)) = repo.split_once('/') else {
        return false;
    };
    let candidates = [
        format!("/etc/yum.repos.d/_copr:copr.fedorainfracloud.org:{owner}:{project}.repo"),
        format!("/etc/yum.repos.d/_copr_copr.fedorainfracloud.org-{owner}-{project}.repo"),
    ];
    for path in candidates {
        if let Ok(content) = fs::read_to_string(&path) {
            let mut in_main = false;
            for raw in content.lines() {
                let line = raw.trim();
                if line.starts_with('[') && line.ends_with(']') {
                    in_main = !line.contains("source") && !line.contains("debug");
                } else if in_main && line.starts_with("enabled") {
                    if let Some((_, val)) = line.split_once('=') {
                        return matches!(val.trim(), "1" | "true" | "True" | "yes");
                    }
                }
            }
            return true;
        }
    }
    false
}

fn flatpak_remote_exists(remote: &str, scope: Scope) -> bool {
    let Ok(out) = Command::new("flatpak")
        .args(["remotes", scope_flag(scope), "--columns=name"])
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|line| line.trim() == remote)
}

fn check_repo_present(repo_id: &str) -> bool {
    let dir = PathBuf::from("/etc/yum.repos.d");
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let section = format!("[{repo_id}]");
    for entry in entries.flatten() {
        if let Ok(text) = fs::read_to_string(entry.path()) {
            if text.lines().any(|l| l.trim() == section) {
                return true;
            }
        }
    }
    false
}

/// Returns `Some(true/false)` for stateful toggles, or `None` for one-off Actions.
pub fn check_item(item: &Item) -> Option<bool> {
    match &item.kind {
        ItemKind::Dnf { packages, .. } => {
            if packages.is_empty() {
                return Some(false);
            }
            let status = Command::new("rpm")
                .arg("-q")
                .args(packages)
                .output()
                .ok()?
                .status;
            Some(status.success())
        }
        ItemKind::Flatpak { app_id, scope, .. } => {
            let status = Command::new("flatpak")
                .args(["info", scope_flag(*scope), app_id])
                .output()
                .ok()?
                .status;
            Some(status.success())
        }
        ItemKind::FlatpakRemote { remote, scope, .. } => Some(flatpak_remote_exists(remote, *scope)),
        ItemKind::Copr { repo } => Some(copr_repo_enabled(repo)),
        ItemKind::Systemd { unit, scope } => {
            let mut cmd = Command::new("systemctl");
            if *scope == Scope::User {
                cmd.arg("--user");
            }
            let status = cmd.args(["is-enabled", "--quiet", unit]).output().ok()?.status;
            Some(status.success())
        }
        ItemKind::Gsettings {
            schema,
            key,
            on_value,
            ..
        } => {
            let out = Command::new("gsettings")
                .args(["get", schema, key])
                .output()
                .ok()?;
            if !out.status.success() {
                return Some(false);
            }
            let actual = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let unquoted = actual.trim_matches('\'');
            Some(actual == *on_value || unquoted == *on_value)
        }
        ItemKind::Firewall {
            zone,
            ports,
            service,
            set_default_zone,
        } => {
            if *set_default_zone {
                let out = Command::new("firewall-cmd")
                    .arg("--get-default-zone")
                    .output()
                    .ok()?;
                return Some(
                    out.status.success()
                        && String::from_utf8_lossy(&out.stdout).trim() == zone,
                );
            }
            if let Some(svc) = service {
                let status = Command::new("firewall-cmd")
                    .args([&format!("--zone={zone}"), &format!("--query-service={svc}")])
                    .output()
                    .ok()?
                    .status;
                if !status.success() {
                    return Some(false);
                }
            }
            for port in ports {
                let status = Command::new("firewall-cmd")
                    .args([&format!("--zone={zone}"), &format!("--query-port={port}")])
                    .output()
                    .ok()?
                    .status;
                if !status.success() {
                    return Some(false);
                }
            }
            Some(true)
        }
        ItemKind::Custom { check, .. } => {
            let status = Command::new("bash").args(["-c", check]).output().ok()?.status;
            Some(status.success())
        }
        ItemKind::Action { .. } => None,
    }
}

pub fn apply_toggle(item: &Item, enable: bool) -> CommandResult {
    match &item.kind {
        ItemKind::Dnf {
            packages,
            requires_repo,
        } => {
            if enable {
                if let Some(repo) = requires_repo {
                    if !check_repo_present(repo) {
                        return CommandResult::err(format!(
                            "Repository '{repo}' is not enabled yet. Enable it in Sources & Repos first."
                        ));
                    }
                }
            }
            let action = if enable { "install" } else { "remove" };
            let mut cmd = Command::new("pkexec");
            cmd.args(["dnf", action, "-y"]).args(packages);
            CommandResult::from_output(cmd.output(), true)
        }
        ItemKind::Flatpak {
            app_id,
            remote,
            scope,
        } => {
            if enable {
                if !flatpak_remote_exists(remote, *scope) {
                    return CommandResult::err(format!(
                        "Flatpak remote '{remote}' is not configured yet. Enable it in Sources & Repos first."
                    ));
                }
                let out = Command::new("flatpak")
                    .args([
                        "install",
                        scope_flag(*scope),
                        "--noninteractive",
                        remote,
                        app_id,
                    ])
                    .output();
                CommandResult::from_output(out, false)
            } else {
                let out = Command::new("flatpak")
                    .args(["uninstall", scope_flag(*scope), "--noninteractive", app_id])
                    .output();
                CommandResult::from_output(out, false)
            }
        }
        ItemKind::FlatpakRemote { remote, url, scope } => {
            if enable {
                let Some(repo_url) = url else {
                    return CommandResult::err(format!(
                        "No flatpakrepo URL configured for remote '{remote}'."
                    ));
                };
                let out = Command::new("flatpak")
                    .args([
                        "remote-add",
                        scope_flag(*scope),
                        "--if-not-exists",
                        remote,
                        repo_url,
                    ])
                    .output();
                CommandResult::from_output(out, false)
            } else {
                let out = Command::new("flatpak")
                    .args(["remote-delete", scope_flag(*scope), remote])
                    .output();
                CommandResult::from_output(out, false)
            }
        }
        ItemKind::Copr { repo } => {
            let sub = if enable { "enable" } else { "disable" };
            let out = Command::new("pkexec")
                .args(["dnf", "copr", sub, "-y", repo])
                .output();
            CommandResult::from_output(out, true)
        }
        ItemKind::Systemd { unit, scope } => {
            let action = if enable { "enable" } else { "disable" };
            match scope {
                Scope::System => {
                    let out = Command::new("pkexec")
                        .args(["systemctl", action, "--now", unit])
                        .output();
                    CommandResult::from_output(out, true)
                }
                Scope::User => {
                    let out = Command::new("systemctl")
                        .args(["--user", action, "--now", unit])
                        .output();
                    CommandResult::from_output(out, false)
                }
            }
        }
        ItemKind::Gsettings {
            schema,
            key,
            on_value,
            off_value,
        } => {
            let val = if enable { on_value } else { off_value };
            let out = Command::new("gsettings")
                .args(["set", schema, key, val])
                .output();
            CommandResult::from_output(out, false)
        }
        ItemKind::Firewall {
            zone,
            ports,
            service,
            set_default_zone,
        } => {
            let mut lines = Vec::new();
            if *set_default_zone {
                let target = if enable { zone.as_str() } else { "FedoraWorkstation" };
                lines.push(format!("firewall-cmd --set-default-zone={target}"));
            }
            let flag_prefix = if enable { "add" } else { "remove" };
            if let Some(svc) = service {
                lines.push(format!(
                    "firewall-cmd --permanent --zone={zone} --{flag_prefix}-service={svc}"
                ));
            }
            for port in ports {
                lines.push(format!(
                    "firewall-cmd --permanent --zone={zone} --{flag_prefix}-port={port}"
                ));
            }
            lines.push("firewall-cmd --reload".to_string());
            run_shell(&lines.join("\n"), true)
        }
        ItemKind::Custom {
            enable: enable_cmd,
            disable,
            root,
            ..
        } => {
            if enable {
                run_shell(enable_cmd, *root)
            } else if let Some(disable_cmd) = disable {
                run_shell(disable_cmd, *root)
            } else {
                CommandResult::err("This item does not define a disable action.")
            }
        }
        ItemKind::Action { .. } => CommandResult::err("Cannot toggle an action item."),
    }
}

pub fn run_action(item: &Item) -> CommandResult {
    match &item.kind {
        ItemKind::Action { command, root, .. } => run_shell(command, *root),
        _ => CommandResult::err("Item is not an action."),
    }
}

/// Installs/enables all currently-off toggle items in a group, batching DNF
/// packages into a single transaction and Flatpak apps per (scope, remote).
pub fn apply_batch_enable(items: &[Item]) -> CommandResult {
    let mut missing: Vec<&Item> = Vec::new();
    for item in items {
        if matches!(item.kind, ItemKind::Action { .. }) {
            continue;
        }
        if !check_item(item).unwrap_or(false) {
            missing.push(item);
        }
    }

    if missing.is_empty() {
        return CommandResult {
            success: true,
            cancelled: false,
            output: "Everything in this category is already enabled.".to_string(),
        };
    }

    let mut dnf_pkgs: Vec<String> = Vec::new();
    let mut flatpak_batches: Vec<(Scope, String, Vec<String>)> = Vec::new();
    let mut firewall_lines: Vec<String> = Vec::new();
    let mut others: Vec<&Item> = Vec::new();

    for item in missing {
        match &item.kind {
            ItemKind::Dnf {
                packages,
                requires_repo,
            } => {
                if let Some(repo) = requires_repo {
                    if !check_repo_present(repo) {
                        return CommandResult::err(format!(
                            "Repository '{repo}' is not enabled yet. Enable it in Sources first."
                        ));
                    }
                }
                for pkg in packages {
                    if !dnf_pkgs.contains(pkg) {
                        dnf_pkgs.push(pkg.clone());
                    }
                }
            }
            ItemKind::Flatpak {
                app_id,
                remote,
                scope,
            } => {
                if !flatpak_remote_exists(remote, *scope) {
                    return CommandResult::err(format!(
                        "Flatpak remote '{remote}' is not configured yet. Enable it in Sources first."
                    ));
                }
                if let Some((_, _, ids)) = flatpak_batches
                    .iter_mut()
                    .find(|(s, r, _)| s == scope && r == remote)
                {
                    ids.push(app_id.clone());
                } else {
                    flatpak_batches.push((*scope, remote.clone(), vec![app_id.clone()]));
                }
            }
            ItemKind::Firewall {
                zone,
                ports,
                service,
                set_default_zone,
            } => {
                if *set_default_zone {
                    firewall_lines.push(format!("firewall-cmd --set-default-zone={zone}"));
                }
                if let Some(svc) = service {
                    firewall_lines.push(format!(
                        "firewall-cmd --permanent --zone={zone} --add-service={svc}"
                    ));
                }
                for port in ports {
                    firewall_lines.push(format!(
                        "firewall-cmd --permanent --zone={zone} --add-port={port}"
                    ));
                }
            }
            _ => others.push(item),
        }
    }

    let mut logs: Vec<String> = Vec::new();

    if !dnf_pkgs.is_empty() {
        let mut cmd = Command::new("pkexec");
        cmd.args(["dnf", "install", "-y"]).args(&dnf_pkgs);
        let res = CommandResult::from_output(cmd.output(), true);
        logs.push(res.output.clone());
        if !res.success {
            return CommandResult {
                success: false,
                cancelled: res.cancelled,
                output: logs.join("\n\n"),
            };
        }
    }

    for (scope, remote, app_ids) in flatpak_batches {
        let mut cmd = Command::new("flatpak");
        cmd.args(["install", scope_flag(scope), "--noninteractive", &remote])
            .args(&app_ids);
        let res = CommandResult::from_output(cmd.output(), false);
        logs.push(res.output.clone());
        if !res.success {
            return CommandResult {
                success: false,
                cancelled: res.cancelled,
                output: logs.join("\n\n"),
            };
        }
    }

    if !firewall_lines.is_empty() {
        firewall_lines.push("firewall-cmd --reload".to_string());
        let res = run_shell(&firewall_lines.join("\n"), true);
        logs.push(res.output.clone());
        if !res.success {
            return CommandResult {
                success: false,
                cancelled: res.cancelled,
                output: logs.join("\n\n"),
            };
        }
    }

    for item in others {
        let res = apply_toggle(item, true);
        logs.push(format!("=== {} ===\n{}", item.title, res.output));
        if !res.success {
            return CommandResult {
                success: false,
                cancelled: res.cancelled,
                output: logs.join("\n\n"),
            };
        }
    }

    CommandResult {
        success: true,
        cancelled: false,
        output: logs.join("\n\n"),
    }
}
