//! Changes the user's config file, keeping comments and layout.
//!
//! Tabs, sections and items are moved and deleted as blocks of the original
//! text, together with the comment directly above them. Every result is parsed
//! again and compared with what the change should have produced; anything else
//! is refused, so an unusual file can't be damaged.

use crate::config::{self, Config, Item, ItemKind, Scope};
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::fs;
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use toml_edit::{value, Array, ArrayOfTables, Document, DocumentMut, Item as TomlItem, Table};

/// The section an item should go to, as it was when the user picked it.
#[derive(Debug, Clone)]
pub struct Target {
    pub page_id: String,
    pub group_index: usize,
    pub group_title: String,
}

/// A saved change, kept so it can be undone.
#[derive(Debug, Clone)]
pub struct Saved {
    path: PathBuf,
    old: String,
    new: String,
}

impl Saved {
    /// Puts the previous contents back, unless the file changed since.
    pub fn undo(&self) -> Result<()> {
        ensure!(
            fs::read_to_string(&self.path)? == self.new,
            "The config file has changed since"
        );
        replace_file(&self.path, &self.old)
    }
}

/// Saves a change in the user's own config, creating that file from the
/// currently used config if there is none yet.
fn save(source: Option<&Path>, change: impl FnOnce(&str) -> Result<String>) -> Result<Saved> {
    let path = config::ensure_user_config(source)?;
    let old = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    let new = change(&old)?;
    replace_file(&path, &new).with_context(|| format!("Failed to save {}", path.display()))?;
    Ok(Saved { path, old, new })
}

pub fn add_to_config(source: Option<&Path>, target: &Target, item: &Item) -> Result<Saved> {
    save(source, |text| add_item(text, target, item))
}

/// Applies `edit` to the config the user was looking at (`shown`).
pub fn edit_config(source: Option<&Path>, shown: &str, edit: &Edit) -> Result<Saved> {
    save(source, |text| {
        ensure!(
            text == shown,
            "The config file was changed by something else. It has been reloaded"
        );
        apply(text, edit)
    })
}

/// Where a tab, section or item is, counting from zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Page(usize),
    Group(usize, usize),
    Item(usize, usize, usize),
}

#[derive(Debug, Clone)]
pub enum Edit {
    /// Changes the texts. An empty description removes it.
    Describe {
        place: Place,
        title: String,
        description: String,
        /// Tabs only
        icon: Option<String>,
    },
    /// Moves something to another position among its neighbours.
    Reorder { place: Place, to: usize },
    /// Moves an item to the end of another section.
    MoveItem {
        from: (usize, usize, usize),
        to: (usize, usize),
    },
    Delete(Place),
    AddPage {
        title: String,
        icon: String,
        first_group: String,
    },
    AddGroup {
        page: usize,
        title: String,
        description: String,
    },
}

fn unusual() -> anyhow::Error {
    anyhow!("This part of the config file is written in a style the app can't edit safely")
}

type Values = Vec<toml::Value>;

fn list<'a>(parent: &'a mut toml::Value, key: &str) -> Result<&'a mut Values> {
    parent
        .as_table_mut()
        .ok_or_else(unusual)?
        .entry(key)
        .or_insert_with(|| toml::Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(unusual)
}

/// The list that contains `place`, and the position in it.
fn siblings(root: &mut toml::Value, place: Place) -> Result<(&mut Values, usize)> {
    let gone = || anyhow!("That is no longer in the config file");
    let pages = list(root, "pages")?;
    let (found, index) = match place {
        Place::Page(p) => (pages, p),
        Place::Group(p, g) => (list(pages.get_mut(p).ok_or_else(gone)?, "groups")?, g),
        Place::Item(p, g, i) => {
            let groups = list(pages.get_mut(p).ok_or_else(gone)?, "groups")?;
            (list(groups.get_mut(g).ok_or_else(gone)?, "items")?, i)
        }
    };
    ensure!(index < found.len(), gone());
    Ok((found, index))
}

/// An empty list and a missing one mean the same.
fn drop_empty_lists(value: &mut toml::Value) {
    if let Some(table) = value.as_table_mut() {
        for key in ["pages", "groups", "items"] {
            match table.get_mut(key).and_then(toml::Value::as_array_mut) {
                Some(list) if list.is_empty() => {
                    table.remove(key);
                }
                Some(list) => list.iter_mut().for_each(drop_empty_lists),
                None => {}
            }
        }
    }
}

fn table_value(pairs: &[(&str, &str)]) -> toml::Value {
    toml::Value::Table(
        pairs
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| (k.to_string(), toml::Value::String(v.to_string())))
            .collect(),
    )
}

fn block_text(header: &str, pairs: &[(&str, &str)]) -> String {
    let mut text = format!("[[{header}]]\n");
    for (key, v) in pairs.iter().filter(|(_, v)| !v.is_empty()) {
        text.push_str(&format!("{key} = {}\n", toml_edit::Value::from(*v)));
    }
    text
}

fn apply(text: &str, edit: &Edit) -> Result<String> {
    let mut expected: toml::Value =
        toml::from_str(text).context("The config file has a mistake in it")?;
    let text = if text.is_empty() || text.ends_with('\n') {
        text.to_string()
    } else {
        format!("{text}\n")
    };

    let new = match edit {
        Edit::Describe {
            place,
            title,
            description,
            icon,
        } => {
            let key = match place {
                Place::Item(..) => "subtitle",
                _ => "description",
            };
            let (neighbours, index) = siblings(&mut expected, *place)?;
            let entry = neighbours[index].as_table_mut().ok_or_else(unusual)?;
            entry.insert("title".into(), title.clone().into());
            if description.is_empty() {
                entry.remove(key);
            } else {
                entry.insert(key.into(), description.clone().into());
            }
            if let Some(icon) = icon {
                entry.insert("icon".into(), icon.clone().into());
            }

            let mut doc: DocumentMut = text.parse()?;
            let table = table_at(&mut doc, *place).ok_or_else(unusual)?;
            set_text(table, "title", title);
            if description.is_empty() {
                table.remove(key);
            } else {
                set_text(table, key, description);
            }
            if let Some(icon) = icon {
                set_text(table, "icon", icon);
            }
            doc.to_string()
        }
        Edit::Reorder { place, to } => {
            let (neighbours, from) = siblings(&mut expected, *place)?;
            ensure!(*to < neighbours.len(), unusual());
            let moved = neighbours.remove(from);
            neighbours.insert(*to, moved);

            let blocks = sibling_blocks(&text, *place)?;
            ensure!(from < blocks.len() && *to < blocks.len(), unusual());
            let mut order: Vec<usize> = (0..blocks.len()).collect();
            let moved = order.remove(from);
            order.insert(*to, moved);
            // Swap the blocks and leave whatever is between them in place.
            let mut out = text[..blocks[0].start].to_string();
            for (slot, &block) in order.iter().enumerate() {
                out.push_str(&text[blocks[block].clone()]);
                let gap_end = blocks.get(slot + 1).map_or(text.len(), |b| b.start);
                out.push_str(&text[blocks[slot].end..gap_end]);
            }
            out
        }
        Edit::MoveItem { from, to } => {
            let place = Place::Item(from.0, from.1, from.2);
            ensure!((from.0, from.1) != *to, "It is already in that section");
            let (neighbours, index) = siblings(&mut expected, place)?;
            let moved = neighbours.remove(index);
            let (groups, group) = siblings(&mut expected, Place::Group(to.0, to.1))?;
            list(&mut groups[group], "items")?.push(moved);

            let text = without_empty_items(&text, *to)?;
            let block = block_at(&text, place)?;
            let target = block_at(&text, Place::Group(to.0, to.1))?;
            let moved = text[block.clone()].to_string();
            if target.end <= block.start {
                insert_block(&remove_block(&text, block), target.end, &moved)
            } else {
                remove_block(&insert_block(&text, target.end, &moved), block)
            }
        }
        Edit::Delete(place) => {
            let (neighbours, index) = siblings(&mut expected, *place)?;
            neighbours.remove(index);
            remove_block(&text, block_at(&text, *place)?)
        }
        Edit::AddPage {
            title,
            icon,
            first_group,
        } => {
            let pages = list(&mut expected, "pages")?;
            let id = free_page_id(title, |id| {
                pages.iter().any(|p| p.get("id").and_then(|v| v.as_str()) == Some(id))
            });
            let page = [("id", id.as_str()), ("title", title), ("icon", icon)];
            let group = [("title", first_group.as_str())];
            let end = match pages.len() {
                0 => text.len(),
                n => block_at(&text, Place::Page(n - 1))?.end,
            };
            let mut value = table_value(&page);
            list(&mut value, "groups")?.push(table_value(&group));
            pages.push(value);
            let block = format!(
                "{}\n{}",
                block_text("pages", &page),
                block_text("pages.groups", &group)
            );
            insert_block(&text, end, &block)
        }
        Edit::AddGroup {
            page,
            title,
            description,
        } => {
            let pairs = [("title", title.as_str()), ("description", description)];
            let (pages, index) = siblings(&mut expected, Place::Page(*page))?;
            list(&mut pages[index], "groups")?.push(table_value(&pairs));
            let end = block_at(&text, Place::Page(*page))?.end;
            insert_block(&text, end, &block_text("pages.groups", &pairs))
        }
    };

    let mut after: toml::Value =
        toml::from_str(&new).context("The change would break the config file")?;
    toml::from_str::<Config>(&new).context("The change would break the config file")?;
    drop_empty_lists(&mut after);
    drop_empty_lists(&mut expected);
    ensure!(after == expected, unusual());
    Ok(new)
}

/// The id a new tab with this title will get.
pub fn new_page_id(pages: &[config::Page], title: &str) -> String {
    free_page_id(title, |id| pages.iter().any(|p| p.id == id))
}

fn free_page_id(title: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut slug = String::new();
    for c in title.to_lowercase().chars() {
        if c.is_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = match slug.trim_end_matches('-') {
        "" => "tab",
        s => s,
    };
    let mut id = slug.to_string();
    let mut n = 2;
    while taken(&id) {
        id = format!("{slug}-{n}");
        n += 1;
    }
    id
}

fn table_at(doc: &mut DocumentMut, place: Place) -> Option<&mut Table> {
    fn child<'a>(table: &'a mut Table, key: &str, index: usize) -> Option<&'a mut Table> {
        table.get_mut(key)?.as_array_of_tables_mut()?.get_mut(index)
    }
    let root = doc.as_table_mut();
    match place {
        Place::Page(p) => child(root, "pages", p),
        Place::Group(p, g) => child(child(root, "pages", p)?, "groups", g),
        Place::Item(p, g, i) => {
            child(child(child(root, "pages", p)?, "groups", g)?, "items", i)
        }
    }
}

/// Sets a text while keeping a comment that follows it on the same line.
fn set_text(table: &mut Table, key: &str, text: &str) {
    match table.get_mut(key).and_then(TomlItem::as_value_mut) {
        Some(old) if old.as_str() == Some(text) => {}
        Some(old) => {
            let decor = old.decor().clone();
            *old = text.into();
            *old.decor_mut() = decor;
        }
        None => table[key] = value(text),
    }
}

/// `items = []` can't be followed by `[[pages.groups.items]]`.
fn without_empty_items(text: &str, (page, group): (usize, usize)) -> Result<String> {
    let mut doc: DocumentMut = text.parse()?;
    let table = table_at(&mut doc, Place::Group(page, group)).ok_or_else(unusual)?;
    let empty = table
        .get("items")
        .and_then(TomlItem::as_array)
        .is_some_and(Array::is_empty);
    if !empty {
        return Ok(text.to_string());
    }
    table.remove("items");
    Ok(doc.to_string())
}

fn block_at(text: &str, place: Place) -> Result<Range<usize>> {
    let index = match place {
        Place::Page(i) | Place::Group(_, i) | Place::Item(_, _, i) => i,
    };
    sibling_blocks(text, place)?
        .get(index)
        .cloned()
        .ok_or_else(unusual)
}

/// The blocks of text for `place` and everything next to it on the same level.
fn sibling_blocks(text: &str, place: Place) -> Result<Vec<Range<usize>>> {
    fn children<'a>(table: &'a Table, key: &str) -> Vec<&'a Table> {
        table
            .get(key)
            .and_then(TomlItem::as_array_of_tables)
            .map(|tables| tables.iter().collect())
            .unwrap_or_default()
    }
    let doc = Document::parse(text)?;
    let level = |tables: &[&Table], end: usize| -> Result<Vec<Range<usize>>> {
        let headers = tables
            .iter()
            .map(|t| {
                t.span()
                    .map(|s| line_start(text, s.start))
                    .filter(|&s| text[s..].trim_start().starts_with("[["))
            })
            .collect::<Option<Vec<usize>>>()
            .ok_or_else(unusual)?;
        ensure!(headers.is_sorted(), unusual());
        Ok(blocks(text, &headers, end))
    };

    let pages = children(doc.as_table(), "pages");
    let page_blocks = level(&pages, text.len())?;
    let (p, g) = match place {
        Place::Page(_) => return Ok(page_blocks),
        Place::Group(p, _) => (p, None),
        Place::Item(p, g, _) => (p, Some(g)),
    };
    let groups = children(pages.get(p).ok_or_else(unusual)?, "groups");
    let group_blocks = level(&groups, page_blocks[p].end)?;
    let Some(g) = g else {
        return Ok(group_blocks);
    };
    let items = children(groups.get(g).ok_or_else(unusual)?, "items");
    level(&items, group_blocks[g].end)
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |n| n + 1)
}

/// A block runs from the comment directly above its header to its last setting
/// and any comment directly below that. Text set apart by blank lines, such as
/// a note between two sections, belongs to no block and stays where it is.
fn blocks(text: &str, headers: &[usize], end: usize) -> Vec<Range<usize>> {
    let starts: Vec<usize> = headers
        .iter()
        .map(|&header| {
            let mut start = header;
            while start > 0 {
                let previous = line_start(text, start - 1);
                if !text[previous..start].trim_start().starts_with('#') {
                    break;
                }
                start = previous;
            }
            start
        })
        .collect();
    starts
        .iter()
        .enumerate()
        .map(|(i, &start)| {
            let limit = starts.get(i + 1).copied().unwrap_or(end);
            let mut position = headers[i];
            let mut stop = position;
            let mut directly_below = true;
            for line in text[headers[i]..limit].split_inclusive('\n') {
                position += line.len();
                let content = line.trim();
                if content.is_empty() {
                    directly_below = false;
                } else if !content.starts_with('#') {
                    directly_below = true;
                }
                if directly_below {
                    stop = position;
                }
            }
            start..stop
        })
        .collect()
}

fn insert_block(text: &str, at: usize, block: &str) -> String {
    let gap = if at == 0 { "" } else { "\n" };
    format!("{}{gap}{block}{}", &text[..at], &text[at..])
}

/// Removes a block and the blank lines that would otherwise pile up.
fn remove_block(text: &str, block: Range<usize>) -> String {
    let before = &text[..block.start];
    let mut after = &text[block.end..];
    if before.is_empty() || before.ends_with("\n\n") {
        after = after.trim_start_matches('\n');
    }
    if after.is_empty() {
        return format!("{}\n", before.trim_end_matches('\n'));
    }
    format!("{before}{after}")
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

    /// Lines that hold a comment, sorted, to check that none get lost.
    fn comments(text: &str) -> Vec<&str> {
        let mut found: Vec<&str> = text
            .lines()
            .filter(|l| l.trim_start().starts_with('#'))
            .collect();
        found.sort_unstable();
        found
    }

    fn sorted_lines(text: &str) -> Vec<&str> {
        let mut found: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        found.sort_unstable();
        found
    }

    /// Tries every possible edit. `apply` itself checks the meaning; this
    /// checks that the text around it survives.
    fn try_everything(text: &str) {
        let config: Config = toml::from_str(text).unwrap();
        let mut places = Vec::new();
        for (p, page) in config.pages.iter().enumerate() {
            places.push((Place::Page(p), p, config.pages.len()));
            for (g, group) in page.groups.iter().enumerate() {
                places.push((Place::Group(p, g), g, page.groups.len()));
                for i in 0..group.items.len() {
                    places.push((Place::Item(p, g, i), i, group.items.len()));
                }
            }
        }
        let check = |&(place, index, count): &(Place, usize, usize)| {
            let run = |edit: Edit| match apply(text, &edit) {
                Ok(new) => new,
                Err(e) => panic!("{edit:?}: {e:#}"),
            };
            for to in [0, count - 1, (index + 1) % count] {
                let new = run(Edit::Reorder { place, to });
                assert_eq!(sorted_lines(text), sorted_lines(&new), "{place:?}");
                if to != index {
                    let back = apply(&new, &Edit::Reorder { place: at(place, to), to: index });
                    assert_eq!(back.unwrap(), text, "moving back restores the file");
                }
            }
            let renamed = run(Edit::Describe {
                place,
                title: "New \"name\" & ü".into(),
                description: "Text".into(),
                icon: None,
            });
            assert_eq!(comments(text), comments(&renamed));
            run(Edit::Describe {
                place,
                title: "x".into(),
                description: String::new(),
                icon: None,
            });

            let deleted = run(Edit::Delete(place));
            let block = block_at(text, place).unwrap();
            let mut expected = sorted_lines(&deleted);
            expected.extend(sorted_lines(&text[block]));
            expected.sort_unstable();
            assert_eq!(expected, sorted_lines(text), "only its own block goes");

            match place {
                Place::Item(p, g, i) => {
                    for (tp, page) in config.pages.iter().enumerate() {
                        for tg in (0..page.groups.len()).filter(|&tg| (tp, tg) != (p, g)) {
                            let new = run(Edit::MoveItem { from: (p, g, i), to: (tp, tg) });
                            assert_eq!(comments(text), comments(&new));
                        }
                    }
                }
                Place::Page(page) => {
                    let new = run(Edit::AddGroup {
                        page,
                        title: "Fresh".into(),
                        description: String::new(),
                    });
                    assert_eq!(comments(text), comments(&new));
                }
                Place::Group(..) => {}
            }
        };
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        std::thread::scope(|s| {
            for part in places.chunks(places.len().div_ceil(threads)) {
                s.spawn(move || part.iter().for_each(check));
            }
        });
        let new = apply(text, &add_page("Sources")).unwrap();
        assert_eq!(comments(text), comments(&new));
    }

    fn at(place: Place, index: usize) -> Place {
        match place {
            Place::Page(_) => Place::Page(index),
            Place::Group(p, _) => Place::Group(p, index),
            Place::Item(p, g, _) => Place::Item(p, g, index),
        }
    }

    fn add_page(title: &str) -> Edit {
        Edit::AddPage {
            title: title.into(),
            icon: "starred-symbolic".into(),
            first_group: "Apps".into(),
        }
    }

    #[test]
    fn every_edit_works_on_real_configs() {
        try_everything(config::DEFAULT_CONFIG_TOML);
        if let Ok(path) = std::env::var("FEDORA_CONTROL_TEST_CONFIG") {
            try_everything(&fs::read_to_string(path).unwrap());
        }
    }

    const NOTES: &str = r#"# File header

title = "T"

# About A
[[pages]]
id = "a"
title = "A" # inline
[[pages.groups]]
title = "G"
[[pages.groups.items]]
id = "1"
title = "One"
kind = "custom"
check = "true"
enable = """
# not a comment
[[pages]]
"""
# disabled = "x"

# A loose note

# About B
[[pages]]
id = "b"
title = "B"
[[pages.groups]]
title = "H"
items = []"#;

    #[test]
    fn comments_travel_with_their_block() {
        let new = apply(NOTES, &Edit::Reorder { place: Place::Page(1), to: 0 }).unwrap();
        assert!(new.starts_with("# File header\n\ntitle = \"T\"\n\n# About B\n[[pages]]"));
        assert!(new.contains("# disabled = \"x\""));

        let new = apply(NOTES, &Edit::Delete(Place::Page(0))).unwrap();
        assert!(!new.contains("About A") && !new.contains("not a comment"));
        assert!(new.contains("# File header") && new.contains("# A loose note"));

        let edit = Edit::MoveItem { from: (0, 0, 0), to: (1, 0) };
        let new = apply(NOTES, &edit).unwrap();
        assert!(new.find("# About B").unwrap() < new.find("# not a comment").unwrap());

        let edit = Edit::Describe {
            place: Place::Page(0),
            title: "Z".into(),
            description: String::new(),
            icon: None,
        };
        assert!(apply(NOTES, &edit).unwrap().contains("title = \"Z\" # inline"));
    }

    #[test]
    fn tabs_can_start_from_nothing_and_get_free_ids() {
        let one = apply("", &add_page("My Apps!")).unwrap();
        let two = apply(&one, &add_page("My Apps!")).unwrap();
        let config: Config = toml::from_str(&two).unwrap();
        assert_eq!(config.pages[0].id, "my-apps");
        assert_eq!(config.pages[1].id, "my-apps-2");
        assert_eq!(config.pages[1].groups[0].title, "Apps");
    }

    #[test]
    fn unusual_files_are_refused_not_damaged() {
        let inline = "pages = [{ id = \"a\", title = \"A\" }, { id = \"b\", title = \"B\" }]\n";
        assert!(apply(inline, &Edit::Delete(Place::Page(0))).is_err());
        assert!(apply(inline, &add_page("C")).is_err());
        assert!(apply(NOTES, &Edit::Delete(Place::Page(9))).is_err());
        assert!(apply("not toml", &add_page("C")).is_err());
    }
}
