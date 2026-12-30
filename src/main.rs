mod config;
mod dnf;
mod edit;
mod edit_ui;
mod flatpak;
mod plan;
mod runner;
mod search;
mod search_ui;
mod ui;

use adw::prelude::*;
use gtk4::glib;
use libadwaita as adw;

fn main() -> glib::ExitCode {
    let app = adw::Application::builder()
        .application_id(config::APP_ID)
        .build();

    app.connect_activate(|app| {
        if let Some(win) = app.active_window() {
            win.present();
            return;
        }
        let window = ui::build_window(app);
        window.present();
    });

    app.run()
}
