pub mod chart;
mod details;
mod devices;
mod list;
mod ops;
mod overview;

use crate::collect::{self, Cmd, Snapshot};
use crate::i18n::{t, tf};
use crate::model::{self, Group, History, Key, Resolver};
use crate::{APP_ID, actions, daemon, tray};
use adw::prelude::*;
use chart::Chart;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

/// Shared by every page. One instance per window.
pub struct Ctx {
    pub snap: RefCell<Rc<Snapshot>>,
    pub groups: RefCell<Rc<Vec<Group>>>,
    pub hist: RefCell<History>,
    pub cursor: Cell<Option<f64>>,
    pub pinned: Cell<bool>,
    cursor_areas: RefCell<Vec<glib::WeakRef<gtk::DrawingArea>>>,
    on_cursor: RefCell<Vec<Box<dyn Fn()>>>,
    pub window: glib::WeakRef<adw::ApplicationWindow>,
    pub toasts: adw::ToastOverlay,
    pub settings: Settings,
    cmd: mpsc::Sender<Cmd>,
    /// The user changed something, so process states on a frozen display are out of date.
    acted: Cell<bool>,
    list: OnceCell<Rc<list::ProcList>>,
    show: OnceCell<Box<dyn Fn(&str)>>,
}

impl Ctx {
    pub fn set_cursor(&self, v: Option<f64>, pinned: bool) {
        self.cursor.set(v);
        self.pinned.set(pinned && v.is_some());
        for a in self.cursor_areas.borrow().iter().filter_map(|a| a.upgrade()) {
            a.queue_draw();
        }
        for f in self.on_cursor.borrow().iter() {
            f();
        }
    }

    pub fn toast(&self, s: &str) {
        self.toasts.add_toast(adw::Toast::builder().title(s).use_markup(false).build());
    }

    pub fn group(&self, k: &Key) -> Option<Group> {
        self.groups.borrow().iter().find(|g| g.key == *k).cloned()
    }

    pub fn refresh_soon(&self) {
        self.acted.set(true);
        let _ = self.cmd.send(Cmd::Now);
    }

    /// Jump to an entry of the list, wherever the request came from.
    pub fn reveal(&self, k: &Key) {
        if let (Some(show), Some(l)) = (self.show.get(), self.list.get()) {
            show("list");
            l.reveal(k);
        }
    }
}

/// A plain key file: no schema to install, so the binary works from anywhere.
pub struct Settings {
    file: RefCell<glib::KeyFile>,
    path: std::path::PathBuf,
}

impl Settings {
    pub fn load(file: &str) -> Self {
        let path = glib::user_config_dir().join("gozcu").join(file);
        let file = glib::KeyFile::new();
        let _ = file.load_from_file(&path, glib::KeyFileFlags::NONE);
        Settings { file: RefCell::new(file), path }
    }
    pub fn get(&self, k: &str) -> Option<String> {
        self.file.borrow().string("main", k).ok().map(|s| s.to_string())
    }
    pub fn int(&self, k: &str, default: i32) -> i32 {
        self.get(k).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
    pub fn set(&self, k: &str, v: &str) {
        self.file.borrow().set_string("main", k, v);
        if let Some(d) = self.path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Err(e) = self.file.borrow().save_to_file(&self.path) {
            eprintln!("gozcu: cannot save settings: {e}");
        }
    }
}

pub trait Page {
    fn root(&self) -> gtk::Widget;
    fn update(&self, ctx: &Rc<Ctx>);
}

struct SideRow {
    row: gtk::ListBoxRow,
    value: gtk::Label,
    spark: Option<Chart>,
    text: Box<dyn Fn(&Snapshot) -> String>,
}

/// What keeps being recorded behind a frozen display.
struct Live {
    hist: History,
    snap: Rc<Snapshot>,
    groups: Rc<Vec<Group>>,
}

struct Window {
    ctx: Rc<Ctx>,
    /// Set while the display is frozen; `ctx` then holds the moment being shown.
    live: RefCell<Option<Live>>,
    resolver: RefCell<Rc<Resolver>>,
    stack: gtk::Stack,
    side: gtk::ListBox,
    pages: RefCell<HashMap<String, Rc<dyn Page>>>,
    rows: RefCell<Vec<(String, SideRow)>>,
    title: adw::NavigationPage,
    split: adw::NavigationSplitView,
}

fn side_row(icon: &str, title: &str, spark: Option<Chart>, text: Box<dyn Fn(&Snapshot) -> String>) -> SideRow {
    let b = gtk::Box::builder().spacing(12).margin_top(6).margin_bottom(6).build();
    b.append(&gtk::Image::from_icon_name(icon));
    let v = gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).valign(gtk::Align::Center).build();
    let ellipsize = gtk::pango::EllipsizeMode::End;
    v.append(&gtk::Label::builder().label(title).xalign(0.0).ellipsize(ellipsize).build());
    let value = gtk::Label::builder()
        .xalign(0.0)
        .ellipsize(ellipsize)
        .css_classes(["caption", "dim-label", "numeric"])
        .visible(false)
        .build();
    v.append(&value);
    b.append(&v);
    if let Some(s) = &spark {
        s.area.set_valign(gtk::Align::Center);
        b.append(&s.area);
    }
    let row = gtk::ListBoxRow::builder().child(&b).build();
    row.set_tooltip_text(Some(title));
    SideRow { row, value, spark, text }
}

impl Window {
    fn show(&self, id: &str) {
        if let Some((_, r)) = self.rows.borrow().iter().find(|r| r.0 == id) {
            self.side.select_row(Some(&r.row));
        }
        self.split.set_show_content(true);
    }

    fn add(&self, id: &str, title: &str, icon: &str, spark: Option<Chart>, text: Box<dyn Fn(&Snapshot) -> String>, page: Rc<dyn Page>) {
        let r = side_row(icon, title, spark, text);
        self.side.append(&r.row);
        self.stack.add_titled(&page.root(), Some(id), title);
        self.pages.borrow_mut().insert(id.into(), page);
        self.rows.borrow_mut().push((id.into(), r));
    }

    /// Adds pages for hardware that appeared and drops those that went away.
    fn sync_devices(&self) {
        let snap = self.ctx.snap.borrow().clone();
        let want = devices::list(&snap);
        let have: Vec<String> = self.rows.borrow().iter().skip(2).map(|r| r.0.clone()).collect();
        if have.iter().eq(want.iter().map(|d| &d.id)) {
            return;
        }
        let current = self.stack.visible_child_name().map(|s| s.to_string());
        for id in have {
            let i = self.rows.borrow().iter().position(|r| r.0 == id);
            if let Some(i) = i {
                let (_, r) = self.rows.borrow_mut().remove(i);
                self.side.remove(&r.row);
            }
            if let Some(p) = self.pages.borrow_mut().remove(&id) {
                self.stack.remove(&p.root());
            }
        }
        for d in want {
            let spark = Chart::spark(&self.ctx, d.spark, d.scale);
            let page = devices::page(&self.ctx, &d.kind);
            self.add(&d.id, &d.title, d.icon, Some(spark), d.text, page);
        }
        let known = current.filter(|c| self.pages.borrow().contains_key(c));
        self.show_quiet(known.as_deref().unwrap_or("overview"));
    }

    fn show_quiet(&self, id: &str) {
        let row = self.rows.borrow().iter().find(|r| r.0 == id).map(|r| r.1.row.clone());
        self.side.select_row(row.as_ref());
    }

    /// Stops or restarts everything that moves. Returns whether the display is frozen now.
    fn toggle_freeze(&self) -> bool {
        let ctx = &self.ctx;
        if let Some(l) = self.live.take() {
            *ctx.hist.borrow_mut() = l.hist;
            *ctx.snap.borrow_mut() = l.snap;
            *ctx.groups.borrow_mut() = l.groups;
            self.sync_devices();
            self.redraw();
            ctx.refresh_soon();
            return false;
        }
        // Nothing to look at before the first sample.
        if ctx.snap.borrow().procs.is_empty() {
            return false;
        }
        ctx.acted.set(false);
        *self.live.borrow_mut() = Some(Live {
            hist: ctx.hist.borrow().clone(),
            snap: ctx.snap.borrow().clone(),
            groups: ctx.groups.borrow().clone(),
        });
        true
    }

    fn record_behind(&self, live: &mut Live, s: Snapshot) {
        let ctx = &self.ctx;
        let groups = model::groups(&s, &self.resolver.borrow());
        std::mem::swap(&mut *ctx.hist.borrow_mut(), &mut live.hist);
        ctx.hist.borrow_mut().record(&s, &groups);
        details::record(ctx, &s);
        std::mem::swap(&mut *ctx.hist.borrow_mut(), &mut live.hist);
        if ctx.acted.take() {
            // Pausing or resuming a process must flip its button and badge even now.
            let states: HashMap<_, _> = s.procs.iter().map(|p| ((p.pid, p.start), p.state)).collect();
            let mut shown = Snapshot::clone(&ctx.snap.borrow());
            for p in &mut shown.procs {
                p.state = states.get(&(p.pid, p.start)).copied().unwrap_or(p.state);
            }
            *ctx.snap.borrow_mut() = Rc::new(shown);
            self.redraw();
        }
        live.snap = Rc::new(s);
        live.groups = Rc::new(groups);
    }

    fn on_sample(&self, s: Snapshot) {
        if let Some(live) = self.live.borrow_mut().as_mut() {
            return self.record_behind(live, s);
        }
        let groups = model::groups(&s, &self.resolver.borrow());
        self.ctx.hist.borrow_mut().record(&s, &groups);
        details::record(&self.ctx, &s);
        *self.ctx.snap.borrow_mut() = Rc::new(s);
        *self.ctx.groups.borrow_mut() = Rc::new(groups);
        let hidden = self.ctx.window.upgrade().is_none_or(|w| w.is_suspended());
        if !hidden {
            self.sync_devices();
            self.redraw();
        }
    }

    fn redraw(&self) {
        let snap = self.ctx.snap.borrow().clone();
        for (_, r) in self.rows.borrow().iter() {
            let s = (r.text)(&snap);
            r.value.set_visible(!s.is_empty());
            r.value.set_label(&s);
            if let Some(c) = &r.spark {
                c.update();
            }
        }
        let page = self.stack.visible_child_name().and_then(|n| self.pages.borrow().get(n.as_str()).cloned());
        if let Some(p) = page {
            p.update(&self.ctx);
        }
    }
}

pub fn build(app: &adw::Application) {
    let css = gtk::CssProvider::new();
    css.load_from_string(include_str!("style.css"));
    gtk::style_context_add_provider_for_display(
        &gdk::Display::default().expect("display"),
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );

    let settings = Settings::load("settings.ini");
    let win = adw::ApplicationWindow::builder()
        .application(app)
        .title(t("Gözcü"))
        .icon_name(APP_ID)
        .default_width(settings.int("width", 1120))
        .default_height(settings.int("height", 760))
        .width_request(360)
        .height_request(300)
        .build();
    let (cmd, cmd_rx) = mpsc::channel();
    let (tx, rx) = async_channel::bounded(2);
    let every = Duration::from_secs(settings.int("interval", 2).clamp(1, 60) as u64);
    std::thread::Builder::new()
        .name("collector".into())
        .spawn(move || collect::run(collect::Collector::new(true), cmd_rx, tx, every))
        .expect("spawn collector");

    let toasts = adw::ToastOverlay::new();
    let ctx = Rc::new(Ctx {
        snap: Default::default(),
        groups: Default::default(),
        hist: Default::default(),
        cursor: Cell::new(None),
        pinned: Cell::new(false),
        cursor_areas: Default::default(),
        on_cursor: Default::default(),
        window: win.downgrade(),
        toasts: toasts.clone(),
        settings,
        cmd,
        acted: Cell::new(false),
        list: OnceCell::new(),
        show: OnceCell::new(),
    });

    let side = gtk::ListBox::builder().css_classes(["navigation-sidebar"]).build();
    let side_view = adw::ToolbarView::builder()
        .content(&gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&side).build())
        .build();
    let state = adw::WindowTitle::new(&t("Gözcü"), &t("Live"));
    let side_bar = adw::HeaderBar::builder().title_widget(&state).build();
    let freeze = gtk::Button::builder().action_name("win.freeze").build();
    side_bar.pack_start(&freeze);
    let menu = gio::Menu::new();
    let speed = gio::Menu::new();
    for s in [1, 2, 5] {
        speed.append(Some(&tf("Every {} s", &[&s.to_string()])), Some(&format!("win.interval::{s}")));
    }
    menu.append_submenu(Some(&t("Update Speed")), &speed);
    menu.append(Some(&t("Keep Recording in the Background")), Some("win.background"));
    menu.append(Some(&t("Tray Icon and Graph on the Screen")), Some("win.tray"));
    let m2 = gio::Menu::new();
    m2.append(Some(&t("Keyboard Shortcuts")), Some("win.shortcuts"));
    m2.append(Some(&t("About Gözcü")), Some("win.about"));
    menu.append_section(None, &m2);
    side_bar.pack_end(
        &gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .menu_model(&menu)
            .primary(true)
            .tooltip_text(t("Main Menu"))
            .build(),
    );
    side_view.add_top_bar(&side_bar);

    let stack = gtk::Stack::builder().vhomogeneous(false).hhomogeneous(false).build();
    // At the bottom, so that nothing moves away from under the pointer when it appears.
    let banner = adw::Banner::builder()
        .title(t("The display is paused, recording continues"))
        .button_label(t("Resume (P)"))
        .css_classes(["frozen"])
        .action_name("win.freeze")
        .build();
    let framed = adw::ToolbarView::builder().content(&stack).build();
    framed.add_bottom_bar(&banner);
    let content = adw::NavigationPage::builder().title(t("Overview")).child(&framed).build();
    let split = adw::NavigationSplitView::builder()
        .sidebar(&adw::NavigationPage::builder().title(t("Gözcü")).child(&side_view).build())
        .content(&content)
        .min_sidebar_width(230.0)
        .max_sidebar_width(280.0)
        .build();
    toasts.set_child(Some(&split));
    win.set_content(Some(&toasts));
    let bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        700.0,
        adw::LengthUnit::Sp,
    ));
    bp.add_setter(&split, "collapsed", Some(&true.to_value()));
    win.add_breakpoint(bp);

    let w = Rc::new(Window {
        ctx: ctx.clone(),
        live: Default::default(),
        resolver: RefCell::new(Rc::new(Resolver::new())),
        stack,
        side: side.clone(),
        pages: Default::default(),
        rows: Default::default(),
        title: content,
        split,
    });
    w.add("overview", &t("Overview"), "view-grid-symbolic", None, Box::new(|_| String::new()), overview::new(&ctx));
    let list = list::ProcList::new(&ctx);
    let _ = ctx.list.set(list.clone());
    w.add(
        "list",
        &t("Apps & Processes"),
        "view-list-bullet-symbolic",
        None,
        Box::new(|s| tf("{} processes", &[&s.procs.len().to_string()])),
        list,
    );
    let weak = Rc::downgrade(&w);
    let _ = ctx.show.set(Box::new(move |id| {
        if let Some(w) = weak.upgrade() {
            w.show(id);
        }
    }));
    // A divider between the two general pages and the hardware.
    side.set_header_func(|row, _| {
        if row.index() == 2 && row.header().is_none() {
            row.set_header(Some(&gtk::Separator::builder().margin_top(6).margin_bottom(6).build()));
        }
    });

    let weak = Rc::downgrade(&w);
    side.connect_row_selected(move |_, row| {
        let (Some(w), Some(row)) = (weak.upgrade(), row) else { return };
        let id = w.rows.borrow().iter().find(|r| r.1.row == *row).map(|r| r.0.clone());
        if let Some(id) = id {
            w.stack.set_visible_child_name(&id);
            if let Some(c) = w.stack.visible_child() {
                w.title.set_title(&w.stack.page(&c).title().unwrap_or_default());
            }
            w.redraw();
        }
    });
    let weak = Rc::downgrade(&w);
    side.connect_row_activated(move |_, _| {
        if let Some(w) = weak.upgrade() {
            w.split.set_show_content(true);
        }
    });
    w.show_quiet("overview");

    // Newly installed applications get their names and icons without a restart.
    let monitor = gio::AppInfoMonitor::get();
    let weak = Rc::downgrade(&w);
    monitor.connect_changed(move |_| {
        if let Some(w) = weak.upgrade() {
            *w.resolver.borrow_mut() = Rc::new(Resolver::new());
        }
    });

    // Keep recording while hidden so the past can be inspected later, just less often.
    let (c, base) = (ctx.clone(), Rc::new(Cell::new(every)));
    let b = base.clone();
    let weak = Rc::downgrade(&w);
    win.connect_suspended_notify(move |win| {
        let hidden = win.is_suspended();
        let _ = c.cmd.send(Cmd::Interval(if hidden { b.get().max(Duration::from_secs(10)) } else { b.get() }));
        if let (false, Some(w)) = (hidden, weak.upgrade()) {
            c.refresh_soon();
            w.redraw();
        }
    });

    let act = gio::SimpleAction::new_stateful(
        "interval",
        Some(glib::VariantTy::STRING),
        &every.as_secs().to_string().to_variant(),
    );
    let c = ctx.clone();
    act.connect_activate(move |a, v| {
        let Some(s) = v.and_then(|v| v.get::<String>()) else { return };
        base.set(Duration::from_secs(s.parse().unwrap_or(2)));
        let _ = c.cmd.send(Cmd::Interval(base.get()));
        c.settings.set("interval", &s);
        a.set_state(&s.to_variant());
    });
    win.add_action(&act);
    service_action(&ctx, &win, "background", "gozcu.service", [
        t("From now on, the last 10 minutes are there when you open Gözcü"),
        t("Gözcü no longer records in the background"),
    ]);
    service_action(&ctx, &win, "tray", tray::UNIT, [
        t("The tray icon has more options for the graph"),
        t("The tray icon and the graph are gone"),
    ]);
    let show_state = move |frozen: bool| {
        state.set_subtitle(&if frozen { t("Paused") } else { t("Live") });
        freeze.set_icon_name(if frozen { "media-playback-start-symbolic" } else { "media-playback-pause-symbolic" });
        freeze.set_tooltip_text(Some(&if frozen { t("Resume the display (P)") } else { t("Pause the display (P)") }));
        banner.set_revealed(frozen);
    };
    show_state(false);
    let weak = Rc::downgrade(&w);
    simple(&win, "freeze", move |_| {
        if let Some(w) = weak.upgrade() {
            show_state(w.toggle_freeze());
        }
    });
    // Not an accelerator: that would swallow every "p" typed into the search. Captured,
    // because the list otherwise starts a search with whatever is typed on it.
    let k = gtk::EventControllerKey::new();
    k.set_propagation_phase(gtk::PropagationPhase::Capture);
    k.connect_key_pressed(|k, key, _, state| {
        let modified = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK;
        let Some(win) = k.widget().and_downcast::<gtk::Window>() else { return glib::Propagation::Proceed };
        let typing = gtk::prelude::GtkWindowExt::focus(&win).is_some_and(|f| f.is::<gtk::Editable>());
        if key.to_lower() != gdk::Key::p || state.intersects(modified) || typing {
            return glib::Propagation::Proceed;
        }
        let _ = gtk::prelude::WidgetExt::activate_action(&win, "win.freeze", None);
        glib::Propagation::Stop
    });
    win.add_controller(k);
    simple(&win, "about", about);
    simple(&win, "shortcuts", shortcuts);
    for (i, id) in ["overview", "list"].into_iter().enumerate() {
        let weak = Rc::downgrade(&w);
        simple(&win, &format!("page-{id}"), move |_| {
            if let Some(w) = weak.upgrade() {
                w.show(id);
            }
        });
        app.set_accels_for_action(&format!("win.page-{id}"), &[&format!("<Alt>{}", i + 1)]);
    }
    app.set_accels_for_action("win.shortcuts", &["<Control>question"]);
    app.set_accels_for_action("window.close", &["<Control>w", "<Control>q"]);
    ops::install(&ctx, &win);
    #[cfg(debug_assertions)]
    debug_actions(&w, &win);

    let c = ctx.clone();
    win.connect_close_request(move |w| {
        let (ww, h) = w.default_size();
        c.settings.set("width", &ww.to_string());
        c.settings.set("height", &h.to_string());
        glib::Propagation::Proceed
    });

    glib::spawn_future_local(async move {
        let mut past = gio::spawn_blocking(daemon::fetch).await.ok().flatten().and_then(History::from_bytes);
        while let Ok(s) = rx.recv().await {
            // Only together with a sample: the pages expect one next to the history.
            if let Some(h) = past.take() {
                *w.ctx.hist.borrow_mut() = h;
            }
            w.on_sample(*s);
        }
    });
    win.present();
}

/// A menu entry that turns one of our systemd services on and off.
fn service_action(ctx: &Rc<Ctx>, win: &adw::ApplicationWindow, name: &str, unit: &'static str, says: [String; 2]) {
    let act = gio::SimpleAction::new_stateful(name, None, &false.to_variant());
    act.set_enabled(false);
    let c = ctx.clone();
    let [on_text, off_text] = says;
    act.connect_activate(move |a, _| {
        let on = !a.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
        let (a, c) = (a.clone(), c.clone());
        let done = if on { on_text.clone() } else { off_text.clone() };
        a.set_enabled(false);
        glib::spawn_future_local(async move {
            let verb = if on { "enable" } else { "disable" };
            let r = gio::spawn_blocking(move || actions::systemctl(true, &[verb, "--now", unit])).await;
            match r.unwrap_or_else(|_| Err("panic".into())) {
                Ok(()) => {
                    a.set_state(&on.to_variant());
                    c.toast(&done);
                }
                Err(e) => c.toast(&tf("Could not change the setting: {}", &[&e])),
            }
            a.set_enabled(true);
        });
    });
    win.add_action(&act);
    // Asked again whenever the window gets the focus: the tray can turn itself off.
    let a = act.clone();
    let refresh = move || {
        let a = a.clone();
        glib::spawn_future_local(async move {
            let on = gio::spawn_blocking(move || actions::systemctl(true, &["is-enabled", unit]).is_ok()).await;
            a.set_state(&on.unwrap_or(false).to_variant());
            a.set_enabled(true);
        });
    };
    refresh();
    win.connect_is_active_notify(move |w| {
        if w.is_active() {
            refresh();
        }
    });
}

pub fn simple(win: &adw::ApplicationWindow, name: &str, f: impl Fn(&adw::ApplicationWindow) + 'static) {
    let a = gio::SimpleAction::new(name, None);
    let weak = win.downgrade();
    a.connect_activate(move |_, _| {
        if let Some(w) = weak.upgrade() {
            f(&w);
        }
    });
    win.add_action(&a);
}

fn about(win: &adw::ApplicationWindow) {
    adw::AboutDialog::builder()
        .application_name(t("Gözcü"))
        .application_icon(APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .license_type(gtk::License::Gpl30)
        // No comments: with them, the website moves from its own row into a Details page.
        .website("https://github.com/erenseymen/gozcu")
        .issue_url("https://github.com/erenseymen/gozcu/issues")
        .build()
        .present(Some(win));
}

fn shortcuts(win: &adw::ApplicationWindow) {
    let page = adw::PreferencesPage::new();
    let g = adw::PreferencesGroup::new();
    for (k, s) in [
        ("Ctrl+F", t("Search")),
        ("P", t("Pause or resume the display")),
        ("Alt+1 / Alt+2", t("Overview / list")),
        ("← →", t("Collapse or expand a row; move through time on a chart")),
        ("Enter", t("Details")),
        ("Delete", t("End")),
        ("Shift+Delete", t("Force quit")),
        ("Ctrl+W", t("Close")),
    ] {
        let r = adw::ActionRow::builder().title(s).build();
        r.add_suffix(&gtk::Label::builder().label(k).css_classes(["dim-label"]).build());
        g.add(&r);
    }
    page.add(&g);
    let v = adw::ToolbarView::builder().content(&page).build();
    v.add_top_bar(&adw::HeaderBar::new());
    adw::Dialog::builder()
        .title(t("Keyboard Shortcuts"))
        .content_width(440)
        .content_height(540)
        .child(&v)
        .build()
        .present(Some(win));
}

/// Scriptable over D-Bus for tests: screenshots, page switches and list selection.
#[cfg(debug_assertions)]
fn debug_actions(w: &Rc<Window>, win: &adw::ApplicationWindow) {
    let add = |name: &str, f: Box<dyn Fn(&str)>| {
        let a = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
        a.connect_activate(move |_, v| f(&v.and_then(|v| v.get::<String>()).unwrap_or_default()));
        win.application().unwrap().add_action(&a);
    };
    let weak = win.downgrade();
    add("shot", Box::new(move |path| {
        let win = weak.upgrade().unwrap();
        let p = gtk::WidgetPaintable::new(Some(&win));
        let s = gtk::Snapshot::new();
        p.snapshot(&s, win.width() as f64, win.height() as f64);
        let tex = win.renderer().unwrap().render_texture(s.to_node().unwrap(), None);
        tex.save_to_png(path).unwrap();
    }));
    let c = w.clone();
    add("page", Box::new(move |id| c.show(id)));
    let c = w.ctx.clone();
    add("cursor", Box::new(move |ago| {
        let now = c.hist.borrow().now;
        c.set_cursor(ago.parse().ok().map(|a: f64| now - a), true);
    }));
    let c = w.ctx.clone();
    add("query", Box::new(move |q| c.list.get().unwrap().set_query(q)));
    let c = w.ctx.clone();
    add("select", Box::new(move |n| c.list.get().unwrap().select_named(n)));
    let c = w.ctx.clone();
    add("dump", Box::new(move |path| std::fs::write(path, c.list.get().unwrap().dump()).unwrap()));
    // Opens the menu of the selected row and saves a picture of it.
    let c = w.ctx.clone();
    add("menu", Box::new(move |path| c.list.get().unwrap().shoot_menu(path.into())));
    let weak = win.downgrade();
    add("win", Box::new(move |a| {
        let _ = gtk::prelude::WidgetExt::activate_action(&weak.upgrade().unwrap(), a, None);
    }));
    // "Title=index" picks an entry of a combo row in the open dialog.
    let weak = win.downgrade();
    add("combo", Box::new(move |a| {
        let (title, i) = a.split_once('=').unwrap();
        let mut todo: Vec<gtk::Widget> = weak.upgrade().unwrap().visible_dialog().and_upcast().into_iter().collect();
        while let Some(w) = todo.pop() {
            if let Some(c) = w.downcast_ref::<adw::ComboRow>().filter(|c| c.title() == title) {
                c.set_selected(i.parse().unwrap());
            }
            let mut c = w.first_child();
            while let Some(x) = c {
                c = x.next_sibling();
                todo.push(x);
            }
        }
    }));
    let weak = win.downgrade();
    add("close-dialog", Box::new(move |_| {
        if let Some(d) = weak.upgrade().unwrap().visible_dialog() {
            d.force_close();
        }
    }));
    let weak = win.downgrade();
    add("priority", Box::new(move |n| {
        let _ = gtk::prelude::WidgetExt::activate_action(&weak.upgrade().unwrap(), "win.priority", Some(&n.to_variant()));
    }));
    let weak = win.downgrade();
    add("respond", Box::new(move |r| {
        if let Some(d) = weak.upgrade().unwrap().visible_dialog().and_downcast::<adw::AlertDialog>() {
            let r = r.to_string();
            d.emit_by_name::<()>("response", &[&r]);
            d.force_close();
        }
    }));
}
