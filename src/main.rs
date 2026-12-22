mod actions;
mod collect;
mod fmt;
mod i18n;
mod model;
mod ui;

use gtk::{gio, glib, prelude::*};

pub const APP_ID: &str = "io.github.erenseymen.gozcu";

fn main() -> glib::ExitCode {
    let langs: Vec<String> = glib::language_names().iter().map(|s| s.to_string()).collect();
    i18n::init(&langs);
    glib::set_application_name(&i18n::t("Gözcü"));
    let app = adw::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::empty()).build();
    app.connect_activate(|app| match app.active_window() {
        Some(w) => w.present(),
        None => ui::build(app),
    });
    app.run()
}
