mod actions;
mod apps;
mod collect;
mod daemon;
mod fmt;
mod guard;
mod host;
mod i18n;
mod model;
mod service;
mod tray;
mod ui;

use gtk::{gio, glib, prelude::*};

pub const APP_ID: &str = "io.github.erenseymen.gozcu";

fn main() -> glib::ExitCode {
    let langs: Vec<String> = glib::language_names().iter().map(|s| s.to_string()).collect();
    i18n::init(&langs);
    glib::set_application_name(&i18n::t("Gözcü"));
    if !host::sandboxed() && host::flatpak() {
        host::set_process_name();
    }
    match std::env::args().nth(1).as_deref() {
        Some(a @ ("--daemon" | "--guard" | "--tray")) if host::sandboxed() => return host::leave_sandbox(a),
        Some("--serve") => return host::serve(),
        Some("--collect") => return host::collect(),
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
