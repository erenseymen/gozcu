//! `gozcu --tray`: an icon in the panel and a see-through graph that stays above all windows.
//! A process of its own, because Wayland lets no ordinary window stay on top: the graph goes
//! through XWayland, which the main window should not have to.
mod item;
mod overlay;

use crate::i18n::t;
use crate::ui::Settings;
use crate::{APP_ID, actions};
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use item::{Entry, Item, Mark};
use overlay::{Corner, Overlay};
use std::cell::RefCell;
use std::rc::Rc;

pub const UNIT: &str = "gozcu-tray.service";

const OPEN: i32 = 1;
const GRAPH: i32 = 2;
const PLACE: i32 = 3;
const OFF: i32 = 4;
const CORNER: i32 = 10;

struct Tray {
    app: adw::Application,
    settings: Settings,
    overlay: RefCell<Option<Overlay>>,
}

impl Tray {
    fn corner(&self) -> Corner {
        self.settings.get("corner").and_then(|c| Corner::ALL.into_iter().find(|x| x.id() == c)).unwrap_or(Corner::TopRight)
    }

    fn menu(&self) -> Vec<Entry> {
        let shown = self.overlay.borrow().is_some();
        let corners = Corner::ALL
            .into_iter()
            .enumerate()
            .map(|(i, c)| Entry::new(CORNER + i as i32, c.label()).mark(Mark::Radio(c == self.corner())))
            .collect();
        vec![
            Entry::new(OPEN, t("Open Gözcü")),
            Entry::separator(),
            Entry::new(GRAPH, t("Graph on the Screen")).mark(Mark::Check(shown)),
            Entry::new(PLACE, t("Position")).children(corners).enabled(shown),
            Entry::separator(),
            Entry::new(OFF, t("Turn Off Tray Mode")),
        ]
    }

    fn show_graph(&self, on: bool) {
        // Dropping the overlay also ends its sampling.
        *self.overlay.borrow_mut() = on.then(|| Overlay::new(&self.app, self.corner()));
    }

    fn clicked(&self, id: i32, token: Option<String>) {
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
                self.settings.set("graph", if on { "1" } else { "0" });
                self.show_graph(on);
            }
            OFF => {
                let app = self.app.clone();
                glib::spawn_future_local(async move {
                    // Fails harmlessly when started by hand without being installed.
                    let _ = gio::spawn_blocking(|| actions::systemctl(true, &["disable", UNIT])).await;
                    app.quit();
                });
            }
            _ => {
                if let Some(c) = Corner::ALL.get((id - CORNER) as usize) {
                    self.settings.set("corner", c.id());
                    if let Some(o) = &*self.overlay.borrow() {
                        o.place(*c);
                    }
                }
            }
        }
    }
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
        let tray = Rc::new(Tray { app: app.clone(), settings: Settings::load("tray.ini"), overlay: Default::default() });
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
