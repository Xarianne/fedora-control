//! Previewing DNF changes, then running exactly the previewed plan.
//!
//! The preview is DNF's own answer to "what would you do?", asked as the normal
//! user with `--assumeno`. After confirmation, `dnf replay` gets a plan listing
//! those exact packages and refuses to run if anything differs.
//!
//! The plan deliberately names packages only. A plan made with `dnf --store`
//! points at already-downloaded files, and replaying those skips OpenPGP
//! signature checks. Named packages are downloaded and verified by root's DNF.

use crate::runner::CommandResult;
use serde_json::json;
use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Install,
    InstallDependency,
    InstallWeak,
    Upgrade,
    Downgrade,
    Reinstall,
    Remove,
    RemoveDependent,
    RemoveUnused,
    /// Goes away because an incoming package takes its place.
    Replaced,
}

impl Change {
    fn from_header(header: &str) -> Option<Self> {
        Some(match header {
            "Installing" => Self::Install,
            "Installing dependencies" => Self::InstallDependency,
            "Installing weak dependencies" => Self::InstallWeak,
            "Upgrading" => Self::Upgrade,
            "Downgrading" => Self::Downgrade,
            "Reinstalling" => Self::Reinstall,
            "Removing" => Self::Remove,
            "Removing dependent packages" => Self::RemoveDependent,
            "Removing unused dependencies" => Self::RemoveUnused,
            _ => return None,
        })
    }

    pub fn is_removal(self) -> bool {
        self.action() == "Remove"
    }

    fn action(self) -> &'static str {
        match self {
            Self::Install | Self::InstallDependency | Self::InstallWeak => "Install",
            Self::Upgrade => "Upgrade",
            Self::Downgrade => "Downgrade",
            Self::Reinstall => "Reinstall",
            Self::Remove | Self::RemoveDependent | Self::RemoveUnused => "Remove",
            Self::Replaced => "Replaced",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub change: Change,
    pub name: String,
    pub version: String,
    pub size: String,
    arch: String,
    repo: String,
    /// Name of the incoming package, for `Change::Replaced`.
    pub replaced_by: Option<String>,
}

impl Package {
    fn nevra(&self) -> String {
        format!("{}-{}.{}", self.name, self.version, self.arch)
    }

    /// Whether this package disappears, rather than changing version.
    pub fn goes_away(&self) -> bool {
        match self.change {
            Change::Remove | Change::RemoveDependent | Change::RemoveUnused => true,
            Change::Replaced => self.replaced_by.as_deref() != Some(self.name.as_str()),
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DnfPlan {
    pub packages: Vec<Package>,
    /// For example "Need to download 11 MiB." and "35 MiB extra will be used".
    pub size_notes: Vec<String>,
    json: String,
}

fn dnf() -> Command {
    let mut cmd = Command::new("dnf");
    // The output is parsed, so it must not be translated.
    cmd.env("LC_ALL", "C")
        .env_remove("LANGUAGE")
        .stdin(Stdio::null());
    cmd
}

/// `Ok(None)` means DNF has nothing to do.
pub fn preview(packages: &[String], install: bool) -> Result<Option<DnfPlan>, String> {
    if install {
        // Fetch current package lists, accepting the keys of already configured
        // repositories. If one repository is unreachable, the preview below
        // still decides whether the request can be satisfied.
        let _ = dnf().args(["makecache", "-y", "--refresh"]).output();
    }

    let action = if install { "install" } else { "remove" };
    let out = dnf()
        .args([action, "--assumeno"])
        .args(packages)
        .output()
        .map_err(|e| format!("Failed to launch dnf: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let both = format!("{}\n{}", stdout.trim(), stderr.trim());

    let pkgs = parse_table(&stdout)?;
    if pkgs.is_empty() {
        return if out.status.success() {
            Ok(None)
        } else {
            Err(both.trim().to_string())
        };
    }
    if !both.contains("Operation aborted by the user") {
        return Err(both.trim().to_string());
    }

    let reasons = if pkgs.iter().any(|p| p.change == Change::Replaced) {
        installed_reasons()?
    } else {
        HashMap::new()
    };
    let json = plan_json(&pkgs, packages, &reasons);
    Ok(Some(DnfPlan {
        packages: pkgs,
        size_notes: size_notes(&both),
        json,
    }))
}

/// Reads DNF's transaction table. Anything unfamiliar is an error: a preview
/// that silently leaves something out would be worse than none.
fn parse_table(stdout: &str) -> Result<Vec<Package>, String> {
    let odd = |line: &str| format!("Could not understand DNF's preview at this line:\n{line}");
    let mut pkgs: Vec<Package> = Vec::new();
    let mut lines = stdout.lines().skip_while(|l| {
        l.split_whitespace().collect::<Vec<_>>() != ["Package", "Arch", "Version", "Repository", "Size"]
    });
    if lines.next().is_none() {
        return Ok(pkgs);
    }

    let mut section = None;
    let mut expected = None;
    for line in lines.by_ref() {
        if line.trim().is_empty() {
            continue;
        }
        if line.trim() == "Transaction Summary:" {
            expected = Some(0usize);
            break;
        }
        if !line.starts_with(' ') {
            let header = line.trim_end().strip_suffix(':').ok_or_else(|| odd(line))?;
            section = Some(Change::from_header(header).ok_or_else(|| odd(line))?);
            continue;
        }
        let mut fields: Vec<&str> = line.split_whitespace().collect();
        let mut change = section.ok_or_else(|| odd(line))?;
        let mut replaced_by = None;
        if fields.len() == 7 && fields[0] == "replacing" {
            fields.remove(0);
            change = Change::Replaced;
            let incoming = pkgs
                .iter()
                .rev()
                .find(|p| p.change != Change::Replaced)
                .ok_or_else(|| odd(line))?;
            replaced_by = Some(incoming.name.clone());
        }
        let [name, arch, evr, repo, amount, unit] = fields[..] else {
            return Err(odd(line));
        };
        pkgs.push(Package {
            change,
            name: name.to_string(),
            version: evr.strip_prefix("0:").unwrap_or(evr).to_string(),
            size: format!("{amount} {unit}"),
            arch: arch.to_string(),
            repo: repo.to_string(),
            replaced_by,
        });
    }

    // Cross-check against DNF's own totals.
    let mut expected = expected.ok_or("DNF's preview ended unexpectedly.")?;
    for line in lines.take_while(|l| !l.trim().is_empty()) {
        let count = line
            .split_whitespace()
            .rev()
            .nth(1)
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(|| odd(line))?;
        expected += count;
    }
    if expected != pkgs.len() {
        return Err(format!(
            "DNF announced {expected} package changes, but {} could be read from its preview.",
            pkgs.len()
        ));
    }
    Ok(pkgs)
}

fn size_notes(output: &str) -> Vec<String> {
    let mut notes = Vec::new();
    for line in output.lines() {
        if let Some((_, need)) = line.split_once("Need to download ") {
            let need = need.trim().trim_end_matches('.');
            if !need.starts_with("0 ") {
                notes.push(format!("{need} to download"));
            }
        } else if let Some(rest) = line.trim().strip_prefix("After this operation, ") {
            let text = rest.split(" (").next().unwrap_or(rest).trim_end_matches('.');
            if let Some(size) = text.strip_suffix(" extra will be used") {
                if !size.starts_with("0 ") {
                    notes.push(format!("{size} more disk space used"));
                }
            } else if let Some(size) = text.strip_suffix(" will be freed") {
                notes.push(format!("{size} of disk space freed"));
            }
        }
    }
    notes
}

/// Why each installed package is there. An update must keep that reason, or
/// DNF would later treat the package differently when cleaning up.
fn installed_reasons() -> Result<HashMap<String, String>, String> {
    let out = dnf()
        .args(["repoquery", "--installed", "--qf", "%{name}.%{arch}\t%{reason}\n"])
        .output()
        .map_err(|e| format!("Failed to launch dnf: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(pkg, reason)| (pkg.to_string(), reason.trim().to_string()))
        .collect())
}

fn plan_json(pkgs: &[Package], requested: &[String], reasons: &HashMap<String, String>) -> String {
    let kept_reason = |p: &Package| -> &str {
        match reasons.get(&format!("{}.{}", p.name, p.arch)).map(String::as_str) {
            Some("Dependency") => "Dependency",
            Some("Weak Dependency") => "Weak Dependency",
            Some("Group") => "Group",
            // Never let an unknown reason make a package eligible for cleanup.
            _ => "User",
        }
    };
    let rpms: Vec<_> = pkgs
        .iter()
        .map(|p| {
            let reason = match p.change {
                Change::Install => "User",
                Change::InstallDependency => "Dependency",
                Change::InstallWeak => "Weak Dependency",
                Change::Upgrade | Change::Downgrade | Change::Reinstall => {
                    if requested.contains(&p.name) {
                        "User"
                    } else {
                        kept_reason(p)
                    }
                }
                Change::Replaced => kept_reason(p),
                Change::Remove => "User",
                Change::RemoveDependent => "Dependency",
                Change::RemoveUnused => "Clean",
            };
            let repo = if p.goes_away() || p.change == Change::Replaced {
                "@System"
            } else {
                p.repo.as_str()
            };
            json!({
                "nevra": p.nevra(),
                "action": p.change.action(),
                "reason": reason,
                "repo_id": repo,
            })
        })
        .collect();
    json!({ "rpms": rpms, "version": "1.0" }).to_string()
}

/// Reads the plan from standard input into a directory only root can write to,
/// so it can't be altered between the password prompt and the replay.
const REPLAY_SCRIPT: &str = r#"set -eu
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
cat > "$dir/transaction.json"
dnf "$@" "$dir"
"#;

impl DnfPlan {
    /// Runs exactly this plan as root, or nothing if the system has changed.
    pub fn execute(&self) -> CommandResult {
        let only_removes = self.packages.iter().all(|p| p.change.is_removal());
        let mut cmd = Command::new("pkexec");
        cmd.args(["sh", "-c", REPLAY_SCRIPT, "sh"]);
        if only_removes {
            // Removing needs no repositories, so it also works offline.
            cmd.args(["--disablerepo=*", "replay", "-y"]);
        } else {
            cmd.args(["--refresh", "replay", "-y"]);
        }
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let out = child.and_then(|mut child| {
            if let Some(mut stdin) = child.stdin.take() {
                // Fails harmlessly if the password prompt was cancelled.
                let _ = stdin.write_all(self.json.as_bytes());
            }
            child.wait_with_output()
        });
        let mut res = CommandResult::from_output(out, true);
        if !res.success && !res.cancelled && plan_was_refused(&res.output) {
            res.output = format!(
                "The system or the available packages changed after the preview, so nothing \
                 was installed or removed. Please try again to see an up-to-date preview.\n\n\
                 Details from DNF:\n{}",
                res.output
            );
            res.outdated = true;
        }
        res
    }
}

/// Messages `dnf replay` gives, before touching anything, on any difference.
fn plan_was_refused(output: &str) -> bool {
    output.contains("which is not present in the stored transaction")
        || (output.contains("Cannot perform ") && output.contains(" action"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALL: &str = "\
Package                   Arch   Version         Repository      Size
Installing:
 new-tool                 x86_64 0:1.0-1.fc45    updates     15.7 MiB
   replacing old-tool     x86_64 2:0.9-1.fc45    fedora      15.3 MiB
Installing dependencies:
 helper                   noarch 1:4.0-1.fc45    fedora       6.7 KiB
Upgrading:
 glib2                    x86_64 0:2.90.2-1.fc45 updates     15.7 MiB
   replacing glib2        x86_64 0:2.90.0-1.fc45 fedora      15.3 MiB

Transaction Summary:
 Installing:         2 packages
 Upgrading:          1 package
 Replacing:          2 packages

";

    #[test]
    fn reads_every_change() {
        let pkgs = parse_table(INSTALL).unwrap();
        assert_eq!(pkgs.len(), 5);
        assert_eq!(pkgs[0].nevra(), "new-tool-1.0-1.fc45.x86_64");
        assert_eq!(pkgs[1].nevra(), "old-tool-2:0.9-1.fc45.x86_64");
        assert!(pkgs[1].goes_away(), "obsoleted package disappears");
        assert!(!pkgs[4].goes_away(), "older version of an update does not");
    }

    #[test]
    fn plan_keeps_reasons_and_never_points_at_files() {
        let pkgs = parse_table(INSTALL).unwrap();
        let reasons = HashMap::from([("glib2.x86_64".to_string(), "Dependency".to_string())]);
        let json = plan_json(&pkgs, &["new-tool".into()], &reasons);
        let plan: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(plan["rpms"][0]["reason"], "User");
        assert_eq!(plan["rpms"][3]["action"], "Upgrade");
        assert_eq!(plan["rpms"][3]["reason"], "Dependency");
        assert_eq!(plan["rpms"][4]["repo_id"], "@System");
        assert!(!json.contains("package_path"));
        assert!(!json.contains("stored_transaction"));
    }

    #[test]
    fn unfamiliar_output_is_refused() {
        assert!(parse_table(&INSTALL.replace("Upgrading:\n", "Installing groups:\n")).is_err());
        assert!(parse_table(&INSTALL.replace("2 packages\n Upg", "3 packages\n Upg")).is_err());
        assert!(parse_table(INSTALL.split("Transaction").next().unwrap()).is_err());
        assert!(parse_table("Nothing to do.\n").unwrap().is_empty());
    }

    #[test]
    fn sizes_are_plain_language() {
        let out = "Total size of inbound packages is 11 MiB. Need to download 11 MiB.\n\
                   After this operation, 35 MiB extra will be used (install 35 MiB, remove 0 B).";
        assert_eq!(
            size_notes(out),
            ["11 MiB to download", "35 MiB more disk space used"]
        );
    }
}
