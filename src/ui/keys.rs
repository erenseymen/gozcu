//! Keyboard shortcuts: which key does what, and the dialog that changes it.
//! Only what differs from the defaults is stored, as `key-<id>`; an empty value means turned off.
use super::{Ctx, Settings};
use crate::i18n::{N_, t, tf};
use adw::prelude::*;
use gtk::{gdk, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub struct Bind {
    id: &'static str,
    title: &'static str,
    pub action: &'static str,
    defaults: &'static [&'static str],
    /// Works on the selected row, so only while the list has the focus.
    row: bool,
}

const fn bind(id: &'static str, title: &'static str, action: &'static str, defaults: &'static [&'static str], row: bool) -> Bind {
    Bind { id, title, action, defaults, row }
}

pub const FREEZE: usize = 1;
const DETAILS: usize = 4;
const BINDS: [Bind; 9] = [
    bind("search", N_("Search"), "win.search", &["<Control>f"], false),
    bind("freeze", N_("Pause or resume the display"), "win.freeze", &["<Control>p"], false),
    bind("overview", N_("Overview"), "win.page-overview", &["<Alt>1"], false),
    bind("list", N_("Apps & Processes"), "win.page-list", &["<Alt>2"], false),
    bind("details", N_("Details"), "win.details", &["Return"], true),
    bind("end", N_("End"), "win.end", &["Delete"], true),
    bind("kill", N_("Force quit"), "win.kill", &["<Shift>Delete"], true),
    bind("shortcuts", N_("Keyboard Shortcuts"), "win.shortcuts", &["<Control>question"], false),
    bind("close", N_("Close"), "window.close", &["<Control>w", "<Control>q"], false),
];

/// The keys of every entry of `BINDS`, in the same order.
type Map = Vec<Vec<String>>;

fn defaults(i: usize) -> Vec<String> {
    BINDS[i].defaults.iter().map(|s| s.to_string()).collect()
}

fn owner(map: &Map, accel: &str) -> Option<usize> {
    map.iter().position(|v| v.iter().any(|a| a == accel))
}

/// Gives entry `i` a single key, taking it away from whoever had it.
fn assign(map: &mut Map, i: usize, accel: &str) {
    for v in map.iter_mut() {
        v.retain(|a| a != accel);
    }
    map[i] = vec![accel.into()];
}

/// Entries that occupy a default key of `i` go back to their own defaults as well.
fn reset(map: &mut Map, i: usize) {
    map[i] = defaults(i);
    for a in defaults(i) {
        while let Some(j) = (0..map.len()).find(|&j| j != i && map[j].contains(&a)) {
            reset(map, j);
        }
    }
}

fn load(s: &Settings) -> Map {
    let canonical = |a: &str| {
        let (key, mods) = gtk::accelerator_parse(a)?;
        Some(gtk::accelerator_name(key, mods).to_string())
    };
    (0..BINDS.len())
        .map(|i| match s.get(&format!("key-{}", BINDS[i].id)) {
            Some(v) if v.trim().is_empty() => vec![],
            Some(v) => {
                let keys: Vec<String> = v.split_whitespace().filter_map(canonical).collect();
                if keys.is_empty() { defaults(i) } else { keys }
            }
            None => defaults(i),
        })
        .collect()
}

fn save(ctx: &Ctx, map: &Map) {
    let old = load(&ctx.settings);
    for (i, keys) in map.iter().enumerate().filter(|(i, keys)| old[*i] != **keys) {
        let name = format!("key-{}", BINDS[i].id);
        if *keys == defaults(i) {
            ctx.settings.unset(&name);
        } else {
            ctx.settings.set(&name, &keys.join(" "));
        }
    }
    apply(ctx);
}

/// A key that types or edits something. As an accelerator it would be swallowed in the search too.
fn plain(accel: &str) -> bool {
    gtk::accelerator_parse(accel).is_some_and(|(key, mods)| {
        !mods.intersects(command_mods()) && !(gdk::Key::F1..=gdk::Key::F35).contains(&key)
    })
}

fn command_mods() -> gdk::ModifierType {
    use gdk::ModifierType as M;
    M::CONTROL_MASK | M::ALT_MASK | M::SUPER_MASK | M::HYPER_MASK | M::META_MASK
}

/// Puts the current keys into effect.
pub fn apply(ctx: &Ctx) {
    let Some(app) = ctx.window.upgrade().and_then(|w| w.application()) else { return };
    for (b, keys) in BINDS.iter().zip(load(&ctx.settings)).filter(|(b, _)| !b.row) {
        // While a new key is being asked for, the old ones must not act.
        let keys: Vec<&str> = keys.iter().map(|s| s.as_str()).filter(|a| !ctx.capturing.get() && !plain(a)).collect();
        app.set_accels_for_action(b.action, &keys);
    }
    if let Some(f) = ctx.on_keys.get() {
        f();
    }
}

fn label(accel: &str) -> String {
    // GTK says "Return", keyboards say "Enter".
    gtk::accelerator_parse(accel).map(|(k, m)| gtk::accelerator_get_label(k, m).replace("Return", "Enter")).unwrap_or_default()
}

/// `text` followed by the key of entry `i`, if it has one.
pub fn hint(ctx: &Ctx, i: usize, text: &str) -> String {
    match load(&ctx.settings)[i].first() {
        Some(a) => format!("{text} ({})", label(a)),
        None => text.into(),
    }
}

fn is_enter(key: gdk::Key) -> bool {
    matches!(key, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter)
}

fn find(ctx: &Ctx, event: Option<gdk::Event>, row: bool) -> Option<&'static Bind> {
    let event = event?;
    let hit = |a: &String| {
        gtk::ShortcutTrigger::parse_string(a).is_some_and(|t| t.trigger(&event, false) == gdk::KeyMatch::Exact)
    };
    let map = load(&ctx.settings);
    BINDS.iter().zip(map).find(|(b, keys)| b.row == row && keys.iter().any(|a| (row || plain(a)) && hit(a))).map(|x| x.0)
}

/// Keys without Ctrl or Alt that work anywhere in the window except in a text field. Captured,
/// because the list page otherwise starts a search with whatever is typed.
pub fn install(ctx: &Rc<Ctx>, win: &adw::ApplicationWindow) {
    let k = gtk::EventControllerKey::new();
    k.set_propagation_phase(gtk::PropagationPhase::Capture);
    let c = ctx.clone();
    k.connect_key_pressed(move |k, _, _, _| {
        let Some(win) = k.widget().and_downcast::<gtk::Window>() else { return glib::Propagation::Proceed };
        let typing = gtk::prelude::GtkWindowExt::focus(&win).is_some_and(|f| f.is::<gtk::Editable>());
        if typing || c.capturing.get() {
            return glib::Propagation::Proceed;
        }
        let Some(b) = find(&c, k.current_event(), false) else { return glib::Propagation::Proceed };
        let _ = gtk::prelude::WidgetExt::activate_action(&win, b.action, None);
        glib::Propagation::Stop
    });
    win.add_controller(k);
}

/// Handles a key pressed on the list while a row is selected.
pub fn on_row(ctx: &Ctx, k: &gtk::EventControllerKey, key: gdk::Key, state: gdk::ModifierType) -> glib::Propagation {
    let hit = find(ctx, k.current_event(), true);
    let bare_enter = is_enter(key) && !state.intersects(command_mods() | gdk::ModifierType::SHIFT_MASK);
    if bare_enter && load(&ctx.settings)[DETAILS].iter().any(|a| a == "Return") {
        // The list opens the details of the focused row by itself.
        return glib::Propagation::Proceed;
    }
    let widget = k.widget();
    if let (Some(b), Some(w)) = (hit, &widget) {
        let _ = gtk::prelude::WidgetExt::activate_action(w, b.action, None);
        return glib::Propagation::Stop;
    }
    // Enter on a row would open the details although another key was chosen for that.
    let on_row = widget.and_then(|w| w.root()).and_then(|r| r.focus()).is_some_and(|f| f.css_name() == "row");
    if bare_enter && on_row { glib::Propagation::Stop } else { glib::Propagation::Proceed }
}

enum Pressed {
    /// Only a modifier so far.
    Nothing,
    Cancel,
    Off,
    Refused(String),
    Accel(String),
}

fn read(i: usize, key: gdk::Key, state: gdk::ModifierType) -> Pressed {
    use gdk::{Key, ModifierType as M};
    let mut mods = state & gtk::accelerator_get_default_mod_mask();
    let lower = if is_enter(key) { Key::Return } else { key.to_lower() };
    // Shift is part of the key when it picks another character ("?"), but not another case ("P").
    if lower == key && key.to_unicode().is_some_and(|c| !c.is_control() && !c.is_whitespace()) {
        mods.remove(M::SHIFT_MASK);
    }
    match lower {
        Key::Escape if mods.is_empty() => return Pressed::Cancel,
        Key::BackSpace if mods.is_empty() => return Pressed::Off,
        _ => {}
    }
    if !gtk::accelerator_valid(lower, mods) {
        return Pressed::Nothing;
    }
    let moves = matches!(
        lower,
        Key::Tab | Key::ISO_Left_Tab | Key::KP_Tab | Key::space | Key::Menu | Key::Escape | Key::BackSpace
            | Key::Left | Key::Right | Key::Up | Key::Down | Key::Home | Key::End | Key::Page_Up | Key::Page_Down
            | Key::KP_Left | Key::KP_Right | Key::KP_Up | Key::KP_Down
            | Key::KP_Home | Key::KP_End | Key::KP_Page_Up | Key::KP_Page_Down
    );
    let refused = (moves && !mods.intersects(command_mods()))
        || (lower == Key::Return && !mods.intersects(command_mods()) && i != DETAILS)
        // Opens the menu of the row.
        || (lower == Key::F10 && mods == M::SHIFT_MASK)
        // Editing text in the search.
        || (mods == M::CONTROL_MASK && matches!(lower, Key::a | Key::c | Key::v | Key::x | Key::z));
    if refused {
        Pressed::Refused(label(&gtk::accelerator_name(lower, mods)))
    } else {
        Pressed::Accel(gtk::accelerator_name(lower, mods).to_string())
    }
}

/// Asks for a new key for entry `i`.
fn ask(ctx: &Rc<Ctx>, i: usize, parent: &impl IsA<gtk::Widget>, changed: Rc<dyn Fn()>) {
    let d = adw::AlertDialog::new(
        Some(&t(BINDS[i].title)),
        Some(&t("Press the new shortcut. Backspace turns the shortcut off, Esc cancels.")),
    );
    d.add_response("cancel", &t("Cancel"));
    d.set_close_response("cancel");
    ctx.capturing.set(true);
    apply(ctx);

    // A key that belongs to something else and waits for a confirmation.
    let taken: Rc<RefCell<Option<String>>> = Default::default();
    let done = Rc::new(Cell::new(false));
    let give = {
        let (c, done) = (ctx.clone(), done.clone());
        Rc::new(move |accel: Option<&str>| {
            done.set(true);
            let mut map = load(&c.settings);
            match accel {
                Some(a) => assign(&mut map, i, a),
                None => map[i].clear(),
            }
            save(&c, &map);
            changed();
        })
    };
    let k = gtk::EventControllerKey::new();
    k.set_propagation_phase(gtk::PropagationPhase::Capture);
    let (c, g, tk, weak) = (ctx.clone(), give.clone(), taken.clone(), d.downgrade());
    k.connect_key_pressed(move |_, key, _, state| {
        let Some(d) = weak.upgrade().filter(|_| !done.get()) else { return glib::Propagation::Stop };
        let waiting = tk.borrow().clone();
        if let (Some(a), true) = (waiting, is_enter(key)) {
            g(Some(&a));
            d.close();
            return glib::Propagation::Stop;
        }
        match read(i, key, state) {
            Pressed::Nothing => {}
            Pressed::Cancel => drop(d.close()),
            Pressed::Off => {
                g(None);
                d.close();
            }
            Pressed::Refused(name) => {
                if tk.take().is_some() {
                    d.remove_response("replace");
                }
                d.set_body(&tf("{} is needed for something else. Press another shortcut.", &[&name]));
            }
            Pressed::Accel(a) => match owner(&load(&c.settings), &a).filter(|&o| o != i) {
                Some(o) => {
                    d.set_body(&tf("{} is already the shortcut for “{}”.", &[&label(&a), &t(BINDS[o].title)]));
                    if tk.replace(Some(a)).is_none() {
                        d.add_response("replace", &t("Replace"));
                        d.set_response_appearance("replace", adw::ResponseAppearance::Suggested);
                    }
                }
                None => {
                    g(Some(&a));
                    d.close();
                }
            },
        }
        glib::Propagation::Stop
    });
    d.add_controller(k);
    d.connect_response(Some("replace"), move |_, _| {
        if let Some(a) = taken.take() {
            give(Some(&a));
        }
    });
    let c = ctx.clone();
    d.connect_closed(move |_| {
        c.capturing.set(false);
        apply(&c);
    });
    d.present(Some(parent));
}

pub fn dialog(ctx: &Rc<Ctx>) {
    let Some(win) = ctx.window.upgrade() else { return };
    let toasts = adw::ToastOverlay::new();
    let all = gtk::Button::builder().label(t("Reset All")).tooltip_text(t("Return every shortcut to its default")).build();
    let group = adw::PreferencesGroup::builder().description(t("Click a shortcut to change it")).build();
    let rows: Rc<Vec<(adw::ActionRow, gtk::Label, gtk::Button)>> = Rc::new(
        BINDS
            .iter()
            .map(|b| {
                let r = adw::ActionRow::builder().title(t(b.title)).use_markup(false).activatable(true).build();
                let undo = gtk::Button::builder()
                    .icon_name("edit-undo-symbolic")
                    .tooltip_text(t("Reset to Default"))
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                let keys = gtk::Label::builder().css_classes(["dim-label"]).build();
                r.add_suffix(&undo);
                r.add_suffix(&keys);
                group.add(&r);
                (r, keys, undo)
            })
            .collect(),
    );
    let refresh: Rc<dyn Fn()> = {
        let (c, all) = (ctx.clone(), all.clone());
        let widgets: Vec<_> = rows.iter().map(|(_, l, u)| (l.clone(), u.clone())).collect();
        Rc::new(move || {
            let mut any = false;
            for (i, keys) in load(&c.settings).iter().enumerate() {
                let (l, undo) = &widgets[i];
                let names: Vec<String> = keys.iter().map(|a| label(a)).collect();
                l.set_label(&if names.is_empty() { t("Off") } else { names.join(" / ") });
                let changed = *keys != defaults(i);
                undo.set_visible(changed);
                any |= changed;
            }
            all.set_sensitive(any);
        })
    };
    refresh();
    for (i, (r, _, undo)) in rows.iter().enumerate() {
        let (c, f) = (ctx.clone(), refresh.clone());
        r.connect_activated(move |r| ask(&c, i, r, f.clone()));
        let (c, f, row) = (ctx.clone(), refresh.clone(), r.downgrade());
        undo.connect_clicked(move |_| {
            // The button is about to disappear and must not take the focus with it.
            if let Some(r) = row.upgrade() {
                r.grab_focus();
            }
            let mut map = load(&c.settings);
            reset(&mut map, i);
            save(&c, &map);
            f();
        });
    }
    let (c, f, over) = (ctx.clone(), refresh, toasts.downgrade());
    all.connect_clicked(move |_| {
        let old = load(&c.settings);
        save(&c, &(0..BINDS.len()).map(defaults).collect());
        f();
        let toast = adw::Toast::builder().title(t("All shortcuts are back to their defaults")).button_label(t("Undo")).build();
        let (c, f) = (c.clone(), f.clone());
        toast.connect_button_clicked(move |_| {
            save(&c, &old);
            f();
        });
        if let Some(o) = over.upgrade() {
            o.add_toast(toast);
        }
    });

    let fixed = adw::PreferencesGroup::builder().title(t("Fixed")).build();
    for (k, s) in [
        ("← →", t("Collapse or expand a row; move through time on a chart")),
        ("Shift+F10", t("Menu of the selected row")),
    ] {
        let r = adw::ActionRow::builder().title(s).build();
        r.add_suffix(&gtk::Label::builder().label(k).css_classes(["dim-label"]).build());
        fixed.add(&r);
    }
    let page = adw::PreferencesPage::new();
    page.add(&group);
    page.add(&fixed);
    toasts.set_child(Some(&page));
    let bar = adw::HeaderBar::new();
    bar.pack_start(&all);
    let v = adw::ToolbarView::builder().content(&toasts).build();
    v.add_top_bar(&bar);
    adw::Dialog::builder()
        .title(t("Keyboard Shortcuts"))
        .content_width(480)
        .content_height(680)
        .child(&v)
        .build()
        .present(Some(&win));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(id: &str) -> usize {
        BINDS.iter().position(|b| b.id == id).unwrap()
    }

    fn all() -> Map {
        (0..BINDS.len()).map(defaults).collect()
    }

    #[test]
    fn a_key_has_one_owner() {
        assert_eq!((at("freeze"), at("details")), (FREEZE, DETAILS));
        let mut seen: Vec<_> = BINDS.iter().flat_map(|b| b.defaults).collect();
        seen.sort();
        let n = seen.len();
        seen.dedup();
        assert_eq!(seen.len(), n);

        let mut m = all();
        assign(&mut m, at("search"), "<Control>q");
        assert_eq!(m[at("search")], ["<Control>q"]);
        assert_eq!(m[at("close")], ["<Control>w"]);
    }

    #[test]
    fn reset_takes_the_default_back() {
        let mut m = all();
        assign(&mut m, at("search"), "<Control>p");
        assign(&mut m, at("end"), "<Control>f");
        assert!(m[FREEZE].is_empty());
        reset(&mut m, FREEZE);
        assert_eq!(m, all());

        assign(&mut m, at("search"), "<Control>k");
        assign(&mut m, at("list"), "<Control>l");
        reset(&mut m, at("search"));
        assert_eq!(m[at("search")], ["<Control>f"]);
        assert_eq!(m[at("list")], ["<Control>l"]);
    }
}
