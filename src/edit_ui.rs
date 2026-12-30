//! Edit mode: adding, renaming, reordering and deleting tabs, sections and
//! items. It only ever changes the config file.

use crate::config::{Item, ItemKind, Page};
use crate::edit::{self, Edit, Place, Saved};
use crate::ui::make_toast;
use adw::prelude::*;
use gtk4 as gtk;
use gtk4::gio;
use gtk4::glib;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

/// Widget name of the stack that holds the tabs.
pub const PAGE_STACK: &str = "page-stack";

/// Icons offered for tabs, all part of the standard GNOME icon theme.
const PAGE_ICONS: [&str; 20] = [
    "starred-symbolic",
    "package-x-generic-symbolic",
    "view-app-grid-symbolic",
    "applications-games-symbolic",
    "applications-graphics-symbolic",
    "applications-engineering-symbolic",
    "applications-science-symbolic",
    "applications-utilities-symbolic",
    "utilities-terminal-symbolic",
    "video-x-generic-symbolic",
    "audio-x-generic-symbolic",
    "camera-photo-symbolic",
    "x-office-document-symbolic",
    "web-browser-symbolic",
    "mail-unread-symbolic",
    "network-wireless-symbolic",
    "security-high-symbolic",
    "computer-symbolic",
    "preferences-system-symbolic",
    "user-home-symbolic",
];

type Rebuild = Rc<dyn Fn(Option<String>)>;

/// Shows a message with an Undo button for a change that was just saved.
pub fn add_undo_toast(
    toasts: &adw::ToastOverlay,
    message: &str,
    saved: Saved,
    after_undo: impl Fn() + 'static,
) {
    let toast = make_toast(message);
    toast.set_button_label(Some("Undo"));
    toast.set_timeout(10);
    // Older messages would offer to undo something that isn't the last change.
    toasts.dismiss_all();
    let toasts_weak = toasts.downgrade();
    toast.connect_button_clicked(move |_| {
        let result = match saved.undo() {
            Ok(()) => {
                after_undo();
                "Undone".to_string()
            }
            Err(err) => format!("Could not undo: {err:#}"),
        };
        if let Some(toasts) = toasts_weak.upgrade() {
            toasts.add_toast(make_toast(&result));
        }
    });
    toasts.add_toast(toast);
}

/// The scrolled area of the visible tab, with the tab's id.
fn page_scroller(root: &gtk::Widget) -> Option<(String, gtk::ScrolledWindow)> {
    fn find(widget: &gtk::Widget, wanted: &dyn Fn(&gtk::Widget) -> bool) -> Option<gtk::Widget> {
        if wanted(widget) {
            return Some(widget.clone());
        }
        let mut child = widget.first_child();
        while let Some(c) = child {
            if let Some(found) = find(&c, wanted) {
                return Some(found);
            }
            child = c.next_sibling();
        }
        None
    }
    let stack = find(root, &|w| w.widget_name() == PAGE_STACK)?
        .downcast::<gtk::Stack>()
        .ok()?;
    let scroller = find(&stack.visible_child()?, &|w| w.is::<gtk::ScrolledWindow>())?
        .downcast::<gtk::ScrolledWindow>()
        .ok()?;
    Some((stack.visible_child_name()?.to_string(), scroller))
}

pub fn scroll_position(root: &gtk::Widget) -> Option<(String, f64)> {
    page_scroller(root).map(|(page, scroller)| (page, scroller.vadjustment().value()))
}

pub fn restore_scroll(stack: &gtk::Stack, position: f64) {
    let Some((_, scroller)) = page_scroller(stack.upcast_ref()) else {
        return;
    };
    if position <= 0.0 {
        return;
    }
    // The new tab needs a few frames before its full height is known.
    let frames = Cell::new(0);
    scroller.add_tick_callback(move |scroller, _| {
        scroller.vadjustment().set_value(position);
        frames.set(frames.get() + 1);
        if frames.get() < 12 {
            glib::ControlFlow::Continue
        } else {
            glib::ControlFlow::Break
        }
    });
}

struct Shared {
    window: glib::WeakRef<adw::ApplicationWindow>,
    toasts: adw::ToastOverlay,
    source: Option<PathBuf>,
    /// The file as it was when these tabs were built.
    text: String,
    pages: Vec<Page>,
    rebuild: Rebuild,
}

#[derive(Clone)]
pub struct Editor(Rc<Shared>);

type MenuEntry = (&'static str, bool, Box<dyn Fn(Editor)>);

impl Editor {
    pub fn new(
        window: &adw::ApplicationWindow,
        toasts: &adw::ToastOverlay,
        source: Option<PathBuf>,
        text: String,
        pages: Vec<Page>,
        rebuild: Rebuild,
    ) -> Self {
        Self(Rc::new(Shared {
            window: window.downgrade(),
            toasts: toasts.clone(),
            source,
            text,
            pages,
            rebuild,
        }))
    }

    /// Saves an edit and shows the result. `show` picks the tab to go to.
    fn commit(&self, change: &Edit, message: &str, show: Option<String>) {
        let shared = &self.0;
        match edit::edit_config(shared.source.as_deref(), &shared.text, change) {
            Ok(saved) => {
                (shared.rebuild)(show);
                let rebuild = Rc::clone(&shared.rebuild);
                add_undo_toast(&shared.toasts, message, saved, move || rebuild(None));
            }
            Err(err) => {
                (shared.rebuild)(None);
                shared.toasts.dismiss_all();
                shared
                    .toasts
                    .add_toast(make_toast(&format!("Not changed: {err:#}")));
            }
        }
    }

    fn reorder(&self, place: Place, to: usize, name: &str) {
        self.commit(&Edit::Reorder { place, to }, &format!("Moved {name}"), None);
    }

    fn menu(&self, tooltip: &str, entries: Vec<MenuEntry>) -> gtk::MenuButton {
        let menu = gio::Menu::new();
        let actions = gio::SimpleActionGroup::new();
        for (i, (label, enabled, run)) in entries.into_iter().enumerate() {
            let action = gio::SimpleAction::new(&format!("a{i}"), None);
            action.set_enabled(enabled);
            let editor = self.clone();
            let run = Rc::new(run);
            action.connect_activate(move |_, _| {
                // Later, because an edit replaces the menu that is still closing.
                let editor = editor.clone();
                let run = Rc::clone(&run);
                glib::idle_add_local_once(move || run(editor));
            });
            actions.add_action(&action);
            menu.append(Some(label), Some(&format!("row.a{i}")));
        }
        let button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(tooltip)
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .menu_model(&menu)
            .build();
        button.insert_action_group("row", Some(&actions));
        button
    }

    pub fn page_menu(&self, p: usize) -> gtk::MenuButton {
        let pages = &self.0.pages;
        let title = pages[p].title.clone();
        let (up, down) = (title.clone(), title.clone());
        self.menu(
            &format!("Edit the tab {title}"),
            vec![
                ("Edit…", true, Box::new(move |e| e.edit_page(Some(p)))),
                (
                    "Move Up",
                    p > 0,
                    Box::new(move |e| e.reorder(Place::Page(p), p - 1, &up)),
                ),
                (
                    "Move Down",
                    p + 1 < pages.len(),
                    Box::new(move |e| e.reorder(Place::Page(p), p + 1, &down)),
                ),
                ("Add Section…", true, Box::new(move |e| e.edit_group(p, None))),
                (
                    "Delete…",
                    pages.len() > 1,
                    Box::new(move |e| e.delete_page(p)),
                ),
            ],
        )
    }

    pub fn add_page_button(&self) -> gtk::Button {
        let content = adw::ButtonContent::builder()
            .icon_name("list-add-symbolic")
            .label("Add Tab")
            .build();
        let button = gtk::Button::builder()
            .child(&content)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .css_classes(["flat"])
            .build();
        let editor = self.clone();
        button.connect_clicked(move |_| editor.edit_page(None));
        button
    }

    pub fn build_page(&self, p: usize) -> adw::PreferencesPage {
        let page = &self.0.pages[p];
        let view = adw::PreferencesPage::new();
        if let Some(desc) = &page.description {
            view.set_description(&glib::markup_escape_text(desc));
        }
        for g in 0..page.groups.len() {
            view.add(&self.build_group(p, g));
        }

        let add = adw::ButtonRow::builder()
            .title("Add Section")
            .start_icon_name("list-add-symbolic")
            .build();
        let editor = self.clone();
        add.connect_activated(move |_| editor.edit_group(p, None));
        let last = adw::PreferencesGroup::new();
        last.add(&add);
        view.add(&last);
        view
    }

    fn build_group(&self, p: usize, g: usize) -> adw::PreferencesGroup {
        let groups = &self.0.pages[p].groups;
        let group = &groups[g];
        let view = adw::PreferencesGroup::builder()
            .title(glib::markup_escape_text(&group.title))
            .build();
        let description = match &group.description {
            Some(text) => text.as_str(),
            None if group.items.is_empty() => "Empty. Use the search button to add apps.",
            None => "",
        };
        view.set_description(Some(&glib::markup_escape_text(description)));

        let (up, down) = (group.title.clone(), group.title.clone());
        view.set_header_suffix(Some(&self.menu(
            &format!("Edit the section {}", group.title),
            vec![
                ("Edit…", true, Box::new(move |e| e.edit_group(p, Some(g)))),
                (
                    "Move Up",
                    g > 0,
                    Box::new(move |e| e.reorder(Place::Group(p, g), g - 1, &up)),
                ),
                (
                    "Move Down",
                    g + 1 < groups.len(),
                    Box::new(move |e| e.reorder(Place::Group(p, g), g + 1, &down)),
                ),
                ("Delete…", true, Box::new(move |e| e.delete_group(p, g))),
            ],
        )));
        for i in 0..group.items.len() {
            view.add(&self.build_item(p, g, i));
        }
        view
    }

    fn build_item(&self, p: usize, g: usize, i: usize) -> adw::ActionRow {
        let items = &self.0.pages[p].groups[g].items;
        let item = &items[i];
        let row = adw::ActionRow::new();
        // Before the texts, or an "&" in them is taken for markup.
        row.set_use_markup(false);
        row.set_title(&item.title);
        row.set_subtitle(item.subtitle.as_deref().unwrap_or_default());
        let arrow = |icon: &str, tooltip: &str, to: Option<usize>| {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(format!("{tooltip} {}", item.title))
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .sensitive(to.is_some())
                .build();
            let editor = self.clone();
            let name = item.title.clone();
            button.connect_clicked(move |_| {
                if let Some(to) = to {
                    editor.reorder(Place::Item(p, g, i), to, &name);
                }
            });
            row.add_suffix(&button);
        };
        arrow("go-up-symbolic", "Move up", i.checked_sub(1));
        arrow(
            "go-down-symbolic",
            "Move down",
            Some(i + 1).filter(|&to| to < items.len()),
        );
        let elsewhere = self.0.pages.iter().map(|p| p.groups.len()).sum::<usize>() > 1;
        row.add_suffix(&self.menu(
            &format!("Edit {}", item.title),
            vec![
                ("Rename…", true, Box::new(move |e| e.edit_item(p, g, i))),
                (
                    "Move to…",
                    elsewhere,
                    Box::new(move |e| e.move_item(p, g, i)),
                ),
                ("Remove…", true, Box::new(move |e| e.delete_item(p, g, i))),
            ],
        ));
        row
    }

    // --- Dialogs ---

    fn ask(
        &self,
        dialog: adw::AlertDialog,
        confirm: (&str, adw::ResponseAppearance),
        then: impl FnOnce(&Editor) + 'static,
    ) {
        let Some(window) = self.0.window.upgrade() else {
            return;
        };
        dialog.add_responses(&[("cancel", "Cancel"), ("ok", confirm.0)]);
        dialog.set_response_appearance("ok", confirm.1);
        let destructive = confirm.1 == adw::ResponseAppearance::Destructive;
        dialog.set_default_response(Some(if destructive { "cancel" } else { "ok" }));
        dialog.set_close_response("cancel");
        let editor = self.clone();
        glib::spawn_future_local(async move {
            if dialog.choose_future(Some(&window)).await == "ok" {
                then(&editor);
            }
        });
    }

    /// A dialog with text fields, whose first field must not be empty.
    fn ask_texts(
        &self,
        heading: &str,
        confirm: &str,
        fields: &[(&str, &str)],
        extra: Option<&gtk::Widget>,
        then: impl FnOnce(&Editor, Vec<String>) + 'static,
    ) {
        let list = boxed_list();
        let rows: Vec<adw::EntryRow> = fields
            .iter()
            .map(|(title, text)| {
                let row = adw::EntryRow::builder()
                    .title(*title)
                    .text(*text)
                    .activates_default(true)
                    .build();
                list.append(&row);
                row
            })
            .collect();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.append(&list);
        if let Some(extra) = extra {
            content.append(extra);
        }
        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .extra_child(&content)
            .content_width(440)
            .build();
        let first = rows[0].clone();
        let required = {
            let dialog = dialog.downgrade();
            move |row: &adw::EntryRow| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.set_response_enabled("ok", !row.text().trim().is_empty());
                }
            }
        };
        let confirm = (confirm, adw::ResponseAppearance::Suggested);
        self.ask(dialog, confirm, move |editor| {
            let texts = rows.iter().map(|r| r.text().trim().to_string()).collect();
            then(editor, texts);
        });
        // After ask(), which creates the button this switches on and off.
        required(&first);
        first.connect_changed(required);
        glib::timeout_add_local_once(Duration::from_millis(50), move || {
            first.grab_focus();
        });
    }

    fn edit_page(&self, existing: Option<usize>) {
        let page = existing.map(|p| &self.0.pages[p]);
        let (icons, chosen) = icon_picker(page.map_or(PAGE_ICONS[0], |p| p.icon.as_str()));
        let icons = icons.upcast_ref::<gtk::Widget>();
        match (existing, page) {
            (Some(p), Some(page)) => {
                let description = page.description.as_deref().unwrap_or_default();
                self.ask_texts(
                    "Edit Tab",
                    "Save",
                    &[("Name", &page.title), ("Description", description)],
                    Some(icons),
                    move |editor, texts| {
                        let change = Edit::Describe {
                            place: Place::Page(p),
                            title: texts[0].clone(),
                            description: texts[1].clone(),
                            icon: Some(chosen.borrow().clone()),
                        };
                        editor.commit(&change, &format!("Saved {}", texts[0]), None);
                    },
                );
            }
            _ => self.ask_texts(
                "Add Tab",
                "Add",
                &[("Name", ""), ("First section", "Apps")],
                Some(icons),
                move |editor, texts| {
                    let title = texts[0].clone();
                    let first_group = match texts[1].as_str() {
                        "" => "Apps".to_string(),
                        name => name.to_string(),
                    };
                    let change = Edit::AddPage {
                        title: title.clone(),
                        icon: chosen.borrow().clone(),
                        first_group,
                    };
                    let id = edit::new_page_id(&editor.0.pages, &title);
                    editor.commit(&change, &format!("Added {title}"), Some(id));
                },
            ),
        }
    }

    fn edit_group(&self, p: usize, existing: Option<usize>) {
        let page_id = self.0.pages[p].id.clone();
        let group = existing.map(|g| &self.0.pages[p].groups[g]);
        let title = group.map_or("", |g| g.title.as_str());
        let description = group
            .and_then(|g| g.description.as_deref())
            .unwrap_or_default();
        let (heading, confirm) = match existing {
            Some(_) => ("Edit Section", "Save"),
            None => ("Add Section", "Add"),
        };
        self.ask_texts(
            heading,
            confirm,
            &[("Name", title), ("Description", description)],
            None,
            move |editor, texts| {
                let [title, description] = [texts[0].clone(), texts[1].clone()];
                let message = match existing {
                    Some(_) => format!("Saved {title}"),
                    None => format!("Added {title}"),
                };
                let change = match existing {
                    Some(g) => Edit::Describe {
                        place: Place::Group(p, g),
                        title,
                        description,
                        icon: None,
                    },
                    None => Edit::AddGroup {
                        page: p,
                        title,
                        description,
                    },
                };
                editor.commit(&change, &message, Some(page_id));
            },
        );
    }

    fn edit_item(&self, p: usize, g: usize, i: usize) {
        let item = &self.0.pages[p].groups[g].items[i];
        let description = item.subtitle.as_deref().unwrap_or_default();
        self.ask_texts(
            "Rename",
            "Save",
            &[("Name", &item.title), ("Description", description)],
            None,
            move |editor, texts| {
                let change = Edit::Describe {
                    place: Place::Item(p, g, i),
                    title: texts[0].clone(),
                    description: texts[1].clone(),
                    icon: None,
                };
                editor.commit(&change, &format!("Saved {}", texts[0]), None);
            },
        );
    }

    fn move_item(&self, p: usize, g: usize, i: usize) {
        let mut places = Vec::new();
        let mut names = Vec::new();
        for (tp, page) in self.0.pages.iter().enumerate() {
            for (tg, group) in page.groups.iter().enumerate() {
                if (tp, tg) != (p, g) {
                    places.push((tp, tg));
                    names.push(format!("{} › {}", page.title, group.title));
                }
            }
        }
        let name = self.0.pages[p].groups[g].items[i].title.clone();
        let strs: Vec<&str> = names.iter().map(String::as_str).collect();
        let choice = adw::ComboRow::builder()
            .title("Section")
            // Below the title, where long names fit.
            .use_subtitle(true)
            .model(&gtk::StringList::new(&strs))
            .build();
        // Start with a section of the same tab, if there is one.
        let start = places.iter().position(|(tp, _)| *tp == p).unwrap_or(0);
        choice.set_selected(start as u32);
        let list = boxed_list();
        list.append(&choice);
        let dialog = adw::AlertDialog::builder()
            .heading(format!("Move {name}"))
            .extra_child(&list)
            .content_width(440)
            .build();
        let confirm = ("Move", adw::ResponseAppearance::Suggested);
        self.ask(dialog, confirm, move |editor| {
            let picked = choice.selected() as usize;
            if let (Some(&to), Some(target)) = (places.get(picked), names.get(picked)) {
                let from = (p, g, i);
                let message = format!("Moved {name} to {target}");
                editor.commit(&Edit::MoveItem { from, to }, &message, None);
            }
        });
    }

    fn confirm_delete(&self, place: Place, heading: String, body: String, name: String) {
        let dialog = adw::AlertDialog::builder().heading(heading).body(body).build();
        let confirm = ("Remove", adw::ResponseAppearance::Destructive);
        self.ask(dialog, confirm, move |editor| {
            editor.commit(&Edit::Delete(place), &format!("Removed {name}"), None);
        });
    }

    fn delete_item(&self, p: usize, g: usize, i: usize) {
        let item = &self.0.pages[p].groups[g].items[i];
        let mut body = "This only removes it from the list. Nothing is uninstalled or switched off \
                        on this computer."
            .to_string();
        if has_script(item) {
            body.push_str("\n\nIts script is deleted from your config file too.");
        }
        let heading = format!("Remove {} From the List?", item.title);
        self.confirm_delete(Place::Item(p, g, i), heading, body, item.title.clone());
    }

    fn delete_group(&self, p: usize, g: usize) {
        let group = &self.0.pages[p].groups[g];
        let items: Vec<&Item> = group.items.iter().collect();
        let heading = format!("Remove the Section {}?", group.title);
        self.confirm_delete(
            Place::Group(p, g),
            heading,
            contents_warning("section", &items),
            group.title.clone(),
        );
    }

    fn delete_page(&self, p: usize) {
        let page = &self.0.pages[p];
        let items: Vec<&Item> = page.groups.iter().flat_map(|g| &g.items).collect();
        let heading = format!("Remove the Tab {}?", page.title);
        self.confirm_delete(
            Place::Page(p),
            heading,
            contents_warning("tab", &items),
            page.title.clone(),
        );
    }
}

fn has_script(item: &Item) -> bool {
    matches!(
        item.kind,
        ItemKind::Custom { .. } | ItemKind::Action { .. }
    )
}

fn contents_warning(what: &str, items: &[&Item]) -> String {
    let mut text = match items.len() {
        0 => format!("This {what} is empty."),
        1 => format!("The item in this {what} disappears from the list too."),
        n => format!("The {n} items in this {what} disappear from the list too."),
    };
    text.push_str(" Nothing is uninstalled or switched off on this computer.");
    match items.iter().filter(|i| has_script(i)).count() {
        0 => {}
        1 => text.push_str("\n\nOne of them has a script, which is deleted from your config file."),
        n => text.push_str(&format!(
            "\n\n{n} of them have scripts, which are deleted from your config file."
        )),
    }
    text
}

fn boxed_list() -> gtk::ListBox {
    gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build()
}

fn icon_picker(current: &str) -> (gtk::FlowBox, Rc<RefCell<String>>) {
    let chosen = Rc::new(RefCell::new(current.to_string()));
    let flow = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .min_children_per_line(7)
        .max_children_per_line(7)
        .homogeneous(true)
        .build();
    let mut icons: Vec<&str> = PAGE_ICONS.to_vec();
    if !icons.contains(&current) {
        icons.insert(0, current);
    }
    let mut first: Option<gtk::ToggleButton> = None;
    for icon in icons {
        let name = icon.trim_end_matches("-symbolic").replace('-', " ");
        let button = gtk::ToggleButton::builder()
            .icon_name(icon)
            .tooltip_text(&name)
            .active(icon == current)
            .css_classes(["flat"])
            .build();
        match &first {
            Some(first) => button.set_group(Some(first)),
            None => first = Some(button.clone()),
        }
        let chosen = Rc::clone(&chosen);
        let icon = icon.to_string();
        button.connect_toggled(move |button| {
            if button.is_active() {
                chosen.replace(icon.clone());
            }
        });
        flow.insert(&button, -1);
    }
    (flow, chosen)
}
