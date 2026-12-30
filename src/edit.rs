//! Adds items to the user's config file, keeping comments and layout.

use crate::config::{self, Config, Item, ItemKind, Scope};
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::fs;
use std::io::Write;
use std::path::Path;
use toml_edit::{value, Array, ArrayOfTables, DocumentMut, Item as TomlItem, Table};

/// The section an item should go to, as it was when the user picked it.
#[derive(Debug, Clone)]
pub struct Target {
    pub page_id: String,
    pub group_index: usize,
    pub group_title: String,
}

/// Saves `item` in the user's own config, creating that file from the
/// currently used config if there is none yet.
pub fn add_to_config(source: Option<&Path>, target: &Target, item: &Item) -> Result<()> {
    let path = config::ensure_user_config(source)?;
    let old = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    let new = add_item(&old, target, item)?;
    replace_file(&path, &new).with_context(|| format!("Failed to save {}", path.display()))
}

/// Whether both items stand for the same package or app.
pub fn same_software(a: &ItemKind, b: &ItemKind) -> bool {
    match (a, b) {
        (ItemKind::Dnf { packages: a, .. }, ItemKind::Dnf { packages: b, .. }) => a == b,
        (ItemKind::Flatpak { app_id: a, .. }, ItemKind::Flatpak { app_id: b, .. }) => a == b,
        _ => false,
    }
}

fn add_item(text: &str, target: &Target, item: &Item) -> Result<String> {
    let before: Config = toml::from_str(text).context("The config file has a mistake in it")?;
    let page_index = before
        .pages
        .iter()
        .position(|p| p.id == target.page_id)
        .ok_or_else(|| anyhow!("That tab is no longer in the config file"))?;
    let group = before.pages[page_index]
        .groups
        .get(target.group_index)
        .filter(|g| g.title == target.group_title)
        .ok_or_else(|| anyhow!("That section has changed in the config file"))?;
    if group.items.iter().any(|i| same_software(&i.kind, &item.kind)) {
        bail!("It is already in that section");
    }

    let taken = |id: &str| {
        before
            .pages
            .iter()
            .flat_map(|p| &p.groups)
            .flat_map(|g| &g.items)
            .any(|i| i.id == id)
    };
    let mut id = item.id.clone();
    let mut n = 2;
    while taken(&id) {
        id = format!("{}-{n}", item.id);
        n += 1;
    }

    let unusual = || anyhow!("This section is written in a style the app can't edit safely");
    let mut doc: DocumentMut = text.parse()?;
    let group = doc
        .get_mut("pages")
        .and_then(TomlItem::as_array_of_tables_mut)
        .and_then(|pages| pages.get_mut(page_index))
        .and_then(|page| page.get_mut("groups"))
        .and_then(TomlItem::as_array_of_tables_mut)
        .and_then(|groups| groups.get_mut(target.group_index))
        .ok_or_else(unusual)?;
    if group
        .get("items")
        .and_then(TomlItem::as_array)
        .is_some_and(Array::is_empty)
    {
        // "items = []" can't be followed by [[pages.groups.items]].
        group.remove("items");
    }
    group
        .entry("items")
        .or_insert(TomlItem::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or_else(unusual)?
        .push(item_table(&id, item)?);
    let new = doc.to_string();

    // Never save something the app can't read back as intended.
    let after: Config = toml::from_str(&new).context("The change would break the config file")?;
    let mut expected = before;
    let mut added = item.clone();
    added.id = id;
    expected.pages[page_index].groups[target.group_index]
        .items
        .push(added);
    ensure!(
        format!("{after:?}") == format!("{expected:?}"),
        "The change could not be made safely, so nothing was saved"
    );
    Ok(new)
}

fn item_table(id: &str, item: &Item) -> Result<Table> {
    let mut table = Table::new();
    table.decor_mut().set_prefix("\n");
    table["id"] = value(id);
    table["title"] = value(&item.title);
    if let Some(subtitle) = &item.subtitle {
        table["subtitle"] = value(subtitle);
    }
    match &item.kind {
        ItemKind::Dnf {
            packages,
            requires_repo,
        } => {
            table["kind"] = value("dnf");
            table["packages"] = value(packages.iter().collect::<Array>());
            if let Some(repo) = requires_repo {
                table["requires_repo"] = value(repo);
            }
        }
        ItemKind::Flatpak {
            app_id,
            remote,
            scope,
        } => {
            table["kind"] = value("flatpak");
            table["app_id"] = value(app_id);
            table["remote"] = value(remote);
            table["scope"] = value(match scope {
                Scope::System => "system",
                Scope::User => "user",
            });
        }
        _ => bail!("Only packages and Flatpak apps can be added here"),
    }
    Ok(table)
}

/// Swaps in the new contents in one step, so a crash can't leave half a file.
fn replace_file(path: &Path, text: &str) -> Result<()> {
    // Follow links, so a config kept in a dotfiles folder stays there.
    let path = path.canonicalize()?;
    let temp = path.with_extension(format!("toml.{}.tmp", std::process::id()));
    let write = || -> Result<()> {
        let mut file = fs::File::create(&temp)?;
        file.set_permissions(fs::metadata(&path)?.permissions())?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, &path)?;
        Ok(())
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gimp() -> Item {
        Item {
            id: "dnf-gimp".into(),
            title: "GIMP \"quoted\"".into(),
            subtitle: Some("Image editor".into()),
            kind: ItemKind::Dnf {
                packages: vec!["gimp".into()],
                requires_repo: None,
            },
        }
    }

    fn target(page: &str, index: usize, title: &str) -> Target {
        Target {
            page_id: page.into(),
            group_index: index,
            group_title: title.into(),
        }
    }

    /// Adding to any section only inserts lines; every other byte stays.
    fn assert_only_inserts(text: &str) {
        let config: Config = toml::from_str(text).unwrap();
        for page in &config.pages {
            for (i, group) in page.groups.iter().enumerate() {
                let new = add_item(text, &target(&page.id, i, &group.title), &gimp()).unwrap();
                let start = text
                    .bytes()
                    .zip(new.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                let extra = new.len() - text.len();
                let kept = (0..=start).any(|cut| {
                    text.as_bytes()[..cut] == new.as_bytes()[..cut]
                        && text.as_bytes()[cut..] == new.as_bytes()[cut + extra..]
                });
                assert!(kept, "other text changed in {} / {}", page.id, group.title);
            }
        }
    }

    #[test]
    fn keeps_everything_else_untouched() {
        assert_only_inserts(config::DEFAULT_CONFIG_TOML);
        // Lets a real config be checked too, without changing it.
        if let Ok(path) = std::env::var("FEDORA_CONTROL_TEST_CONFIG") {
            assert_only_inserts(&fs::read_to_string(path).unwrap());
        }
    }

    const SMALL: &str = "[[pages]]\nid = \"p\"\ntitle = \"P\"\n\n[[pages.groups]]\ntitle = \"G\" # note\nitems = []\n\n# about Q\n[[pages]]\nid = \"q\"\ntitle = \"Q\"\n";

    #[test]
    fn fills_an_empty_section() {
        let new = add_item(SMALL, &target("p", 0, "G"), &gimp()).unwrap();
        assert!(new.contains("title = \"G\" # note"));
        assert!(new.find("dnf-gimp").unwrap() < new.find("# about Q").unwrap());
    }

    #[test]
    fn refuses_duplicates_and_moved_sections() {
        let new = add_item(SMALL, &target("p", 0, "G"), &gimp()).unwrap();
        assert!(add_item(&new, &target("p", 0, "G"), &gimp()).is_err());
        assert!(add_item(SMALL, &target("p", 0, "Renamed"), &gimp()).is_err());
        assert!(add_item(SMALL, &target("gone", 0, "G"), &gimp()).is_err());
    }

    #[test]
    fn saving_follows_links_and_keeps_permissions() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = std::env::temp_dir().join(format!("fc-edit-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (real, link) = (dir.join("real.toml"), dir.join("config.toml"));
        fs::write(&real, "old").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&real, &link).unwrap();
        replace_file(&link, "new").unwrap();
        assert!(link.is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "new");
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2, "no leftovers");
        fs::remove_dir_all(&dir).unwrap();
    }
}
