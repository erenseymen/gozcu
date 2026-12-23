mod actions;
mod collect;
mod daemon;
mod fmt;
mod guard;
mod i18n;
mod model;
mod tray;
mod ui;

use gtk::{gio, glib, prelude::*};

pub const APP_ID: &str = "io.github.erenseymen.gozcu";

fn main() -> glib::ExitCode {
    let langs: Vec<String> = glib::language_names().iter().map(|s| s.to_string()).collect();
    i18n::init(&langs);
    glib::set_application_name(&i18n::t("Gözcü"));
    match std::env::args().nth(1).as_deref() {
        Some("--daemon") => return daemon::run(),
        Some("--guard") => return guard::run(),
        Some("--tray") => return tray::run(),
        _ => {}
    }
    let app = adw::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::empty()).build();
    app.connect_activate(|app| match app.active_window() {
        Some(w) => w.present(),
        None => ui::build(app),
    });
    app.run()
}
