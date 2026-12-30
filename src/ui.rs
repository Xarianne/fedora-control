use crate::config::{self, Config, Group, Item, ItemKind, LoadedConfig, Page};
use crate::edit_ui::{self, Editor};
use crate::plan::{self, Outcome, Plan, Request};
use crate::runner::{self, CommandResult};
use crate::search_ui::{self, Change};
use adw::prelude::*;
use gtk4 as gtk;
use gtk4::gio;
use gtk4::glib;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

#[derive(Clone)]
struct ToggleRowHandle {
    item: Item,
    row: adw::SwitchRow,
    spinner: adw::Spinner,
    syncing: Rc<Cell<bool>>,
    /// A change is being previewed, confirmed or applied.
    busy: Rc<Cell<bool>>,
    group_sync: Option<Rc<dyn Fn()>>,
}

pub struct WindowState {
    source_path: Option<PathBuf>,
    /// The tab on screen, so rebuilding the window can return to it.
    current_page: Option<String>,
    editing: bool,
    handles: Vec<ToggleRowHandle>,
    group_syncs: Vec<Rc<dyn Fn()>>,
}

pub fn make_toast(title: &str) -> adw::Toast {
    let toast = adw::Toast::new(title);
    toast.set_use_markup(false);
    toast
}

pub fn build_window(app: &adw::Application) -> adw::ApplicationWindow {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Fedora Control")
        .default_width(920)
        .default_height(660)
        .build();

    let toast_overlay = adw::ToastOverlay::new();
    window.set_content(Some(&toast_overlay));

    let state = Rc::new(RefCell::new(WindowState {
        source_path: None,
        current_page: None,
        editing: false,
        handles: Vec::new(),
        group_syncs: Vec::new(),
    }));

    register_window_actions(&window, &toast_overlay, &state);
    populate_window(&window, &toast_overlay, &state);

    window
}

fn register_window_actions(
    window: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    state: &Rc<RefCell<WindowState>>,
) {
    // Refresh live state of all toggles
    {
        let state = Rc::clone(state);
        let toast_overlay = toast_overlay.clone();
        let action = gio::SimpleAction::new("refresh", None);
        action.connect_activate(move |_, _| {
            let (handles, group_syncs) = {
                let st = state.borrow();
                (st.handles.clone(), st.group_syncs.clone())
            };
            refresh_all_toggles(handles, group_syncs, Some(toast_overlay.clone()));
        });
        window.add_action(&action);
    }

    // Search for software to install or add to a tab
    {
        let window_weak = window.downgrade();
        let main_overlay = toast_overlay.clone();
        let state = Rc::clone(state);
        let action = gio::SimpleAction::new("search", None);
        action.connect_activate(move |_, _| {
            let Some(win) = window_weak.upgrade() else {
                return;
            };
            let on_change = {
                let win = win.clone();
                let main_overlay = main_overlay.clone();
                let state = Rc::clone(&state);
                move |change| match change {
                    Change::Installed => {
                        let (handles, group_syncs) = {
                            let st = state.borrow();
                            (st.handles.clone(), st.group_syncs.clone())
                        };
                        refresh_all_toggles(handles, group_syncs, None);
                    }
                    Change::Undone => populate_window(&win, &main_overlay, &state),
                    Change::Added { page_id } => {
                        state.borrow_mut().current_page = Some(page_id);
                        populate_window(&win, &main_overlay, &state);
                    }
                }
            };
            search_ui::open(&win, Rc::new(on_change));
        });
        window.add_action(&action);
        if let Some(app) = window.application() {
            app.set_accels_for_action("win.search", &["<Control>f"]);
        }
    }

    // Switch between using the tabs and editing them
    {
        let window_weak = window.downgrade();
        let toast_overlay = toast_overlay.clone();
        let state = Rc::clone(state);
        let action = gio::SimpleAction::new("edit-tabs", None);
        action.connect_activate(move |_, _| {
            let Some(win) = window_weak.upgrade() else {
                return;
            };
            if state.borrow().handles.iter().any(|h| h.busy.get()) {
                toast_overlay.add_toast(make_toast("Please wait until the current change is done"));
                return;
            }
            {
                let mut st = state.borrow_mut();
                st.editing = !st.editing;
            }
            // Later, because this replaces the button that was just pressed.
            let toast_overlay = toast_overlay.clone();
            let state = Rc::clone(&state);
            glib::idle_add_local_once(move || populate_window(&win, &toast_overlay, &state));
        });
        window.add_action(&action);
    }

    // Reload config.toml from disk
    {
        let window_weak = window.downgrade();
        let toast_overlay = toast_overlay.clone();
        let state = Rc::clone(state);
        let action = gio::SimpleAction::new("reload-config", None);
        action.connect_activate(move |_, _| {
            if let Some(win) = window_weak.upgrade() {
                populate_window(&win, &toast_overlay, &state);
                toast_overlay.add_toast(make_toast("Configuration reloaded"));
            }
        });
        window.add_action(&action);
    }

    // Open ~/.config/fedora-control/config.toml in default editor
    {
        let toast_overlay = toast_overlay.clone();
        let state = Rc::clone(state);
        let action = gio::SimpleAction::new("edit-config", None);
        action.connect_activate(move |_, _| {
            let current = state.borrow().source_path.clone();
            match config::ensure_user_config(current.as_deref()) {
                Ok(path) => {
                    let _ = std::process::Command::new("xdg-open").arg(&path).spawn();
                    toast_overlay.add_toast(make_toast(&format!("Opened {}", path.display())));
                }
                Err(err) => {
                    toast_overlay.add_toast(make_toast(&format!("Could not open config: {err}")));
                }
            }
        });
        window.add_action(&action);
    }

    // Reset user config to shipped defaults
    {
        let window_weak = window.downgrade();
        let toast_overlay = toast_overlay.clone();
        let state = Rc::clone(state);
        let action = gio::SimpleAction::new("reset-config", None);
        action.connect_activate(move |_, _| {
            let Some(win) = window_weak.upgrade() else {
                return;
            };
            let dialog = adw::AlertDialog::builder()
                .heading("Reset User Configuration?")
                .body("This will overwrite ~/.config/fedora-control/config.toml with the shipped default configuration.")
                .build();
            dialog.add_response("cancel", "Cancel");
            dialog.add_response("reset", "Reset");
            dialog.set_response_appearance("reset", adw::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");

            let win_clone = win.clone();
            let toast_overlay = toast_overlay.clone();
            let state = Rc::clone(&state);
            dialog.connect_response(None, move |_, resp| {
                if resp == "reset" {
                    match config::reset_user_config() {
                        Ok(_) => {
                            populate_window(&win_clone, &toast_overlay, &state);
                            toast_overlay
                                .add_toast(make_toast("Reset to default configuration"));
                        }
                        Err(err) => {
                            toast_overlay
                                .add_toast(make_toast(&format!("Failed to reset config: {err}")));
                        }
                    }
                }
            });
            dialog.present(Some(&win));
        });
        window.add_action(&action);
    }

    // About dialog
    {
        let window_weak = window.downgrade();
        let action = gio::SimpleAction::new("about", None);
        action.connect_activate(move |_, _| {
            let Some(win) = window_weak.upgrade() else {
                return;
            };
            let about = adw::AboutDialog::builder()
                .application_name("Fedora Control")
                .application_icon(config::APP_ID)
                .version(env!("CARGO_PKG_VERSION"))
                .developer_name("Xarianne")
                .website("https://github.com/Xarianne/fedora-control")
                .license_type(gtk::License::Gpl30)
                .comments("Declarative Libadwaita control center for Fedora packages, Flatpaks, and system setup.")
                .build();
            about.present(Some(&win));
        });
        window.add_action(&action);
    }
}

pub fn populate_window(
    window: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    state: &Rc<RefCell<WindowState>>,
) {
    match config::load_config() {
        Ok(loaded) => build_loaded_ui(window, toast_overlay, state, loaded),
        Err(err) => build_error_ui(window, toast_overlay, state, &format!("{err:#}")),
    }
}

fn build_error_ui(
    window: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    state: &Rc<RefCell<WindowState>>,
    error_text: &str,
) {
    {
        let mut st = state.borrow_mut();
        st.handles.clear();
        st.group_syncs.clear();
    }

    let toolbar_view = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    toolbar_view.add_top_bar(&header);

    let status = adw::StatusPage::builder()
        .icon_name("dialog-error-symbolic")
        .title("Configuration Error")
        .description(error_text)
        .build();

    let buttons = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .halign(gtk::Align::Center)
        .build();

    let edit_btn = gtk::Button::builder()
        .label("Open Config File")
        .action_name("win.edit-config")
        .css_classes(["pill"])
        .build();
    let reload_btn = gtk::Button::builder()
        .label("Reload")
        .action_name("win.reload-config")
        .css_classes(["pill", "suggested-action"])
        .build();
    let reset_btn = gtk::Button::builder()
        .label("Reset to Default")
        .action_name("win.reset-config")
        .css_classes(["pill", "destructive-action"])
        .build();

    buttons.append(&edit_btn);
    buttons.append(&reload_btn);
    buttons.append(&reset_btn);
    status.set_child(Some(&buttons));

    toolbar_view.set_content(Some(&status));
    toast_overlay.set_child(Some(&toolbar_view));
    window.set_title(Some("Fedora Control"));
}

fn build_loaded_ui(
    window: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    state: &Rc<RefCell<WindowState>>,
    loaded: LoadedConfig,
) {
    let Config { title, pages } = loaded.config;
    let editor = state.borrow().editing.then(|| {
        let rebuild = {
            let window = window.downgrade();
            let toast_overlay = toast_overlay.clone();
            let state = Rc::clone(state);
            move |page_id: Option<String>| {
                let Some(window) = window.upgrade() else {
                    return;
                };
                if page_id.is_some() {
                    state.borrow_mut().current_page = page_id;
                }
                populate_window(&window, &toast_overlay, &state);
            }
        };
        Editor::new(
            window,
            toast_overlay,
            loaded.source_path.clone(),
            loaded.text,
            pages.clone(),
            Rc::new(rebuild),
        )
    });
    let old_scroll = toast_overlay
        .child()
        .and_then(|old| edit_ui::scroll_position(&old));
    window.set_title(Some(&title));

    let split_view = adw::NavigationSplitView::new();
    split_view.set_min_sidebar_width(220.0);
    split_view.set_max_sidebar_width(280.0);

    // --- Sidebar ---
    let sidebar_toolbar = adw::ToolbarView::new();
    let sidebar_header = adw::HeaderBar::new();

    let refresh_btn = gtk::Button::builder()
        .icon_name("view-refresh-symbolic")
        .tooltip_text("Refresh live system status")
        .action_name("win.refresh")
        .build();
    sidebar_header.pack_start(&refresh_btn);

    let menu = gio::Menu::new();
    menu.append(Some("Search and Add Apps…"), Some("win.search"));
    menu.append(Some("Edit Tabs"), Some("win.edit-tabs"));
    menu.append(Some("Open Config File"), Some("win.edit-config"));
    menu.append(Some("Reload Config"), Some("win.reload-config"));
    menu.append(Some("Reset User Config"), Some("win.reset-config"));
    let about_section = gio::Menu::new();
    about_section.append(Some("About Fedora Control"), Some("win.about"));
    menu.append_section(None, &about_section);

    let menu_btn = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .tooltip_text("Main Menu")
        .menu_model(&menu)
        .primary(true)
        .build();
    sidebar_header.pack_end(&menu_btn);
    sidebar_toolbar.add_top_bar(&sidebar_header);

    let sidebar_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .css_classes(["navigation-sidebar"])
        .build();

    let sidebar_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&sidebar_list)
        .build();
    sidebar_toolbar.set_content(Some(&sidebar_scroll));
    if let Some(editor) = &editor {
        sidebar_toolbar.add_bottom_bar(&editor.add_page_button());
    }

    let sidebar_page = adw::NavigationPage::builder()
        .title(&title)
        .child(&sidebar_toolbar)
        .build();

    // --- Content area ---
    let content_toolbar = adw::ToolbarView::new();
    let content_header = adw::HeaderBar::new();
    let search_btn = gtk::Button::builder()
        .icon_name("system-search-symbolic")
        .tooltip_text("Search for apps to install or add")
        .action_name("win.search")
        .build();
    content_header.pack_end(&search_btn);
    let edit_btn = gtk::Button::builder()
        .icon_name("document-edit-symbolic")
        .tooltip_text("Edit your tabs")
        .action_name("win.edit-tabs")
        .visible(editor.is_none())
        .build();
    content_header.pack_end(&edit_btn);
    content_toolbar.add_top_bar(&content_header);
    if editor.is_some() {
        let banner = adw::Banner::builder()
            .title("Editing your tabs. This never installs or removes anything.")
            .button_label("Done")
            .action_name("win.edit-tabs")
            .revealed(true)
            .build();
        content_toolbar.add_top_bar(&banner);
    }

    let stack = gtk::Stack::builder()
        .name(edit_ui::PAGE_STACK)
        .transition_type(gtk::StackTransitionType::Crossfade)
        .transition_duration(150)
        .vexpand(true)
        .build();

    let hint_bar = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .halign(gtk::Align::Center)
        .margin_top(6)
        .margin_bottom(2)
        .margin_start(12)
        .margin_end(12)
        .build();
    let hint = |label: &str, action: &str| {
        gtk::Button::builder()
            .label(label)
            .action_name(action)
            .css_classes(["flat", "caption"])
            .build()
    };
    let hint_label = gtk::Label::builder()
        .label("Make this list yours:")
        .css_classes(["dim-label", "caption"])
        .build();
    hint_bar.append(&hint_label);
    hint_bar.append(&hint("Add Apps…", "win.search"));
    hint_bar.append(&hint("Edit Tabs", "win.edit-tabs"));
    hint_bar.set_visible(editor.is_none());

    let content_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .build();
    content_box.append(&hint_bar);
    content_box.append(&stack);

    content_toolbar.set_content(Some(&content_box));

    let initial_page_title = pages
        .first()
        .map(|p| p.title.as_str())
        .unwrap_or("Overview");
    let content_page = adw::NavigationPage::builder()
        .title(initial_page_title)
        .child(&content_toolbar)
        .build();

    let mut handles = Vec::new();
    let mut group_syncs: Vec<Rc<dyn Fn()>> = Vec::new();
    let mut page_meta: Vec<(String, String)> = Vec::new();

    for (page_index, page) in pages.iter().enumerate() {
        let row_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(6)
            .margin_end(6)
            .build();
        let icon = gtk::Image::from_icon_name(&page.icon);
        let label = gtk::Label::builder()
            .label(&page.title)
            .xalign(0.0)
            .hexpand(true)
            .build();
        row_box.append(&icon);
        row_box.append(&label);
        if let Some(editor) = &editor {
            row_box.append(&editor.page_menu(page_index));
        }

        let list_row = gtk::ListBoxRow::builder().child(&row_box).build();
        sidebar_list.append(&list_row);

        let pref_page = match &editor {
            Some(editor) => editor.build_page(page_index),
            None => {
                build_preferences_page(window, toast_overlay, page, &mut handles, &mut group_syncs)
            }
        };
        stack.add_named(&pref_page, Some(&page.id));
        page_meta.push((page.id.clone(), page.title.clone()));
    }

    let stack_clone = stack.clone();
    let content_page_clone = content_page.clone();
    let wanted_row = {
        let st = state.borrow();
        page_meta
            .iter()
            .position(|(id, _)| Some(id) == st.current_page.as_ref())
            .unwrap_or(0)
    };
    let state_clone = Rc::clone(state);
    let split_clone = split_view.clone();
    sidebar_list.connect_row_selected(move |_, maybe_row| {
        if let Some(row) = maybe_row {
            let idx = row.index() as usize;
            if let Some((id, page_title)) = page_meta.get(idx) {
                stack_clone.set_visible_child_name(id);
                content_page_clone.set_title(page_title);
                split_clone.set_show_content(true);
                state_clone.borrow_mut().current_page = Some(id.clone());
            }
        }
    });

    if let Some(first_row) = sidebar_list.row_at_index(wanted_row as i32) {
        sidebar_list.select_row(Some(&first_row));
    }
    if let (Some(_), Some((page_id, position))) = (&editor, old_scroll) {
        // Stay at the same spot, so several edits in a row are easy.
        if stack.visible_child_name().as_deref() == Some(page_id.as_str()) {
            edit_ui::restore_scroll(&stack, position);
        }
    }

    split_view.set_sidebar(Some(&sidebar_page));
    split_view.set_content(Some(&content_page));
    toast_overlay.set_child(Some(&split_view));

    {
        let mut st = state.borrow_mut();
        st.source_path = loaded.source_path;
        st.handles = handles.clone();
        st.group_syncs = group_syncs.clone();
    }

    refresh_all_toggles(handles, group_syncs, None);
}

fn build_preferences_page(
    window: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    page: &Page,
    handles: &mut Vec<ToggleRowHandle>,
    group_syncs: &mut Vec<Rc<dyn Fn()>>,
) -> adw::PreferencesPage {
    let pref_page = adw::PreferencesPage::new();
    pref_page.set_title(&page.title);
    pref_page.set_icon_name(Some(&page.icon));
    if let Some(desc) = &page.description {
        pref_page.set_description(&glib::markup_escape_text(desc));
    }

    for group in &page.groups {
        let pref_group =
            build_preferences_group(window, toast_overlay, group, handles, group_syncs);
        pref_page.add(&pref_group);
    }

    pref_page
}

fn build_preferences_group(
    window: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    group: &Group,
    handles: &mut Vec<ToggleRowHandle>,
    group_syncs: &mut Vec<Rc<dyn Fn()>>,
) -> adw::PreferencesGroup {
    let pref_group = adw::PreferencesGroup::new();
    pref_group.set_title(&glib::markup_escape_text(&group.title));
    if let Some(desc) = &group.description {
        pref_group.set_description(Some(&glib::markup_escape_text(desc)));
    }

    let group_handles_cell: Rc<RefCell<Vec<ToggleRowHandle>>> = Rc::new(RefCell::new(Vec::new()));
    let mut group_sync: Option<Rc<dyn Fn()>> = None;

    if group.show_install_all() {
        let header_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .valign(gtk::Align::Center)
            .build();

        let batch_spinner = adw::Spinner::new();
        batch_spinner.set_valign(gtk::Align::Center);
        batch_spinner.set_visible(false);

        let batch_btn = gtk::Button::builder()
            .label(group.batch_label())
            .valign(gtk::Align::Center)
            .sensitive(false)
            .css_classes(["flat"])
            .build();

        header_box.append(&batch_spinner);
        header_box.append(&batch_btn);
        pref_group.set_header_suffix(Some(&header_box));

        let batch_busy = Rc::new(Cell::new(false));

        let sync_fn: Rc<dyn Fn()> = {
            let handles_ref = Rc::clone(&group_handles_cell);
            let btn_weak = batch_btn.downgrade();
            let busy_ref = Rc::clone(&batch_busy);
            Rc::new(move || {
                if busy_ref.get() {
                    return;
                }
                if let Some(btn) = btn_weak.upgrade() {
                    let list = handles_ref.borrow();
                    let any_off = list.iter().any(|h| !h.row.is_active());
                    let any_busy = list.iter().any(|h| h.spinner.is_visible());
                    btn.set_sensitive(any_off && !any_busy);
                }
            })
        };

        group_syncs.push(Rc::clone(&sync_fn));
        group_sync = Some(Rc::clone(&sync_fn));

        let handles_for_click = Rc::clone(&group_handles_cell);
        let group_title = group.title.clone();
        let spinner_clone = batch_spinner.clone();
        let busy_clone = Rc::clone(&batch_busy);
        let sync_after = Rc::clone(&sync_fn);
        let toast_overlay_clone = toast_overlay.clone();
        let window_weak = window.downgrade();

        batch_btn.connect_clicked(move |btn| {
            let group_handles = handles_for_click.borrow().clone();
            if group_handles.is_empty() {
                return;
            }

            let Some(win) = window_weak.upgrade() else {
                return;
            };

            busy_clone.set(true);
            btn.set_sensitive(false);
            spinner_clone.set_visible(true);
            for h in &group_handles {
                h.busy.set(true);
                h.row.set_sensitive(false);
            }

            let items: Vec<Item> = group_handles.iter().map(|h| h.item.clone()).collect();
            let request = Request::EnableAll {
                title: group_title.clone(),
                items: items.clone(),
            };
            let spinner = spinner_clone.clone();
            let busy = Rc::clone(&busy_clone);
            let sync = Rc::clone(&sync_after);
            let toast_overlay = toast_overlay_clone.clone();
            let title = group_title.clone();

            glib::spawn_future_local(async move {
                let finished = preview_and_run(&win, &toast_overlay, request).await;
                let states = gio::spawn_blocking(move || {
                    items
                        .iter()
                        .map(|it| runner::check_item(it).unwrap_or(false))
                        .collect::<Vec<bool>>()
                })
                .await
                .unwrap_or_default();

                for (i, h) in group_handles.iter().enumerate() {
                    if let Some(active) = states.get(i) {
                        h.syncing.set(true);
                        h.row.set_active(*active);
                        h.syncing.set(false);
                    }
                    h.busy.set(false);
                    h.row.set_sensitive(true);
                }
                spinner.set_visible(false);
                busy.set(false);
                sync();
                report(
                    &win,
                    &toast_overlay,
                    &title,
                    &format!("Installed all in {title}"),
                    finished,
                );
            });
        });
    }

    for item in &group.items {
        match &item.kind {
            ItemKind::Action {
                button_label,
                show_output,
                ..
            } => {
                let row =
                    build_action_row(window, toast_overlay, item, button_label, *show_output);
                pref_group.add(&row);
            }
            _ => {
                let handle =
                    build_toggle_row(window, toast_overlay, item, group_sync.clone());
                pref_group.add(&handle.row);
                group_handles_cell.borrow_mut().push(handle.clone());
                handles.push(handle);
            }
        }
    }

    pref_group
}

fn build_toggle_row(
    window: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    item: &Item,
    group_sync: Option<Rc<dyn Fn()>>,
) -> ToggleRowHandle {
    let row = adw::SwitchRow::new();
    row.set_widget_name(&item.id);
    row.set_use_markup(false);
    row.set_title(&item.title);
    if let Some(sub) = &item.subtitle {
        row.set_subtitle(sub);
    }
    row.set_sensitive(false);

    let spinner = adw::Spinner::new();
    spinner.set_valign(gtk::Align::Center);
    spinner.set_visible(true);
    row.add_suffix(&spinner);
    // Put it left of the switch, so the switch stays in place when it appears.
    if let Some(suffixes) = spinner.parent().and_downcast::<gtk::Box>() {
        suffixes.reorder_child_after(&spinner, None::<&gtk::Widget>);
    }

    let syncing = Rc::new(Cell::new(false));
    let busy = Rc::new(Cell::new(false));
    let handle = ToggleRowHandle {
        item: item.clone(),
        row: row.clone(),
        spinner: spinner.clone(),
        syncing: Rc::clone(&syncing),
        busy: Rc::clone(&busy),
        group_sync: group_sync.clone(),
    };

    let item_clone = item.clone();
    let spinner_clone = spinner.clone();
    let syncing_clone = Rc::clone(&syncing);
    let group_sync_clone = group_sync;
    let toast_overlay_clone = toast_overlay.clone();
    let window_weak = window.downgrade();

    row.connect_active_notify(move |switch_row| {
        if syncing_clone.get() {
            return;
        }
        let Some(win) = window_weak.upgrade() else {
            return;
        };
        let desired = switch_row.is_active();
        busy.set(true);
        switch_row.set_sensitive(false);
        spinner_clone.set_visible(true);
        if let Some(sync) = &group_sync_clone {
            sync();
        }

        let row = switch_row.clone();
        let item = item_clone.clone();
        let spinner = spinner_clone.clone();
        let syncing = Rc::clone(&syncing_clone);
        let busy = Rc::clone(&busy);
        let group_sync = group_sync_clone.clone();
        let toast_overlay = toast_overlay_clone.clone();

        glib::spawn_future_local(async move {
            let request = Request::Toggle(item.clone(), desired);
            let finished = preview_and_run(&win, &toast_overlay, request).await;
            let fallback = match &finished {
                Finished::Ran(res) if res.success => desired,
                _ => !desired,
            };
            let checked = item.clone();
            let actual = gio::spawn_blocking(move || runner::check_item(&checked))
                .await
                .ok()
                .flatten()
                .unwrap_or(fallback);

            syncing.set(true);
            row.set_active(actual);
            syncing.set(false);
            busy.set(false);
            row.set_sensitive(true);
            spinner.set_visible(false);
            if let Some(sync) = &group_sync {
                sync();
            }

            let is_pkg = matches!(item.kind, ItemKind::Dnf { .. } | ItemKind::Flatpak { .. });
            let verb = match (is_pkg, desired) {
                (true, true) => "Installed",
                (true, false) => "Removed",
                (false, true) => "Enabled",
                (false, false) => "Disabled",
            };
            let title = &item.title;
            report(&win, &toast_overlay, title, &format!("{verb} {title}"), finished);
        });
    });

    handle
}

fn build_action_row(
    window: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    item: &Item,
    button_label: &str,
    show_output: bool,
) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.set_widget_name(&item.id);
    row.set_use_markup(false);
    row.set_title(&item.title);
    if let Some(sub) = &item.subtitle {
        row.set_subtitle(sub);
    }

    let spinner = adw::Spinner::new();
    spinner.set_valign(gtk::Align::Center);
    spinner.set_visible(false);
    row.add_suffix(&spinner);

    let button = gtk::Button::builder()
        .label(button_label)
        .valign(gtk::Align::Center)
        .css_classes(["pill"])
        .build();
    row.add_suffix(&button);

    let item_clone = item.clone();
    let spinner_clone = spinner.clone();
    let toast_overlay_clone = toast_overlay.clone();
    let window_weak = window.downgrade();

    button.connect_clicked(move |btn| {
        let Some(win) = window_weak.upgrade() else {
            return;
        };
        btn.set_sensitive(false);
        spinner_clone.set_visible(true);

        let btn = btn.clone();
        let item = item_clone.clone();
        let spinner = spinner_clone.clone();
        let toast_overlay = toast_overlay_clone.clone();

        glib::spawn_future_local(async move {
            let request = Request::Action(item.clone());
            let finished = preview_and_run(&win, &toast_overlay, request).await;
            btn.set_sensitive(true);
            spinner.set_visible(false);

            let title = &item.title;
            match &finished {
                Finished::Ran(res) if res.success && show_output => {
                    show_log_dialog(&win, title, &res.output);
                }
                _ => report(
                    &win,
                    &toast_overlay,
                    title,
                    &format!("Completed: {title}"),
                    finished,
                ),
            }
        });
    });

    row
}

fn refresh_all_toggles(
    handles: Vec<ToggleRowHandle>,
    group_syncs: Vec<Rc<dyn Fn()>>,
    done_toast: Option<adw::ToastOverlay>,
) {
    // Leave rows alone while they wait for an answer or are being changed.
    let handles: Vec<_> = handles.into_iter().filter(|h| !h.busy.get()).collect();
    if handles.is_empty() {
        return;
    }

    let items: Vec<(usize, Item)> = handles
        .iter()
        .enumerate()
        .map(|(i, h)| {
            h.row.set_sensitive(false);
            h.spinner.set_visible(true);
            (i, h.item.clone())
        })
        .collect();
    for sync in &group_syncs {
        sync();
    }

    let (tx, rx) = mpsc::channel::<(usize, bool)>();
    thread::spawn(move || {
        for (idx, item) in items {
            let active = runner::check_item(&item).unwrap_or(false);
            if tx.send((idx, active)).is_err() {
                break;
            }
        }
    });

    let total = handles.len();
    let received = Rc::new(Cell::new(0usize));

    glib::timeout_add_local(Duration::from_millis(30), move || loop {
        match rx.try_recv() {
            Ok((idx, active)) => {
                if let Some(h) = handles.get(idx).filter(|h| !h.busy.get()) {
                    h.syncing.set(true);
                    h.row.set_active(active);
                    h.syncing.set(false);
                    h.spinner.set_visible(false);
                    h.row.set_sensitive(true);
                    if let Some(sync) = &h.group_sync {
                        sync();
                    }
                }
                received.set(received.get() + 1);
            }
            Err(mpsc::TryRecvError::Empty) => {
                return glib::ControlFlow::Continue;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                for h in handles.iter().filter(|h| !h.busy.get()) {
                    h.spinner.set_visible(false);
                    h.row.set_sensitive(true);
                }
                for sync in &group_syncs {
                    sync();
                }
                if let Some(overlay) = &done_toast {
                    if received.get() >= total {
                        overlay.add_toast(make_toast("System status refreshed"));
                    }
                }
                return glib::ControlFlow::Break;
            }
        }
    });
}

pub enum Finished {
    /// The user said no in the preview, so nothing ran.
    Declined,
    NothingToDo,
    Ran(CommandResult),
}

/// Works out the changes, asks the user, and runs exactly what was shown.
pub async fn preview_and_run(
    window: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    request: Request,
) -> Finished {
    let crashed = || Finished::Ran(CommandResult::err("The operation stopped unexpectedly."));

    let checking = make_toast("Checking what will change…");
    checking.set_timeout(0);
    toast_overlay.add_toast(checking.clone());
    let outcome = gio::spawn_blocking(move || plan::prepare(&request)).await;
    checking.dismiss();

    let plan = match outcome {
        Ok(Outcome::Ready(plan)) => plan,
        Ok(Outcome::NothingToDo) => return Finished::NothingToDo,
        Ok(Outcome::Failed(message)) => return Finished::Ran(CommandResult::err(message)),
        Err(_) => return crashed(),
    };
    if plan.needs_confirmation && !confirm(window, &plan).await {
        // Dropping the plan also ends a waiting Flatpak process.
        return Finished::Declined;
    }
    match gio::spawn_blocking(move || plan.execute()).await {
        Ok(res) => Finished::Ran(res),
        Err(_) => crashed(),
    }
}

async fn confirm(window: &adw::ApplicationWindow, plan: &Plan) -> bool {
    let dialog = adw::AlertDialog::builder()
        .heading(&plan.heading)
        .body(plan.notes.join("\n\n"))
        .prefer_wide_layout(true)
        .build();
    dialog.set_content_width(560);
    dialog.add_responses(&[("cancel", "Cancel"), ("confirm", plan.confirm_label)]);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.set_response_appearance(
        "confirm",
        if plan.removes_software {
            adw::ResponseAppearance::Destructive
        } else {
            adw::ResponseAppearance::Suggested
        },
    );

    let list = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    for (i, section) in plan.sections.iter().enumerate() {
        let heading = gtk::Label::builder()
            .label(&section.heading)
            .xalign(0.0)
            .wrap(true)
            .css_classes(["heading"])
            .margin_top(if i == 0 { 0 } else { 12 })
            .build();
        let lines = gtk::Label::builder()
            .label(section.lines.join("\n"))
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            // Otherwise it takes the focus that belongs to Cancel.
            .can_focus(false)
            .build();
        if section.is_script {
            lines.add_css_class("monospace");
        }
        list.append(&heading);
        list.append(&lines);
    }
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(320)
        .css_classes(["card"])
        .child(&list)
        .build();
    dialog.set_extra_child(Some(&scroll));

    dialog.choose_future(Some(window)).await == "confirm"
}

/// Tells the user how it ended.
pub fn report(
    window: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    title: &str,
    success_text: &str,
    finished: Finished,
) {
    let res = match finished {
        Finished::Declined => return,
        Finished::NothingToDo => {
            toast_overlay.add_toast(make_toast(&format!("Nothing to change for {title}")));
            return;
        }
        Finished::Ran(res) => res,
    };
    if res.cancelled {
        toast_overlay.add_toast(make_toast(&format!("Authentication cancelled for {title}")));
    } else if res.success {
        toast_overlay.add_toast(make_toast(success_text));
    } else {
        let headline = if res.outdated {
            "Something changed, so nothing was done. Please try again.".to_string()
        } else {
            format!("Failed: {title}")
        };
        show_error_toast(&window.downgrade(), toast_overlay, &headline, title, &res.output);
    }
}

fn show_error_toast(
    window_weak: &glib::WeakRef<adw::ApplicationWindow>,
    toast_overlay: &adw::ToastOverlay,
    toast_title: &str,
    dialog_title: &str,
    log_text: &str,
) {
    let toast = adw::Toast::builder()
        .title(toast_title)
        .use_markup(false)
        .button_label("Details")
        .timeout(8)
        .build();

    let win_weak = window_weak.clone();
    let heading = dialog_title.to_string();
    let log = log_text.to_string();
    toast.connect_button_clicked(move |_| {
        if let Some(win) = win_weak.upgrade() {
            show_log_dialog(&win, &heading, &log);
        }
    });

    toast_overlay.add_toast(toast);
}

fn show_log_dialog(window: &adw::ApplicationWindow, heading: &str, output: &str) {
    let dialog = adw::Dialog::builder()
        .title(heading)
        .content_width(640)
        .content_height(420)
        .build();

    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    toolbar.add_top_bar(&header);

    let text_view = gtk::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .build();
    text_view.buffer().set_text(output);

    let scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hexpand(true)
        .child(&text_view)
        .build();

    toolbar.set_content(Some(&scroll));
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(window));
}
