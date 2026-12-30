//! Works out what a switch, button or "Install All" will do, describes it for
//! the confirmation dialog, and then carries out that same plan.

use crate::config::{Item, ItemKind, Scope};
use crate::dnf::{self, Change, DnfPlan, Package};
use crate::flatpak::{self, Op, Session};
use crate::runner::{self, CommandResult};

#[derive(Debug, Clone)]
pub enum Request {
    Toggle(Item, bool),
    EnableAll { title: String, items: Vec<Item> },
    Action(Item),
}

#[derive(Debug)]
enum Step {
    Dnf(DnfPlan),
    Flatpak(Session),
    Firewall(Vec<String>),
    Toggle(Item, bool),
    Action(Item),
}

/// One titled list in the confirmation dialog.
#[derive(Debug, PartialEq, Eq)]
pub struct Section {
    pub heading: String,
    pub lines: Vec<String>,
    pub is_script: bool,
}

/// Everything that will happen once the user agrees.
#[derive(Debug, Default)]
pub struct Plan {
    pub heading: String,
    pub notes: Vec<String>,
    pub sections: Vec<Section>,
    pub confirm_label: &'static str,
    pub removes_software: bool,
    /// Plain settings switches run straight away, as they are easily undone.
    pub needs_confirmation: bool,
    steps: Vec<Step>,
}

#[derive(Debug)]
pub enum Outcome {
    Ready(Plan),
    NothingToDo,
    Failed(String),
}

const SCRIPT_NOTE: &str =
    "This runs a script, so the exact changes can't be listed. You can read the script below.";
const ADMIN_NOTE: &str = "It runs with administrator rights.";
const COPR_NOTE: &str = "COPR repositories are personal software sources that Fedora does not \
                         check. Only continue if you trust the owner.";

pub fn prepare(request: &Request) -> Outcome {
    let result = match request {
        Request::Toggle(item, enable) => prepare_toggle(item, *enable),
        Request::EnableAll { title, items } => prepare_all(title, items),
        Request::Action(item) => Ok(Some(prepare_action(item))),
    };
    match result {
        Ok(Some(plan)) => Outcome::Ready(plan),
        Ok(None) => Outcome::NothingToDo,
        Err(e) => Outcome::Failed(e),
    }
}

fn check_dnf_repo(repo: &Option<String>) -> Result<(), String> {
    match repo {
        Some(repo) if !runner::check_repo_present(repo) => Err(format!(
            "Repository '{repo}' is not enabled yet. Enable it in Sources & Repos first."
        )),
        _ => Ok(()),
    }
}

fn check_flatpak_remote(remote: &str, scope: Scope) -> Result<(), String> {
    if runner::flatpak_remote_exists(remote, scope) {
        Ok(())
    } else {
        Err(format!(
            "Flatpak remote '{remote}' is not configured yet. Enable it in Sources & Repos first."
        ))
    }
}

fn prepare_toggle(item: &Item, enable: bool) -> Result<Option<Plan>, String> {
    let mut plan = Plan {
        needs_confirmation: true,
        ..Default::default()
    };
    let (verb, label) = match &item.kind {
        ItemKind::Dnf {
            packages,
            requires_repo,
        } => {
            if packages.is_empty() {
                return Err("This item does not list any packages.".to_string());
            }
            if enable {
                check_dnf_repo(requires_repo)?;
            }
            let Some(dnf_plan) = dnf::preview(packages, enable)? else {
                return Ok(None);
            };
            plan.add_dnf(dnf_plan);
            if enable { ("Install", "Install") } else { ("Remove", "Remove") }
        }
        ItemKind::Flatpak {
            app_id,
            remote,
            scope,
        } => {
            let session = if enable {
                check_flatpak_remote(remote, *scope)?;
                flatpak::install(*scope, remote, std::slice::from_ref(app_id))?
            } else {
                flatpak::uninstall(*scope, app_id)?
            };
            let Some(session) = session else {
                return Ok(None);
            };
            plan.add_flatpak(session, std::slice::from_ref(app_id));
            if enable { ("Install", "Install") } else { ("Remove", "Remove") }
        }
        ItemKind::Copr { repo } => {
            plan.notes.push(if enable {
                COPR_NOTE.to_string()
            } else {
                "Apps you installed from it stay on this computer, but won't get updates from it."
                    .to_string()
            });
            plan.add_section("Software source", vec![format!("COPR {repo}")]);
            plan.steps.push(Step::Toggle(item.clone(), enable));
            if enable { ("Turn On", "Turn On") } else { ("Turn Off", "Turn Off") }
        }
        ItemKind::FlatpakRemote { remote, url, .. } => {
            plan.notes.push(if enable {
                "This lets you install Flatpak apps from this source.".to_string()
            } else {
                "You won't be able to install or update Flatpak apps from this source.".to_string()
            });
            let line = match url {
                Some(url) if enable => format!("{remote} ({url})"),
                _ => remote.clone(),
            };
            plan.add_section("Software source", vec![line]);
            plan.steps.push(Step::Toggle(item.clone(), enable));
            if enable { ("Turn On", "Turn On") } else { ("Turn Off", "Turn Off") }
        }
        ItemKind::Custom {
            enable: on,
            disable,
            root,
            ..
        } => {
            let script = if enable {
                on
            } else {
                disable
                    .as_ref()
                    .ok_or("This item does not define a way to turn it off.")?
            };
            plan.add_script_notes(*root);
            plan.add_script("Script", script);
            plan.steps.push(Step::Toggle(item.clone(), enable));
            if enable { ("Turn On", "Run Script") } else { ("Turn Off", "Run Script") }
        }
        ItemKind::Systemd { .. } | ItemKind::Gsettings { .. } | ItemKind::Firewall { .. } => {
            plan.needs_confirmation = false;
            plan.steps.push(Step::Toggle(item.clone(), enable));
            ("Change", "Change")
        }
        ItemKind::Action { .. } => return Err("Cannot toggle an action item.".to_string()),
    };
    plan.heading = format!("{verb} {}?", item.title);
    plan.confirm_label = label;
    Ok(Some(plan))
}

fn prepare_action(item: &Item) -> Plan {
    let mut plan = Plan {
        heading: format!("Run {}?", item.title),
        confirm_label: "Run Script",
        needs_confirmation: true,
        ..Default::default()
    };
    if let ItemKind::Action { command, root, .. } = &item.kind {
        plan.add_script_notes(*root);
        plan.add_script("Script", command);
    }
    plan.steps.push(Step::Action(item.clone()));
    plan
}

/// Everything in a group that is currently off, in one plan: DNF packages in a
/// single transaction and Flatpak apps together per remote.
fn prepare_all(title: &str, items: &[Item]) -> Result<Option<Plan>, String> {
    let mut packages: Vec<String> = Vec::new();
    let mut flatpaks: Vec<(Scope, &str, Vec<String>)> = Vec::new();
    let mut firewall: Vec<String> = Vec::new();
    let mut others: Vec<&Item> = Vec::new();
    let mut settings: Vec<String> = Vec::new();

    for item in items {
        if matches!(item.kind, ItemKind::Action { .. }) || runner::check_item(item) == Some(true) {
            continue;
        }
        match &item.kind {
            ItemKind::Dnf {
                packages: names,
                requires_repo,
            } => {
                check_dnf_repo(requires_repo)?;
                for name in names {
                    if !packages.contains(name) {
                        packages.push(name.clone());
                    }
                }
            }
            ItemKind::Flatpak {
                app_id,
                remote,
                scope,
            } => {
                check_flatpak_remote(remote, *scope)?;
                match flatpaks
                    .iter_mut()
                    .find(|(s, r, _)| s == scope && r == remote)
                {
                    Some((_, _, ids)) => ids.push(app_id.clone()),
                    None => flatpaks.push((*scope, remote, vec![app_id.clone()])),
                }
            }
            ItemKind::Firewall { .. } => {
                firewall.extend(runner::firewall_lines(item, true));
                settings.push(item.title.clone());
            }
            ItemKind::Systemd { .. } | ItemKind::Gsettings { .. } => {
                settings.push(item.title.clone());
                others.push(item);
            }
            _ => others.push(item),
        }
    }

    let mut plan = Plan {
        needs_confirmation: true,
        ..Default::default()
    };
    if !packages.is_empty() {
        if let Some(dnf_plan) = dnf::preview(&packages, true)? {
            plan.add_dnf(dnf_plan);
        }
    }
    for (scope, remote, ids) in flatpaks {
        if let Some(session) = flatpak::install(scope, remote, &ids)? {
            plan.add_flatpak(session, &ids);
        }
    }
    if !firewall.is_empty() {
        plan.steps.push(Step::Firewall(firewall));
    }

    let mut sources = Vec::new();
    let mut has_copr = false;
    let mut scripts = Vec::new();
    for item in others {
        match &item.kind {
            ItemKind::Copr { repo } => {
                has_copr = true;
                sources.push(format!("COPR {repo}"));
            }
            ItemKind::FlatpakRemote { remote, .. } => sources.push(format!("Flatpak {remote}")),
            ItemKind::Custom { enable, root, .. } => {
                scripts.push((item.title.as_str(), enable.as_str(), *root))
            }
            _ => {}
        }
        plan.steps.push(Step::Toggle(item.clone(), true));
    }
    if has_copr {
        plan.notes.push(COPR_NOTE.to_string());
    }
    plan.add_section("Software sources to turn on", sources);
    plan.add_section("Settings to turn on", settings);
    if !scripts.is_empty() {
        plan.notes.push(
            "This includes scripts, whose exact changes can't be listed. You can read them below."
                .to_string(),
        );
        if scripts.iter().any(|(_, _, root)| *root) {
            plan.notes
                .push("Some of them run with administrator rights.".to_string());
        }
        for (name, script, _) in scripts {
            plan.add_script(&format!("Script: {name}"), script);
        }
    }

    if plan.steps.is_empty() {
        return Ok(None);
    }
    plan.heading = format!("Set up everything in {title}?");
    plan.confirm_label = "Continue";
    Ok(Some(plan))
}

fn counted(text: &str, count: usize) -> String {
    format!("{text} ({count})")
}

impl Plan {
    fn add_section(&mut self, heading: &str, lines: Vec<String>) {
        if !lines.is_empty() {
            self.sections.push(Section {
                heading: heading.to_string(),
                lines,
                is_script: false,
            });
        }
    }

    fn add_script(&mut self, heading: &str, script: &str) {
        self.sections.push(Section {
            heading: heading.to_string(),
            lines: script.trim().lines().map(str::to_string).collect(),
            is_script: true,
        });
    }

    fn add_script_notes(&mut self, root: bool) {
        self.notes.push(SCRIPT_NOTE.to_string());
        if root {
            self.notes.push(ADMIN_NOTE.to_string());
        }
    }

    fn add_dnf(&mut self, dnf_plan: DnfPlan) {
        let pkgs = &dnf_plan.packages;
        let list = |wanted: &dyn Fn(&Package) -> bool| -> Vec<String> {
            pkgs.iter()
                .filter(|p| wanted(p))
                .map(|p| format!("{}  {}  ({})", p.name, p.version, p.size))
                .collect()
        };
        let replaced = |p: &Package| p.change == Change::Replaced && p.goes_away();
        // A removal nobody asked for matters most, so those lists come first.
        let extra_removed = pkgs
            .iter()
            .filter(|p| p.goes_away() && p.change != Change::Remove)
            .count();
        // Without installs, "Removing" is what the user asked for.
        let is_removal = pkgs.iter().all(|p| p.change.is_removal());
        let removed = if is_removal { "You asked to remove" } else { "Will be removed" };

        let groups: [(&str, Vec<String>); 10] = [
            (removed, list(&|p| p.change == Change::Remove)),
            (
                "Also removed, because they need it",
                list(&|p| p.change == Change::RemoveDependent),
            ),
            (
                "Also removed, because nothing else uses them",
                list(&|p| p.change == Change::RemoveUnused),
            ),
            ("Removed, because something new replaces them", list(&replaced)),
            ("You asked to install", list(&|p| p.change == Change::Install)),
            (
                "Also installed, because they are needed",
                list(&|p| p.change == Change::InstallDependency),
            ),
            (
                "Also installed, as recommended extras",
                list(&|p| p.change == Change::InstallWeak),
            ),
            ("Updated", list(&|p| p.change == Change::Upgrade)),
            (
                "Changed to an older version",
                list(&|p| p.change == Change::Downgrade),
            ),
            ("Installed again", list(&|p| p.change == Change::Reinstall)),
        ];

        let total_removed = pkgs.iter().filter(|p| p.goes_away()).count();
        if is_removal && extra_removed > 0 {
            self.notes.push(format!(
                "This removes {total_removed} packages in total, not only the one{} you chose.",
                if total_removed - extra_removed == 1 { "" } else { "s" }
            ));
        } else if total_removed > 0 && !is_removal {
            self.notes.push(format!(
                "Installing this also removes {total_removed} package{}.",
                if total_removed == 1 { "" } else { "s" }
            ));
        }
        if !dnf_plan.size_notes.is_empty() {
            self.notes.push(format!("{}.", dnf_plan.size_notes.join(", ")));
        }
        self.removes_software |= total_removed > 0;
        for (heading, lines) in groups {
            self.add_section(&counted(heading, lines.len()), lines);
        }
        self.steps.push(Step::Dnf(dnf_plan));
    }

    fn add_flatpak(&mut self, session: Session, requested: &[String]) {
        // Config entries may include a branch: "org.example.App//stable".
        let is_requested = |id: &str| {
            requested.iter().any(|r| {
                let r = r.strip_prefix("app/").or(r.strip_prefix("runtime/")).unwrap_or(r);
                r.split('/').next() == Some(id)
            })
        };
        let list = |op: Op, asked: bool| -> Vec<String> {
            session
                .refs
                .iter()
                .filter(|r| r.op == op && is_requested(&r.id) == asked)
                .map(|r| {
                    let size = r.download.trim_start_matches("< ");
                    if size.is_empty() {
                        format!("{}  {}", r.id, r.branch)
                    } else {
                        format!("{}  {}  (download up to {size})", r.id, r.branch)
                    }
                })
                .collect()
        };
        let mut updated = list(Op::Update, true);
        updated.extend(list(Op::Update, false));
        let groups = [
            ("Flatpak apps to remove", list(Op::Remove, true)),
            ("Flatpak parts also removed", list(Op::Remove, false)),
            ("Flatpak apps to install", list(Op::Install, true)),
            ("Flatpak parts also installed", list(Op::Install, false)),
            ("Flatpak items updated", updated),
        ];
        self.removes_software |= session.refs.iter().any(|r| r.op == Op::Remove);
        for (heading, lines) in groups {
            self.add_section(&counted(heading, lines.len()), lines);
        }
        self.steps.push(Step::Flatpak(session));
    }

    /// Carries out the plan, stopping at the first problem.
    pub fn execute(self) -> CommandResult {
        let mut logs: Vec<String> = Vec::new();
        for (done, step) in self.steps.into_iter().enumerate() {
            let mut res = match step {
                Step::Dnf(plan) => plan.execute(),
                Step::Flatpak(session) => session.confirm(),
                Step::Firewall(lines) => runner::run_firewall(lines),
                Step::Toggle(item, enable) => runner::apply_toggle(&item, enable),
                Step::Action(item) => runner::run_action(&item),
            };
            logs.push(std::mem::take(&mut res.output));
            if !res.success {
                if done > 0 {
                    logs.push("The steps before this one were completed.".to_string());
                    // "Nothing was changed" would no longer be true.
                    res.outdated = false;
                }
                res.output = logs.join("\n\n");
                return res;
            }
        }
        CommandResult {
            success: true,
            output: logs.join("\n\n"),
            ..Default::default()
        }
    }
}
