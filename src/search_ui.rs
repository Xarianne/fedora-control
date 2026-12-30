//! The "Search and Add" window.

use crate::config::{self, Item, Page};
use crate::edit::{self, Target};
use crate::plan::Request;
use crate::search::{self, Hit, Results, Source};
use crate::edit_ui::add_undo_toast;
use crate::ui::{make_toast, preview_and_run, report, Finished};
use adw::prelude::*;
use gtk4 as gtk;
use gtk4::gio;
use gtk4::glib;
use libadwaita as adw;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

/// How many results each list shows before "Show All".
const FIRST_RESULTS: usize = 4;
/// Showing many hundreds of rows would make the window hang.
const MAX_RESULTS: usize = 100;

pub enum Change {
    Installed,
    Added { page_id: String },
    Undone,
}

type OnChange = Rc<dyn Fn(Change)>;

#[derive(Clone)]
struct SearchWindow {
    parent: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    on_change: OnChange,
}

pub fn open(parent: &adw::ApplicationWindow, on_change: OnChange) {
    let dialog = adw::Dialog::builder()
        .title("Search and Add")
        .content_width(680)
        .content_height(640)
        .build();
    let toasts = adw::ToastOverlay::new();
    let ctx = SearchWindow {
        parent: parent.clone(),
        toasts: toasts.clone(),
        on_change,
    };

    let entry = gtk::SearchEntry::builder()
        .placeholder_text("Name or description, such as “photo editor”")
        .search_delay(400)
        .hexpand(true)
        .build();
    let clamp = adw::Clamp::builder()
        .maximum_size(560)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(12)
        .margin_end(12)
        .child(&entry)
        .build();

    let stack = gtk::Stack::new();
    let status = adw::StatusPage::builder()
        .icon_name("system-search-symbolic")
        .title("Find Software")
        .description("Search Fedora packages and Flatpak apps.")
        .build();
    stack.add_named(&status, Some("status"));
    let busy = adw::Spinner::builder()
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .width_request(48)
        .height_request(48)
        .build();
    stack.add_named(&busy, Some("busy"));

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.add_top_bar(&clamp);
    toolbar.set_content(Some(&stack));
    toasts.set_child(Some(&toolbar));
    dialog.set_child(Some(&toasts));

    // Only the latest search may show its results.
    let latest = Rc::new(Cell::new(0u32));
    entry.connect_search_changed(move |entry| {
        let query = entry.text().trim().to_string();
        let this = latest.get().wrapping_add(1);
        latest.set(this);
        if query.chars().count() < 2 {
            status.set_title("Find Software");
            status.set_description(Some("Search Fedora packages and Flatpak apps."));
            stack.set_visible_child_name("status");
            return;
        }
        stack.set_visible_child_name("busy");

        let latest = Rc::clone(&latest);
        let stack = stack.clone();
        let status = status.clone();
        let ctx = ctx.clone();
        glib::spawn_future_local(async move {
            let results = gio::spawn_blocking(move || search::search(&query)).await;
            if latest.get() != this {
                return;
            }
            let results = results.unwrap_or_else(|_| Results {
                dnf: Err("The search stopped unexpectedly.".to_string()),
                flatpak: Ok(Vec::new()),
            });
            if matches!((&results.dnf, &results.flatpak), (Ok(d), Ok(f)) if d.is_empty() && f.is_empty())
            {
                status.set_title("Nothing Found");
                status.set_description(Some("Try another or a shorter word."));
                stack.set_visible_child_name("status");
                return;
            }
            if let Some(old) = stack.child_by_name("results") {
                stack.remove(&old);
            }
            let page = adw::PreferencesPage::new();
            page.add(&results_group(&ctx, "Fedora Packages", results.dnf));
            page.add(&results_group(&ctx, "Flatpak Apps", results.flatpak));
            stack.add_named(&page, Some("results"));
            stack.set_visible_child_name("results");
        });
    });

    {
        // The search field keeps Escape for itself otherwise.
        let dialog = dialog.downgrade();
        entry.connect_stop_search(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        });
    }
    dialog.set_focus(Some(&entry));
    dialog.present(Some(parent));
}

fn results_group(
    ctx: &SearchWindow,
    title: &str,
    hits: Result<Vec<Hit>, String>,
) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title(title).build();
    let hits = match hits {
        Ok(hits) => hits,
        Err(message) => {
            let text = format!("This search did not work: {message}");
            group.set_description(Some(&glib::markup_escape_text(&text)));
            return group;
        }
    };
    if hits.is_empty() {
        group.set_description(Some("Nothing found"));
        return group;
    }
    for hit in hits.iter().take(FIRST_RESULTS) {
        group.add(&result_row(ctx, hit));
    }
    if hits.len() > FIRST_RESULTS {
        let title = if hits.len() > MAX_RESULTS {
            group.set_description(Some(&format!(
                "{} found. Add another word to narrow it down.",
                hits.len()
            )));
            format!("Show First {MAX_RESULTS}")
        } else {
            format!("Show All {}", hits.len())
        };
        let more = adw::ButtonRow::builder().title(title).build();
        group.add(&more);
        let ctx = ctx.clone();
        let group_weak = group.downgrade();
        more.connect_activated(move |more| {
            if let Some(group) = group_weak.upgrade() {
                group.remove(more);
                for hit in hits.iter().take(MAX_RESULTS).skip(FIRST_RESULTS) {
                    group.add(&result_row(&ctx, hit));
                }
            }
        });
    }
    group
}

fn result_row(ctx: &SearchWindow, hit: &Hit) -> adw::ActionRow {
    let details = match &hit.source {
        Source::Dnf { .. } => format!("From {}", hit.origin),
        Source::Flatpak { app_id, .. } => format!("{app_id} from {}", hit.origin),
    };
    let subtitle = if hit.description.is_empty() {
        details
    } else {
        format!("{}\n{details}", hit.description)
    };
    let row = adw::ActionRow::new();
    // Before the texts, or an "&" in them is taken for markup.
    row.set_use_markup(false);
    row.set_title(&hit.name);
    row.set_subtitle(&subtitle);

    let spinner = adw::Spinner::builder()
        .valign(gtk::Align::Center)
        .visible(false)
        .build();
    let installed = gtk::Label::builder()
        .label("Installed")
        .css_classes(["dim-label"])
        .visible(hit.installed)
        .build();
    let install = gtk::Button::builder()
        .label("Install")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .visible(!hit.installed)
        .build();
    let add = gtk::Button::builder()
        .label("Add to…")
        .tooltip_text("Add to one of your tabs, without installing")
        .valign(gtk::Align::Center)
        .css_classes(["suggested-action"])
        .build();
    row.add_suffix(&spinner);
    row.add_suffix(&installed);
    row.add_suffix(&add);
    row.add_suffix(&install);

    {
        let ctx = ctx.clone();
        let item = hit.to_item();
        install.connect_clicked(move |button| {
            button.set_sensitive(false);
            spinner.set_visible(true);
            let button = button.clone();
            let spinner = spinner.clone();
            let installed = installed.clone();
            let ctx = ctx.clone();
            let item = item.clone();
            glib::spawn_future_local(async move {
                let title = item.title.clone();
                let request = Request::Toggle(item, true);
                let finished = preview_and_run(&ctx.parent, &ctx.toasts, request).await;
                spinner.set_visible(false);
                button.set_sensitive(true);
                if matches!(&finished, Finished::Ran(res) if res.success) {
                    button.set_visible(false);
                    installed.set_visible(true);
                    (ctx.on_change)(Change::Installed);
                }
                report(
                    &ctx.parent,
                    &ctx.toasts,
                    &title,
                    &format!("Installed {title}"),
                    finished,
                );
            });
        });
    }

    let ctx = ctx.clone();
    let item = hit.to_item();
    add.connect_clicked(move |button| {
        let ctx = ctx.clone();
        let item = item.clone();
        let button = button.clone();
        glib::spawn_future_local(async move {
            add_to(&ctx, item).await;
            // Rebuilding the tabs takes the focus, and with it the Escape key.
            // Take it back once the closing animation has finished.
            glib::timeout_future(Duration::from_millis(400)).await;
            button.grab_focus();
        });
    });
    row
}

/// Asks for a tab, section and name, then saves the item there.
async fn add_to(ctx: &SearchWindow, mut item: Item) {
    let loaded = match config::load_config() {
        Ok(loaded) => loaded,
        Err(err) => {
            ctx.toasts
                .add_toast(make_toast(&format!("Could not read your config: {err:#}")));
            return;
        }
    };
    let pages: Rc<Vec<Page>> = Rc::new(
        loaded
            .config
            .pages
            .into_iter()
            .filter(|p| !p.groups.is_empty())
            .collect(),
    );
    if pages.is_empty() {
        ctx.toasts
            .add_toast(make_toast("Your config has no section to add this to"));
        return;
    }

    let already: Vec<String> = pages
        .iter()
        .flat_map(|p| p.groups.iter().map(move |g| (p, g)))
        .filter(|(_, g)| g.items.iter().any(|i| edit::same_software(&i.kind, &item.kind)))
        .map(|(p, g)| format!("{} › {}", p.title, g.title))
        .collect();
    let mut body = "This adds a switch to the tab. It doesn't install anything.".to_string();
    if !already.is_empty() {
        body.push_str(&format!("\n\nAlready in {}.", already.join(", ")));
    }

    let names = |titles: Vec<&str>| gtk::StringList::new(&titles);
    let tab = adw::ComboRow::builder()
        .title("Tab")
        .model(&names(pages.iter().map(|p| p.title.as_str()).collect()))
        .build();
    let section = adw::ComboRow::builder().title("Section").build();
    let fill_sections = {
        let pages = Rc::clone(&pages);
        let section = section.clone();
        move |tab: &adw::ComboRow| {
            if let Some(page) = pages.get(tab.selected() as usize) {
                let titles = page.groups.iter().map(|g| g.title.as_str()).collect();
                section.set_model(Some(&names(titles)));
                section.set_selected(0);
            }
        }
    };
    let start = pages
        .iter()
        .enumerate()
        .max_by_key(|(i, p)| (similar_items(p, &item), std::cmp::Reverse(*i)))
        .map_or(0, |(i, _)| i);
    tab.set_selected(start as u32);
    fill_sections(&tab);
    tab.connect_selected_notify(fill_sections);

    let name = adw::EntryRow::builder().title("Name").text(&item.title).build();
    let description = adw::EntryRow::builder()
        .title("Description")
        .text(item.subtitle.as_deref().unwrap_or_default())
        .build();
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    list.append(&tab);
    list.append(&section);
    list.append(&name);
    list.append(&description);

    let dialog = adw::AlertDialog::builder()
        .heading(format!("Add {}", item.title))
        .body(body)
        .extra_child(&list)
        .build();
    dialog.set_content_width(460);
    dialog.add_responses(&[("cancel", "Cancel"), ("add", "Add")]);
    dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("add"));
    dialog.set_close_response("cancel");
    {
        let dialog = dialog.downgrade();
        name.connect_changed(move |name| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.set_response_enabled("add", !name.text().trim().is_empty());
            }
        });
    }
    if dialog.choose_future(Some(&ctx.parent)).await != "add" {
        return;
    }

    let Some((page, group_index)) = pages
        .get(tab.selected() as usize)
        .map(|p| (p, section.selected() as usize))
    else {
        return;
    };
    let Some(group) = page.groups.get(group_index) else {
        return;
    };
    item.title = name.text().trim().to_string();
    item.subtitle = Some(description.text().trim().to_string()).filter(|d| !d.is_empty());
    let target = Target {
        page_id: page.id.clone(),
        group_index,
        group_title: group.title.clone(),
    };
    match edit::add_to_config(loaded.source_path.as_deref(), &target, &item) {
        Ok(saved) => {
            (ctx.on_change)(Change::Added {
                page_id: page.id.clone(),
            });
            let message = format!("Added {} to {} › {}", item.title, page.title, group.title);
            let on_change = Rc::clone(&ctx.on_change);
            add_undo_toast(&ctx.toasts, &message, saved, move || {
                on_change(Change::Undone)
            });
        }
        Err(err) => ctx
            .toasts
            .add_toast(make_toast(&format!("Not added: {err:#}"))),
    }
}

/// How many items of the same kind a tab has, to suggest a fitting one.
fn similar_items(page: &Page, item: &Item) -> usize {
    page.groups
        .iter()
        .flat_map(|g| &g.items)
        .filter(|i| std::mem::discriminant(&i.kind) == std::mem::discriminant(&item.kind))
        .count()
}
