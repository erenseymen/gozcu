//! `gozcu --tray`: an icon in the panel and a see-through graph that stays above all windows.
//! A process of its own, because Wayland lets no ordinary window stay on top: the graph goes
//! through XWayland, which the main window should not have to.
mod item;
mod overlay;

use crate::i18n::t;
use crate::service::Service;
use crate::ui::Settings;
use crate::{APP_ID, actions};
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use item::{Entry, Item, Mark};
use overlay::{Corner, Overlay, Place};
use std::cell::RefCell;
use std::rc::Rc;

const OPEN: i32 = 1;
const GRAPH: i32 = 2;
const PLACE: i32 = 3;
const OFF: i32 = 4;
const THROUGH: i32 = 5;
const CORNER: i32 = 10;

struct Tray {
    app: adw::Application,
    settings: Rc<Settings>,
    overlay: RefCell<Option<Overlay>>,
}

impl Tray {
    fn place(&self) -> Place {
        let get = |k: &str| self.settings.get(k).filter(|v| !v.is_empty());
        let corner = get("corner").and_then(|c| Corner::ALL.into_iter().find(|x| x.id() == c));
        let p = Place::corner(corner.unwrap_or(Corner::TopRight));
        Place { dx: self.settings.int("dx", p.dx), dy: self.settings.int("dy", p.dy), monitor: get("monitor"), ..p }
    }

    fn click_through(&self) -> bool {
        self.settings.int("click-through", 0) != 0
    }

    fn menu(&self) -> Vec<Entry> {
        let shown = self.overlay.borrow().is_some();
        let place = self.place();
        let corners = Corner::ALL
            .into_iter()
            .enumerate()
            .map(|(i, c)| Entry::new(CORNER + i as i32, c.label()).mark(Mark::Radio(Place::corner(c) == Place { monitor: None, ..place.clone() })))
            .collect();
        vec![
            Entry::new(OPEN, t("Open Gözcü")),
            Entry::separator(),
            Entry::new(GRAPH, t("Graph on the Screen")).mark(Mark::Check(shown)),
            Entry::new(PLACE, t("Position")).children(corners).enabled(shown),
            Entry::new(THROUGH, t("Let Clicks Through")).mark(Mark::Check(self.click_through())).enabled(shown),
            Entry::separator(),
            Entry::new(OFF, t("Turn Off Tray Mode")),
        ]
    }

    fn show_graph(self: &Rc<Self>, on: bool) {
        let s = self.settings.clone();
        let weak = Rc::downgrade(self);
        let close = move || {
            // Not from inside a handler of the window that this destroys.
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(t) = weak.upgrade() {
                    t.switch_graph(false);
                }
            });
        };
        // Dropping the overlay also ends its sampling.
        *self.overlay.borrow_mut() =
            on.then(|| Overlay::new(&self.app, self.place(), self.click_through(), move |p| save(&s, p), close));
    }

    fn switch_graph(self: &Rc<Self>, on: bool) {
        self.settings.set("graph", if on { "1" } else { "0" });
        self.show_graph(on);
    }

    fn clicked(self: &Rc<Self>, id: i32, token: Option<String>) {
        match id {
            OPEN => {
                glib::spawn_future_local(async move {
                    if let Ok(Err(e)) = gio::spawn_blocking(move || actions::open_window(token)).await {
                        eprintln!("gozcu: cannot open the window: {e}");
                    }
                });
            }
            GRAPH => {
                let on = self.overlay.borrow().is_none();
                self.switch_graph(on);
            }
            THROUGH => {
                let on = !self.click_through();
                self.settings.set("click-through", if on { "1" } else { "0" });
                if let Some(o) = &*self.overlay.borrow() {
                    o.set_click_through(on);
                }
            }
            OFF => {
                let app = self.app.clone();
                glib::spawn_future_local(async move {
                    // Fails harmlessly when started by hand without being installed.
                    let _ = gio::spawn_blocking(|| Service::Tray.disable()).await;
                    app.quit();
                });
            }
            _ => {
                if let Some(c) = Corner::ALL.get((id - CORNER) as usize) {
                    // On the monitor it is on now.
                    let p = Place { monitor: self.place().monitor, ..Place::corner(*c) };
                    save(&self.settings, &p);
                    if let Some(o) = &*self.overlay.borrow() {
                        o.set_place(p);
                    }
                }
            }
        }
    }
}

fn save(s: &Settings, p: &Place) {
    s.set("corner", p.corner.id());
    s.set("dx", &p.dx.to_string());
    s.set("dy", &p.dy.to_string());
    s.set("monitor", p.monitor.as_deref().unwrap_or(""));
}

/// Takes the font from GNOME itself, as GTK does on Wayland. On X11 it asks an XSETTINGS service, and
/// draws in its own default font while there is none.
fn use_system_font() {
    const SCHEMA: &str = "org.gnome.desktop.interface";
    // Elsewhere the schema may be installed without anyone keeping it up to date.
    let gnome = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|d| d == "GNOME"));
    let known = gio::SettingsSchemaSource::default().and_then(|s| s.lookup(SCHEMA, true)).is_some_and(|s| s.has_key("font-name"));
    let (true, true, Some(gtk)) = (gnome, known, gtk::Settings::default()) else { return };
    // The binding keeps the settings object alive and follows later changes.
    gio::Settings::new(SCHEMA).bind("font-name", &gtk, "gtk-font-name").get_only().build();
}

pub fn run() -> glib::ExitCode {
    gdk::set_allowed_backends("x11");
    // SAFETY: no other thread is running yet. Four small graphs do not need a GPU context.
    unsafe { std::env::set_var("GSK_RENDERER", "cairo") };
    let app = adw::Application::builder().application_id(format!("{APP_ID}.Tray")).build();
    // A second start activates the first one, which has nothing to do then.
    app.connect_activate(|_| {});
    app.connect_startup(|app| {
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        use_system_font();
        let tray = Rc::new(Tray { app: app.clone(), settings: Rc::new(Settings::load("tray.ini")), overlay: Default::default() });
        tray.show_graph(tray.settings.int("graph", 1) != 0);
        let Some(bus) = app.dbus_connection() else {
            eprintln!("gozcu: no session bus");
            return app.quit();
        };
        let (m, c) = (tray.clone(), tray);
        if let Err(e) = Item::export(&bus, move || m.menu(), move |id, token| c.clicked(id, token)) {
            eprintln!("gozcu: cannot add the tray icon: {e}");
            return app.quit();
        }
        // Nothing keeps it alive while the graph is hidden.
        std::mem::forget(app.hold());
    });
    app.run_with_args::<&str>(&[])
}
