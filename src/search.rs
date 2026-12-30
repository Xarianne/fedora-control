//! Searches DNF packages and Flatpak apps, as the normal user.

use crate::config::{Item, ItemKind, Scope};
use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};
use std::thread;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Dnf {
        package: String,
        /// Set for repositories that are not part of Fedora itself.
        requires_repo: Option<String>,
    },
    Flatpak {
        /// May end in "//branch" when it isn't the usual stable branch.
        app_id: String,
        remote: String,
        scope: Scope,
    },
}

#[derive(Debug, Clone)]
pub struct Hit {
    pub source: Source,
    pub name: String,
    pub description: String,
    /// Where it comes from, such as "Fedora" or "flathub".
    pub origin: String,
    pub installed: bool,
}

impl Hit {
    pub fn to_item(&self) -> Item {
        let (id, kind) = match &self.source {
            Source::Dnf {
                package,
                requires_repo,
            } => (
                format!("dnf-{package}"),
                ItemKind::Dnf {
                    packages: vec![package.clone()],
                    requires_repo: requires_repo.clone(),
                },
            ),
            Source::Flatpak {
                app_id,
                remote,
                scope,
            } => (
                format!("flatpak-{app_id}"),
                ItemKind::Flatpak {
                    app_id: app_id.clone(),
                    remote: remote.clone(),
                    scope: *scope,
                },
            ),
        };
        Item {
            id,
            title: self.name.clone(),
            subtitle: Some(self.description.clone()).filter(|d| !d.is_empty()),
            kind,
        }
    }
}

/// Each source reports separately, so one failing doesn't hide the other.
#[derive(Debug)]
pub struct Results {
    pub dnf: Result<Vec<Hit>, String>,
    pub flatpak: Result<Vec<Hit>, String>,
}

pub fn search(query: &str) -> Results {
    // Words starting with a dash would be taken for command options.
    let words: Vec<&str> = query
        .split_whitespace()
        .map(|w| w.trim_start_matches('-'))
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return Results {
            dnf: Ok(Vec::new()),
            flatpak: Ok(Vec::new()),
        };
    }
    thread::scope(|s| {
        let flatpak = s.spawn(|| search_flatpak(&words.join(" ")));
        let dnf = search_dnf(&words);
        Results {
            dnf,
            flatpak: flatpak
                .join()
                .unwrap_or_else(|_| Err("The Flatpak search stopped unexpectedly.".to_string())),
        }
    })
}

fn output(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        // The output is parsed, so it must not be translated.
        .env("LC_ALL", "C.UTF-8")
        .env_remove("LANGUAGE")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Failed to launch {program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn search_dnf(words: &[&str]) -> Result<Vec<Hit>, String> {
    // "-y" only accepts the keys of repositories that are already set up.
    let mut args = vec!["-y", "search"];
    args.extend(words);
    let mut found = parse_dnf_search(&output("dnf", &args)?);
    if found.is_empty() {
        return Ok(Vec::new());
    }
    // Developer files are rarely what someone looks for. Keep them, but last.
    found.sort_by_key(|(name, _)| {
        ["-devel", "-debuginfo", "-debugsource", "-static"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
    });

    let mut args = vec![
        "-y",
        "repoquery",
        "--available",
        "--latest-limit=1",
        "--qf",
        "%{name}\t%{repoid}\n",
    ];
    args.extend(found.iter().map(|(name, _)| name.as_str()));
    let repos: HashMap<String, String> = output("dnf", &args)?
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(name, repo)| (name.to_string(), repo.trim().to_string()))
        .collect();
    let installed: HashSet<String> = output("rpm", &["-qa", "--qf", "%{NAME}\n"])?
        .lines()
        .map(str::to_string)
        .collect();

    Ok(found
        .into_iter()
        .map(|(name, description)| {
            let repo = repos.get(&name).cloned();
            Hit {
                installed: installed.contains(&name),
                origin: match &repo {
                    Some(r) if is_fedora_repo(r) => "Fedora".to_string(),
                    Some(r) => r.clone(),
                    None => "an unknown source".to_string(),
                },
                source: Source::Dnf {
                    package: name.clone(),
                    requires_repo: repo.filter(|r| !is_fedora_repo(r)),
                },
                name,
                description,
            }
        })
        .collect())
}

fn is_fedora_repo(repo: &str) -> bool {
    matches!(
        repo,
        "fedora" | "updates" | "updates-testing" | "fedora-cisco-openh264"
    )
}

/// Reads " name.arch<TAB>summary" lines, keeping DNF's order of relevance.
fn parse_dnf_search(text: &str) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    text.lines()
        .filter(|l| l.starts_with(' '))
        .filter_map(|l| l.trim().split_once('\t'))
        .filter_map(|(package, summary)| {
            let (name, _arch) = package.rsplit_once('.')?;
            seen.insert(name.to_string())
                .then(|| (name.to_string(), summary.trim().to_string()))
        })
        .collect()
}

fn search_flatpak(query: &str) -> Result<Vec<Hit>, String> {
    let found = output(
        "flatpak",
        &[
            "search",
            "--columns=application:f,name:f,description:f,remotes:f,branch:f",
            query,
        ],
    )?;
    if !found.contains('\t') {
        return Ok(Vec::new());
    }
    let installed = output(
        "flatpak",
        &["list", "--columns=application:f,branch:f,installation:f"],
    )?;
    let system_remotes = output("flatpak", &["remotes", "--system", "--columns=name:f"])?;
    let mut hits = parse_flatpak_search(&found, &installed, &system_remotes);
    hits.sort_by_key(|hit| flatpak_rank(hit, query));
    Ok(hits)
}

/// Lower is better: the app itself, then similar names, then everything else,
/// with add-ons and manuals (which use other branches) after real apps.
fn flatpak_rank(hit: &Hit, query: &str) -> (u8, bool) {
    let Source::Flatpak { app_id, .. } = &hit.source else {
        return (u8::MAX, true);
    };
    let (id, special_branch) = match app_id.split_once("//") {
        Some((id, _)) => (id, true),
        None => (app_id.as_str(), false),
    };
    let query = query.to_lowercase();
    let name = hit.name.to_lowercase();
    let short_id = id.rsplit('.').next().unwrap_or(id).to_lowercase();
    let closeness = if name == query || short_id == query {
        0
    } else if name.starts_with(&query) {
        1
    } else if name.contains(&query) {
        2
    } else {
        3
    };
    (closeness, special_branch)
}

fn parse_flatpak_search(found: &str, installed: &str, system_remotes: &str) -> Vec<Hit> {
    let installed: Vec<Vec<&str>> = installed.lines().map(|l| l.split('\t').collect()).collect();
    let mut seen = HashSet::new();
    let mut hits = Vec::new();
    for line in found.lines() {
        let fields: Vec<&str> = line.split('\t').map(str::trim).collect();
        let [id, name, description, remotes, branch] = fields[..] else {
            continue;
        };
        let Some(remote) = remotes.split(',').next().filter(|r| !r.is_empty()) else {
            continue;
        };
        let app_id = if branch == "stable" || branch.is_empty() {
            id.to_string()
        } else {
            format!("{id}//{branch}")
        };
        if !seen.insert(app_id.clone()) {
            continue;
        }
        let present = installed
            .iter()
            .find(|f| f.first() == Some(&id) && f.get(1).is_none_or(|b| *b == branch));
        let scope = match present.and_then(|f| f.get(2)) {
            Some(&"user") => Scope::User,
            Some(_) => Scope::System,
            None if system_remotes.lines().any(|r| r.trim() == remote) => Scope::System,
            None => Scope::User,
        };
        hits.push(Hit {
            installed: present.is_some(),
            origin: remote.to_string(),
            source: Source::Flatpak {
                app_id,
                remote: remote.to_string(),
                scope,
            },
            name: if name.is_empty() { id } else { name }.to_string(),
            description: description.to_string(),
        });
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dnf_results_are_read_once_each() {
        let found = parse_dnf_search(
            "Matched fields: name (exact)\n gimp.x86_64\tImage editor\nMatched fields: name\n \
             gimp-devel.i686\tKit\n gimp-devel.x86_64\tKit\n",
        );
        assert_eq!(found.len(), 2);
        assert_eq!(found[0], ("gimp".to_string(), "Image editor".to_string()));
    }

    #[test]
    fn the_app_itself_comes_before_its_manual() {
        let mut hits = parse_flatpak_search(
            "org.gimp.GIMP.Manual\tGIMP User Manual\t\tflathub\t2.10\n\
             org.gimp.GIMP\tGNU Image Manipulation Program\t\tflathub\tstable\n",
            "",
            "flathub\n",
        );
        hits.sort_by_key(|h| flatpak_rank(h, "gimp"));
        assert_eq!(hits[0].name, "GNU Image Manipulation Program");
    }

    #[test]
    fn flatpak_results_know_scope_and_branch() {
        let hits = parse_flatpak_search(
            "org.a.App\tApp\tDoes things\tflathub\tstable\norg.a.Plug\tPlug\t\tmine\t3\nNo matches found\n",
            "org.a.App\tstable\tuser\n",
            "flathub\n",
        );
        assert_eq!(hits.len(), 2);
        assert!(hits[0].installed);
        assert!(matches!(&hits[0].source, Source::Flatpak { scope: Scope::User, .. }));
        assert!(!hits[1].installed);
        assert!(matches!(&hits[1].source,
            Source::Flatpak { app_id, scope: Scope::User, .. } if app_id == "org.a.Plug//3"));
    }
}
