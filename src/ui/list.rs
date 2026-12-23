use super::filter::Filter;
use super::{Ctx, Page};
use crate::actions;
use crate::collect::{self, proc::Proc};
use crate::fmt;
use crate::i18n::{t, tf};
use crate::model::{Key, Kind, Usage};
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Row {
    pub key: Key,
    pub depth: u32,
    pub expandable: bool,
    pub expanded: bool,
    pub name: Rc<str>,
    pub note: String,
    pub icon: Option<gio::Icon>,
    /// Of a row that others hang below: including all of them, whether they are shown or not.
    pub usage: Usage,
    pub io_known: bool,
    pub pid: Option<u32>,
    pub user: Rc<str>,
    /// In clock ticks since boot; for a group, that of its oldest process.
    pub start: u64,
    pub paused: bool,
    pub limited: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Apps,
    Services,
    Processes,
    Tree,
}

const MODES: [(Mode, &str); 4] =
    [(Mode::Apps, "apps"), (Mode::Services, "services"), (Mode::Processes, "processes"), (Mode::Tree, "tree")];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Col {
    Name,
    Cpu,
    Mem,
    Disk,
    Gpu,
    Swap,
    Vram,
    Read,
    Write,
    Threads,
    User,
    Started,
    Pid,
}

const COLS: [(Col, &str, bool); 13] = [
    (Col::Name, "name", true),
    (Col::Cpu, "cpu", true),
    (Col::Mem, "mem", true),
    (Col::Disk, "disk", true),
    (Col::Gpu, "gpu", true),
    (Col::Vram, "vram", false),
    (Col::Swap, "swap", false),
    (Col::Read, "read", false),
    (Col::Write, "write", false),
    (Col::Threads, "threads", false),
    (Col::User, "user", false),
    (Col::Started, "started", false),
    (Col::Pid, "pid", true),
];

fn col_title(c: Col) -> String {
    match c {
        Col::Name => t("Name"),
        Col::Cpu => t("CPU"),
        Col::Mem => t("Memory"),
        Col::Disk => t("Disk"),
        Col::Gpu => t("GPU"),
        Col::Swap => t("Swap"),
        Col::Vram => t("Video memory"),
        Col::Read => t("Read"),
        Col::Write => t("Write"),
        Col::Threads => t("Threads"),
        Col::User => t("User"),
        Col::Started => t("Started"),
        Col::Pid => t("PID"),
    }
}

fn compare(c: Col, a: &Row, b: &Row) -> Ordering {
    let name = |r: &Row| r.name.to_lowercase();
    match c {
        Col::Name => name(a).cmp(&name(b)),
        Col::Cpu => a.usage.cpu.total_cmp(&b.usage.cpu),
        Col::Mem => a.usage.mem.cmp(&b.usage.mem),
        Col::Disk => (a.usage.read + a.usage.write).total_cmp(&(b.usage.read + b.usage.write)),
        Col::Gpu => a.usage.gpu.total_cmp(&b.usage.gpu),
        Col::Swap => a.usage.swap.cmp(&b.usage.swap),
        Col::Vram => a.usage.vram.cmp(&b.usage.vram),
        Col::Read => a.usage.read.total_cmp(&b.usage.read),
        Col::Write => a.usage.write.total_cmp(&b.usage.write),
        Col::Threads => a.usage.threads.cmp(&b.usage.threads),
        Col::User => a.user.cmp(&b.user),
        Col::Started => a.start.cmp(&b.start),
        Col::Pid => a.pid.cmp(&b.pid),
    }
}

fn cell_text(c: Col, r: &Row) -> String {
    let size = |v: u64| if v == 0 { "—".into() } else { fmt::bytes(v as f64) };
    let io = |v: f64| match () {
        _ if !r.io_known => "?".into(),
        _ if v < 1.0 => "—".into(),
        _ => fmt::rate(v),
    };
    match c {
        Col::Name => r.name.to_string(),
        Col::Cpu => fmt::percent1(r.usage.cpu),
        Col::Mem => size(r.usage.mem),
        Col::Disk => io(r.usage.read + r.usage.write),
        Col::Gpu if r.usage.gpu < 0.05 => "—".into(),
        Col::Gpu => fmt::percent1(r.usage.gpu),
        Col::Swap => size(r.usage.swap),
        Col::Vram => size(r.usage.vram),
        Col::Read => io(r.usage.read),
        Col::Write => io(r.usage.write),
        Col::Threads => r.usage.threads.to_string(),
        Col::User => r.user.to_string(),
        Col::Started => fmt::moment(collect::wall_clock(r.start)),
        Col::Pid => r.pid.map_or(String::new(), |p| p.to_string()),
    }
}

/// 0..=3, how much a cell should stand out.
fn heat(c: Col, r: &Row, total_mem: u64) -> usize {
    let level = |v: f64, s: [f64; 3]| s.iter().filter(|x| v >= **x).count();
    match c {
        Col::Cpu => level(r.usage.cpu as f64, [4.0, 15.0, 40.0]),
        Col::Mem => level(r.usage.mem as f64 / total_mem.max(1) as f64, [0.05, 0.12, 0.25]),
        Col::Disk => level(r.usage.read + r.usage.write, [1e6, 2e7, 2e8]),
        Col::Gpu => level(r.usage.gpu as f64, [5.0, 25.0, 60.0]),
        _ => 0,
    }
}

type Obj = glib::BoxedAnyObject;
type Cells = Rc<RefCell<Vec<glib::WeakRef<gtk::ColumnViewCell>>>>;

pub struct ProcList {
    ctx: Rc<Ctx>,
    root: adw::ToolbarView,
    store: gio::ListStore,
    sel: gtk::MultiSelection,
    view: gtk::ColumnView,
    scroll: gtk::ScrolledWindow,
    search: gtk::SearchEntry,
    search_bar: gtk::SearchBar,
    toggles: adw::ToggleGroup,
    bar: gtk::Revealer,
    bar_name: gtk::Label,
    empty: gtk::Stack,
    status: adw::StatusPage,
    mode: Cell<Mode>,
    sort: Cell<(Col, bool)>,
    query: RefCell<String>,
    filter: RefCell<Filter>,
    expanded: RefCell<HashSet<Key>>,
    collapsed: RefCell<HashSet<Key>>,
    objs: RefCell<HashMap<Key, Obj>>,
    cells: Vec<(Col, Cells)>,
    pointer: Rc<Cell<Option<Instant>>>,
    menu: gtk::PopoverMenu,
}

/// `held` keeps the order it describes and puts newcomers behind it, sorted among themselves.
fn order(a: &Row, b: &Row, (col, desc): (Col, bool), held: Option<&HashMap<Key, usize>>) -> Ordering {
    let at = |r: &Row| held.and_then(|h| h.get(&r.key));
    match (at(a), at(b)) {
        (Some(a), Some(b)) => return a.cmp(b),
        (Some(_), None) => return Ordering::Less,
        (None, Some(_)) => return Ordering::Greater,
        (None, None) => {}
    }
    let o = compare(col, a, b);
    // Ties fall back to a fixed order, or idle rows would shuffle on every update.
    (if desc { o.reverse() } else { o })
        .then_with(|| compare(Col::Name, a, b))
        .then_with(|| a.pid.cmp(&b.pid))
}

fn is_kthreadd(k: &Key) -> bool {
    matches!(k, Key::Proc(2, _))
}

fn proc_row(p: &Proc, depth: u32) -> Row {
    let args = p.cmd.split_once(' ').map_or("", |x| x.1);
    Row {
        key: Key::Proc(p.pid, p.start),
        depth,
        expandable: false,
        expanded: false,
        name: p.name.as_ref().into(),
        note: args.chars().take(160).collect(),
        icon: None,
        usage: Usage::of(p),
        io_known: p.read.is_some() || p.kernel,
        pid: Some(p.pid),
        user: p.user.as_ref().into(),
        start: p.start,
        paused: p.state == 'T',
        limited: false,
    }
}

impl ProcList {
    pub fn new(ctx: &Rc<Ctx>) -> Rc<Self> {
        let store = gio::ListStore::new::<Obj>();
        let sel = gtk::MultiSelection::new(Some(store.clone()));
        let view = gtk::ColumnView::builder()
            .model(&sel)
            .show_column_separators(false)
            .reorderable(false)
            .vexpand(true)
            .build();
        view.add_css_class("proc-list");
        let scroll = gtk::ScrolledWindow::builder().child(&view).vexpand(true).build();
        let search = gtk::SearchEntry::builder()
            .placeholder_text(t("Name, command, user, PID or :port"))
            .tooltip_text(t("a | b finds either of them, a & b only what has both"))
            .hexpand(true)
            .build();
        let search_bar =
            gtk::SearchBar::builder().child(&adw::Clamp::builder().maximum_size(500).child(&search).build()).build();
        search_bar.connect_entry(&search);

        let toggles = adw::ToggleGroup::new();
        for ((_, id), label) in MODES.iter().zip([t("Apps"), t("Services"), t("Processes"), t("Tree")]) {
            toggles.add(adw::Toggle::builder().name(*id).label(label).build());
        }
        let head = adw::HeaderBar::builder().title_widget(&toggles).build();
        let find = gtk::ToggleButton::builder().icon_name("system-search-symbolic").tooltip_text(t("Search")).build();
        find.bind_property("active", &search_bar, "search-mode-enabled").bidirectional().sync_create().build();
        head.pack_start(&find);

        let bar_name = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build();
        let actions = gtk::Box::builder()
            .spacing(8)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(12)
            .margin_end(12)
            .build();
        actions.append(&bar_name);
        actions.append(&gtk::Button::builder().label(t("Details")).action_name("win.details").build());
        actions.append(&gtk::Button::builder().label(t("Pause")).action_name("win.pause").build());
        actions.append(&gtk::Button::builder().label(t("Resume")).action_name("win.resume").build());
        actions.append(
            &gtk::Button::builder().label(t("End")).action_name("win.end").css_classes(["destructive-action"]).build(),
        );
        // Only the applicable one of pause/resume is shown.
        for b in ["win.pause", "win.resume"] {
            let mut c = actions.first_child();
            while let Some(w) = c {
                if w.downcast_ref::<gtk::Button>().is_some_and(|x| x.action_name().as_deref() == Some(b)) {
                    w.bind_property("sensitive", &w, "visible").sync_create().build();
                }
                c = w.next_sibling();
            }
        }
        let bar = gtk::Revealer::builder()
            .child(&actions)
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .build();

        let status = adw::StatusPage::builder().icon_name("system-search-symbolic").title(t("No Results")).build();
        let empty = gtk::Stack::new();
        empty.add_named(&scroll, Some("list"));
        empty.add_named(&status, Some("empty"));

        let root = adw::ToolbarView::builder().content(&empty).build();
        root.add_top_bar(&head);
        root.add_top_bar(&search_bar);
        root.add_bottom_bar(&bar);

        let menu = gtk::PopoverMenu::from_model(gio::MenuModel::NONE);
        menu.set_has_arrow(false);
        menu.set_halign(gtk::Align::Start);
        menu.set_parent(&root);
        let m = menu.clone();
        root.connect_destroy(move |_| m.unparent());

        let mode = ctx.settings.get("mode").and_then(|m| MODES.iter().find(|x| x.1 == m).map(|x| x.0));
        let mode = mode.unwrap_or(Mode::Apps);
        toggles.set_active_name(MODES.iter().find(|m| m.0 == mode).map(|m| m.1));

        let sort = ctx.settings.get("sort").and_then(|s| {
            let (id, dir) = s.split_once(' ')?;
            Some((COLS.iter().find(|c| c.1 == id)?.0, dir == "desc"))
        });

        let this = Rc::new(ProcList {
            ctx: ctx.clone(),
            root,
            store,
            sel,
            view: view.clone(),
            scroll,
            search,
            search_bar,
            toggles,
            bar,
            bar_name,
            empty,
            status,
            mode: Cell::new(mode),
            sort: Cell::new(sort.unwrap_or((Col::Cpu, true))),
            query: Default::default(),
            filter: Default::default(),
            expanded: Default::default(),
            collapsed: Default::default(),
            objs: Default::default(),
            cells: COLS.iter().map(|c| (c.0, Cells::default())).collect(),
            pointer: Rc::new(Cell::new(None)),
            menu,
        });
        this.columns();
        this.signals();
        this
    }

    fn columns(self: &Rc<Self>) {
        let shown = self.ctx.settings.get("columns");
        let win = self.ctx.window.upgrade().expect("window");
        let header = gio::Menu::new();
        for (c, id, _) in COLS.iter().skip(1) {
            header.append(Some(&col_title(*c)), Some(&format!("win.col-{id}")));
        }
        for ((c, id, default), (_, cells)) in COLS.iter().zip(&self.cells) {
            let c = *c;
            let f = gtk::SignalListItemFactory::new();
            let (cs, weak) = (cells.clone(), Rc::downgrade(self));
            f.connect_setup(move |_, item| {
                let item = item.downcast_ref::<gtk::ColumnViewCell>().unwrap();
                if let Some(l) = weak.upgrade() {
                    let w = l.make_cell(c, item);
                    item.set_child(Some(&w));
                }
                let mut cs = cs.borrow_mut();
                cs.retain(|x| x.upgrade().is_some());
                cs.push(item.downgrade());
            });
            let weak = Rc::downgrade(self);
            f.connect_bind(move |_, item| {
                if let Some(l) = weak.upgrade() {
                    l.paint(c, item.downcast_ref().unwrap());
                }
            });
            let col = gtk::ColumnViewColumn::builder()
                .title(col_title(c))
                .factory(&f)
                .id(*id)
                .expand(c == Col::Name)
                .resizable(true)
                .header_menu(&header)
                // Sorting happens in rebuild(); this only gives the header its arrow.
                .sorter(&gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal))
                .build();
            self.view.append_column(&col);
            if c == Col::Name {
                continue;
            }
            let on = shown.as_ref().map_or(*default, |s| s.split(',').any(|x| x == *id));
            col.set_visible(on);
            let a = gio::SimpleAction::new_stateful(&format!("col-{id}"), None, &on.to_variant());
            let weak = Rc::downgrade(self);
            a.connect_activate(move |a, _| {
                let on = !a.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
                a.set_state(&on.to_variant());
                col.set_visible(on);
                if let Some(l) = weak.upgrade() {
                    let cols: Vec<gtk::ColumnViewColumn> = l.view.columns().iter().flatten().collect();
                    let v: Vec<String> =
                        cols.iter().filter(|c| c.is_visible()).filter_map(|c| Some(c.id()?.to_string())).collect();
                    l.ctx.settings.set("columns", &v.join(","));
                }
            });
            win.add_action(&a);
        }
        let (c, desc) = self.sort.get();
        self.sort_by(c, desc);
        // GTK has no property for this: line numeric headers up with their right-aligned cells.
        let mut title = self.view.first_child().and_then(|h| h.first_child());
        for (c, _, _) in COLS {
            let Some(w) = title else { break };
            if !matches!(c, Col::Name | Col::User | Col::Started) {
                if let Some(b) = w.first_child() {
                    b.set_halign(gtk::Align::End);
                }
            }
            title = w.next_sibling();
        }
    }

    fn sort_by(&self, c: Col, desc: bool) {
        let i = COLS.iter().position(|x| x.0 == c).unwrap_or(0);
        let col = self.view.columns().item(i as u32).and_downcast::<gtk::ColumnViewColumn>();
        let dir = if desc { gtk::SortType::Descending } else { gtk::SortType::Ascending };
        self.view.sort_by_column(col.as_ref(), dir);
    }

    fn make_cell(self: &Rc<Self>, c: Col, item: &gtk::ColumnViewCell) -> gtk::Widget {
        let w: gtk::Widget = if c == Col::Name {
            let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            b.set_width_request(210);
            let ex = gtk::Button::builder()
                .css_classes(["flat", "expander"])
                .valign(gtk::Align::Center)
                .focusable(false)
                .build();
            let (weak, it) = (Rc::downgrade(self), item.downgrade());
            ex.connect_clicked(move |_| {
                let key = it.upgrade().and_then(|i| row_of(&i.item())).map(|r| r.key);
                if let (Some(l), Some(k)) = (weak.upgrade(), key) {
                    l.toggle(&k, None);
                }
            });
            b.append(&ex);
            b.append(&gtk::Image::builder().pixel_size(20).build());
            let e = gtk::pango::EllipsizeMode::End;
            b.append(&gtk::Label::builder().xalign(0.0).ellipsize(e).build());
            b.append(&gtk::Label::builder().css_classes(["badge"]).build());
            b.append(
                &gtk::Label::builder().xalign(0.0).hexpand(true).ellipsize(e).css_classes(["dim-label", "caption"]).build(),
            );
            b.upcast()
        } else {
            let x = if matches!(c, Col::User | Col::Started) { 0.0 } else { 1.0 };
            gtk::Label::builder()
                .xalign(x)
                .css_classes(["numeric", "numeric-cell"])
                .width_chars(if matches!(c, Col::Cpu | Col::Gpu | Col::Pid | Col::Threads) { 7 } else { 10 })
                .build()
                .upcast()
        };
        let g = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        let (weak, it, ww) = (Rc::downgrade(self), item.downgrade(), w.downgrade());
        g.connect_pressed(move |_, _, x, y| {
            let (Some(l), Some(it), Some(w)) = (weak.upgrade(), it.upgrade(), ww.upgrade()) else { return };
            // The menu is about everything selected, unless it was opened somewhere else.
            if !l.sel.is_selected(it.position()) {
                l.sel.select_item(it.position(), true);
            }
            let p = w.compute_point(&l.root, &gtk::graphene::Point::new(x as f32, y as f32));
            let p = p.unwrap_or(gtk::graphene::Point::new(0.0, 0.0));
            l.popup(p.x() as i32, p.y() as i32);
        });
        w.add_controller(g);
        w
    }

    fn paint(&self, c: Col, cell: &gtk::ColumnViewCell) {
        let (Some(r), Some(w)) = (row_of(&cell.item()), cell.child()) else { return };
        if c != Col::Name {
            let l = w.downcast_ref::<gtk::Label>().unwrap();
            l.set_label(&cell_text(c, &r));
            let h = heat(c, &r, self.ctx.snap.borrow().mem.total);
            for i in 1..=3 {
                let class = ["", "heat-1", "heat-2", "heat-3"][i];
                if i == h { l.add_css_class(class) } else { l.remove_css_class(class) }
            }
            let hidden = !r.io_known && matches!(c, Col::Disk | Col::Read | Col::Write);
            let tip = hidden.then(|| t("Only an administrator can see this for other users' processes"));
            l.set_tooltip_text(tip.as_deref());
            return;
        }
        let mut kids = Vec::new();
        let mut k = w.first_child();
        while let Some(x) = k {
            k = x.next_sibling();
            kids.push(x);
        }
        let ex = kids[0].downcast_ref::<gtk::Button>().unwrap();
        w.set_margin_start(r.depth.min(12) as i32 * 20);
        ex.set_icon_name(if r.expanded { "pan-down-symbolic" } else { "pan-end-symbolic" });
        ex.set_opacity(if r.expandable { 1.0 } else { 0.0 });
        ex.set_sensitive(r.expandable);
        ex.set_tooltip_text(r.expandable.then(|| if r.expanded { t("Collapse") } else { t("Expand") }).as_deref());
        let img = kids[1].downcast_ref::<gtk::Image>().unwrap();
        img.set_visible(r.icon.is_some());
        if let Some(i) = &r.icon {
            img.set_from_gicon(i);
        }
        kids[2].downcast_ref::<gtk::Label>().unwrap().set_label(&r.name);
        let badge = kids[3].downcast_ref::<gtk::Label>().unwrap();
        badge.set_visible(r.paused || r.limited);
        badge.set_label(&if r.paused { t("Paused") } else { t("Limited") });
        let note = kids[4].downcast_ref::<gtk::Label>().unwrap();
        note.set_label(&r.note);
    }

    fn signals(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.toggles.connect_active_name_notify(move |g| {
            let Some(l) = weak.upgrade() else { return };
            let name = g.active_name().unwrap_or_default();
            if let Some(m) = MODES.iter().find(|m| m.1 == name) {
                l.mode.set(m.0);
                l.ctx.settings.set("mode", m.1);
                l.pointer.set(None);
                l.rebuild();
                l.scroll.vadjustment().set_value(0.0);
            }
        });
        let weak = Rc::downgrade(self);
        self.search.connect_search_changed(move |e| {
            if let Some(l) = weak.upgrade() {
                l.on_query(e.text().trim().to_lowercase());
            }
        });
        let weak = Rc::downgrade(self);
        self.sel.connect_selection_changed(move |_, _, _| {
            if let Some(l) = weak.upgrade() {
                l.on_selection();
            }
        });
        let weak = Rc::downgrade(self);
        self.view.connect_activate(move |v, _| {
            if weak.upgrade().is_some() {
                let _ = gtk::prelude::WidgetExt::activate_action(v, "win.details", None);
            }
        });
        let weak = Rc::downgrade(self);
        let sorter = self.view.sorter().and_downcast::<gtk::ColumnViewSorter>().expect("column view sorter");
        sorter.connect_changed(move |s, _| {
            let Some(l) = weak.upgrade() else { return };
            let id = s.primary_sort_column().and_then(|c| c.id());
            let Some(c) = COLS.iter().find(|c| Some(c.1) == id.as_deref()).map(|c| c.0) else { return };
            let desc = s.primary_sort_order() == gtk::SortType::Descending;
            // The biggest consumer is what people look for: numbers start in descending order.
            let numeric = !matches!(c, Col::Name | Col::User | Col::Pid);
            if l.sort.get().0 != c && numeric && !desc {
                l.sort.set((c, true));
                let l = l.clone();
                glib::idle_add_local_once(move || l.sort_by(c, true));
                return;
            }
            l.sort.set((c, desc));
            let id = id.as_deref().unwrap_or_default();
            l.ctx.settings.set("sort", &format!("{id} {}", if desc { "desc" } else { "asc" }));
            l.pointer.set(None);
            l.rebuild();
        });
        // Rows must not jump away from under the pointer while someone is aiming at one.
        let m = gtk::EventControllerMotion::new();
        let p = self.pointer.clone();
        m.connect_motion(move |_, _, _| p.set(Some(Instant::now())));
        let p = self.pointer.clone();
        m.connect_leave(move |_| p.set(None));
        self.view.add_controller(m);

        let k = gtk::EventControllerKey::new();
        k.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        k.connect_key_pressed(move |k, key, _, state| {
            let Some(l) = weak.upgrade() else { return glib::Propagation::Proceed };
            let rows = l.selected();
            if rows.is_empty() {
                return glib::Propagation::Proceed;
            }
            match key {
                gdk::Key::Left | gdk::Key::Right if rows.iter().any(|r| r.expandable) => {
                    for r in rows.iter().filter(|r| r.expandable) {
                        l.toggle(&r.key, Some(key == gdk::Key::Right));
                    }
                }
                gdk::Key::Menu => l.popup(60, 120),
                gdk::Key::F10 if state.contains(gdk::ModifierType::SHIFT_MASK) => l.popup(60, 120),
                _ => return super::keys::on_row(&l.ctx, k, key, state),
            }
            glib::Propagation::Stop
        });
        self.view.add_controller(k);

        let win = self.ctx.window.upgrade().expect("window");
        // Typing filters wherever the focus is, as long as this page is what the user looks at.
        let (bar, w) = (self.search_bar.downgrade(), win.downgrade());
        let capture = move |shown: bool| {
            let (Some(bar), Some(w)) = (bar.upgrade(), w.upgrade()) else { return };
            bar.set_key_capture_widget(Some(&w).filter(|w| shown && w.visible_dialog().is_none()));
        };
        let c = capture.clone();
        self.root.connect_map(move |_| c(true));
        let c = capture.clone();
        self.root.connect_unmap(move |_| c(false));
        let root = self.root.downgrade();
        win.connect_visible_dialog_notify(move |_| capture(root.upgrade().is_some_and(|r| r.is_mapped())));
        let c = self.ctx.clone();
        super::simple(&win, "search", move |_| {
            if let (Some(l), Some(show)) = (c.list.get(), c.show.get()) {
                show("list");
                l.search_bar.set_search_mode(true);
                l.search.grab_focus();
            }
        });
    }

    fn popup(&self, x: i32, y: i32) {
        let rows = self.selected();
        if rows.is_empty() {
            return;
        }
        self.menu.set_menu_model(Some(&super::ops::menu(&self.ctx, &rows)));
        self.menu.set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, 1)));
        // GTK adds the lines between sections when idle. Opened before that, the menu is too short and scrolls.
        let m = self.menu.clone();
        glib::idle_add_local_once(move || m.popup());
    }

    /// Opens the menu of the selected rows, saves a picture of it and says whether all of it is visible.
    #[cfg(debug_assertions)]
    pub fn shoot_menu(&self, path: String) {
        self.popup(300, 200);
        let m = self.menu.clone();
        glib::timeout_add_local_once(Duration::from_millis(600), move || {
            eprintln!("menu: {} px high, needs {}", m.height(), m.preferred_size().1.height());
            let s = gtk::Snapshot::new();
            gtk::WidgetPaintable::new(Some(&m)).snapshot(&s, m.width() as f64, m.height() as f64);
            m.renderer().unwrap().render_texture(s.to_node().unwrap(), None).save_to_png(path).unwrap();
            m.popdown();
        });
    }

    pub fn selected(&self) -> Vec<Row> {
        let at = self.sel.selection();
        (0..at.size() as u32).filter_map(|n| row_of(&self.store.item(at.nth(n)))).collect()
    }

    fn on_selection(&self) {
        let rows = self.selected();
        self.bar.set_reveal_child(!rows.is_empty());
        match &rows[..] {
            [] => {}
            [r] => self.bar_name.set_label(&r.name),
            _ => self.bar_name.set_label(&tf("{} selected", &[&rows.len().to_string()])),
        }
        super::ops::sync(&self.ctx, &rows);
    }

    fn on_query(self: &Rc<Self>, q: String) {
        *self.query.borrow_mut() = q.clone();
        self.pointer.set(None);
        let mut filter = Filter::parse(&q);
        self.status.set_description(filter.has_ports().then(|| t("Ports of other users' processes are not visible")).as_deref());
        if !filter.has_ports() {
            *self.filter.borrow_mut() = filter;
            return self.rebuild();
        }
        let l = self.clone();
        glib::spawn_future_local(async move {
            let found = gio::spawn_blocking(move || {
                filter.look_up(actions::listeners);
                filter
            });
            // Something else may have been typed in the meantime.
            if let (Ok(f), true) = (found.await, *l.query.borrow() == q) {
                *l.filter.borrow_mut() = f;
                l.rebuild();
            }
        });
    }

    fn toggle(&self, k: &Key, open: Option<bool>) {
        // The tree starts open except for kernel threads, everything else starts closed.
        let (set, inverted) = if self.mode.get() == Mode::Tree && !is_kthreadd(k) { (&self.collapsed, true) } else { (&self.expanded, false) };
        {
            let mut set = set.borrow_mut();
            let is_open = set.contains(k) != inverted;
            let open = open.unwrap_or(!is_open);
            if open != inverted {
                set.insert(k.clone());
            } else {
                set.remove(k);
            }
        }
        self.rebuild();
    }

    pub fn reveal(self: &Rc<Self>, k: &Key) {
        self.search.set_text("");
        self.search_bar.set_search_mode(false);
        self.query.borrow_mut().clear();
        *self.filter.borrow_mut() = Filter::default();
        let mode = match k {
            Key::Proc(..) => "processes",
            Key::Group(_) => match self.ctx.group(k).map(|g| g.kind) {
                Some(Kind::App) => "apps",
                Some(Kind::Service) => "services",
                None => {
                    self.ctx.toast(&t("It is no longer running"));
                    return;
                }
            },
        };
        self.toggles.set_active_name(Some(mode));
        self.rebuild();
        self.select(k);
    }

    fn position(&self, k: &Key) -> Option<u32> {
        (0..self.store.n_items()).find(|i| row_of(&self.store.item(*i)).is_some_and(|r| r.key == *k))
    }

    fn select(&self, k: &Key) {
        if let Some(i) = self.position(k) {
            self.view.scroll_to(i, None, gtk::ListScrollFlags::SELECT | gtk::ListScrollFlags::FOCUS, None);
        }
    }

    /// All visible rows in order.
    fn rows(&self, held: Option<&HashMap<Key, usize>>) -> Vec<Row> {
        let snap = self.ctx.snap.borrow().clone();
        let groups = self.ctx.groups.borrow().clone();
        let filter = self.filter.borrow();
        let hit = |p: &Proc| filter.matches(p, "");
        let sort = self.sort.get();
        let order = |a: &Row, b: &Row| order(a, b, sort, held);
        let mut out = Vec::new();
        match self.mode.get() {
            m @ (Mode::Apps | Mode::Services) => {
                let kind = if m == Mode::Apps { Kind::App } else { Kind::Service };
                let open = self.expanded.borrow();
                let mut top: Vec<(Row, Vec<Row>)> = Vec::new();
                for g in groups.iter().filter(|g| g.kind == kind) {
                    let by_name = filter.matches_name(&g.name);
                    let mut kids: Vec<Row> = g
                        .procs
                        .iter()
                        .map(|&i| &snap.procs[i])
                        .filter(|p| by_name || filter.matches(p, &g.name))
                        .map(|p| proc_row(p, 1))
                        .collect();
                    if kids.is_empty() {
                        continue;
                    }
                    let expanded = open.contains(&g.key) || !by_name;
                    let n = g.procs.len();
                    let user_unit = g.units.iter().filter(|u| u.1);
                    let first = &snap.procs[g.procs[0]];
                    let row = Row {
                        key: g.key.clone(),
                        depth: 0,
                        expandable: true,
                        expanded,
                        name: g.name.clone(),
                        note: if n > 1 { tf("{} processes", &[&n.to_string()]) } else { String::new() },
                        icon: Some(g.icon.clone()),
                        usage: g.usage.clone(),
                        io_known: g.procs.iter().any(|&i| snap.procs[i].read.is_some() || snap.procs[i].kernel),
                        pid: None,
                        user: first.user.as_ref().into(),
                        start: g.procs.iter().map(|&i| snap.procs[i].start).min().unwrap_or(0),
                        paused: g.procs.iter().all(|&i| snap.procs[i].state == 'T')
                            || user_unit.clone().any(|u| actions::frozen(&u.2)),
                        limited: user_unit.clone().any(|u| actions::limits(&u.2) != Default::default()),
                    };
                    if expanded {
                        kids.sort_by(order);
                    } else {
                        kids.clear();
                    }
                    top.push((row, kids));
                }
                top.sort_by(|a, b| order(&a.0, &b.0));
                for (r, k) in top {
                    out.push(r);
                    out.extend(k);
                }
            }
            Mode::Processes => {
                out = snap.procs.iter().filter(|p| hit(p)).map(|p| proc_row(p, 0)).collect();
                out.sort_by(order);
            }
            Mode::Tree => {
                let idx: HashMap<u32, usize> = snap.procs.iter().enumerate().map(|(i, p)| (p.pid, i)).collect();
                // While searching, keep the ancestors of every hit so that its place stays visible.
                let mut keep: HashSet<u32> = HashSet::new();
                for p in snap.procs.iter().filter(|p| hit(p)) {
                    let mut pid = p.pid;
                    while keep.insert(pid) {
                        match idx.get(&pid).map(|&i| snap.procs[i].ppid) {
                            Some(pp) if idx.contains_key(&pp) => pid = pp,
                            _ => break,
                        }
                    }
                }
                let mut totals: HashMap<u32, (Usage, bool)> = HashMap::new();
                for p in &snap.procs {
                    let (u, io_known, mut at) = (Usage::of(p), p.read.is_some() || p.kernel, p);
                    // The limit only guards against a loop in an inconsistent snapshot.
                    for _ in 0..64 {
                        let t = totals.entry(at.pid).or_default();
                        t.0.add(&u);
                        t.1 |= io_known;
                        match idx.get(&at.ppid) {
                            Some(&i) => at = &snap.procs[i],
                            None => break,
                        }
                    }
                }
                let mut kids: HashMap<u32, Vec<Row>> = HashMap::new();
                for p in snap.procs.iter().filter(|p| keep.contains(&p.pid)) {
                    let parent = if idx.contains_key(&p.ppid) { p.ppid } else { 0 };
                    let mut r = proc_row(p, 0);
                    (r.usage, r.io_known) = totals.remove(&p.pid).unwrap_or_default();
                    kids.entry(parent).or_default().push(r);
                }
                for v in kids.values_mut() {
                    v.sort_by(order);
                }
                let (closed, opened) = (self.collapsed.borrow(), self.expanded.borrow());
                let is_open = |k: &Key| if is_kthreadd(k) { opened.contains(k) } else { !closed.contains(k) };
                let mut stack: Vec<Row> = kids.remove(&0).unwrap_or_default();
                stack.reverse();
                while let Some(mut r) = stack.pop() {
                    let children = r.pid.and_then(|p| kids.remove(&p)).unwrap_or_default();
                    r.expandable = !children.is_empty();
                    r.expanded = r.expandable && (is_open(&r.key) || !filter.is_empty());
                    if r.expanded {
                        for mut c in children.into_iter().rev() {
                            c.depth = r.depth + 1;
                            stack.push(c);
                        }
                    }
                    out.push(r);
                }
            }
        }
        out
    }

    fn rebuild(&self) {
        if self.ctx.snap.borrow().procs.is_empty() {
            return;
        }
        let aiming = self.pointer.get().is_some_and(|t| t.elapsed() < Duration::from_secs(3)) || self.menu.is_visible();
        let held: Option<HashMap<Key, usize>> = aiming.then(|| {
            (0..self.store.n_items())
                .filter_map(|i| Some((row_of(&self.store.item(i))?.key, i as usize)))
                .collect()
        });
        let rows = self.rows(held.as_ref());
        self.empty.set_visible_child_name(if rows.is_empty() { "empty" } else { "list" });

        let mut old = self.objs.borrow_mut();
        let mut new = HashMap::with_capacity(rows.len());
        let mut target: Vec<Obj> = Vec::with_capacity(rows.len());
        for r in rows {
            let k = r.key.clone();
            let o = match old.remove(&k) {
                Some(o) => {
                    *o.borrow_mut::<Row>() = r;
                    o
                }
                None => Obj::new(r),
            };
            target.push(o.clone());
            new.insert(k, o);
        }
        *old = new;
        drop(old);

        // Touch only the span that changed; GTK then keeps focus, selection and scrolling intact.
        let n = self.store.n_items() as usize;
        let same = |i: usize, j: usize| self.store.item(i as u32).as_ref() == Some(target[j].upcast_ref());
        let mut a = 0;
        while a < n && a < target.len() && same(a, a) {
            a += 1;
        }
        let mut z = 0;
        while z < n - a && z < target.len() - a && same(n - 1 - z, target.len() - 1 - z) {
            z += 1;
        }
        if a + z < n || a + z < target.len() {
            let adj = self.scroll.vadjustment();
            let at = adj.value();
            self.store.splice(a as u32, (n - a - z) as u32, &target[a..target.len() - z]);
            adj.set_value(at);
        }
        for (c, cells) in &self.cells {
            for cell in cells.borrow().iter().filter_map(|c| c.upgrade()) {
                self.paint(*c, &cell);
            }
        }
        // Selected rows may have gone away, which GTK does not report as a change of the selection.
        self.on_selection();
    }
}

#[cfg(debug_assertions)]
impl ProcList {
    pub fn set_query(&self, q: &str) {
        self.search_bar.set_search_mode(!q.is_empty());
        self.search.set_text(q);
    }
    pub fn select_named(&self, n: &str) {
        // "a,b" selects the first row of each name.
        self.sel.unselect_all();
        for n in n.split(',') {
            let named = |i: &u32| row_of(&self.store.item(*i)).is_some_and(|r| &*r.name == n);
            if let Some(i) = (0..self.store.n_items()).find(named) {
                self.sel.select_item(i, false);
            }
        }
    }
    pub fn dump(&self) -> String {
        let sel = self.selected().iter().map(|r| r.name.to_string()).collect::<Vec<_>>().join(",");
        let mut s = format!("selected={sel} mode={:?} sort={:?}\n", self.mode.get(), self.sort.get());
        for r in (0..self.store.n_items()).filter_map(|i| row_of(&self.store.item(i))) {
            let cols: Vec<String> = COLS.iter().skip(1).map(|c| cell_text(c.0, &r)).collect();
            let badge = if r.paused { "[paused]" } else if r.limited { "[limited]" } else { "" };
            s += &format!("{}{}{badge} | {} | {}\n", "  ".repeat(r.depth as usize), r.name, r.note, cols.join(" | "));
        }
        s
    }
}

fn row_of(o: &Option<glib::Object>) -> Option<Row> {
    Some(o.as_ref()?.downcast_ref::<Obj>()?.borrow::<Row>().clone())
}

impl Page for ProcList {
    fn root(&self) -> gtk::Widget {
        self.root.clone().upcast()
    }
    fn update(&self, _: &Rc<Ctx>) {
        self.rebuild();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_opened_under_the_pointer_are_sorted() {
        let row = |pid, cpu| Row {
            key: Key::Proc(pid, 1),
            depth: 0,
            expandable: false,
            expanded: false,
            name: "x".into(),
            note: String::new(),
            icon: None,
            usage: Usage { cpu, ..Default::default() },
            io_known: true,
            pid: Some(pid),
            user: "".into(),
            start: 1,
            paused: false,
            limited: false,
        };
        let sorted = |held: Option<&HashMap<Key, usize>>| {
            let mut v = vec![row(1, 1.0), row(2, 5.0), row(3, 9.0), row(4, 2.0)];
            v.sort_by(|a, b| order(a, b, (Col::Cpu, true), held));
            v.iter().filter_map(|r| r.pid).collect::<Vec<_>>()
        };
        assert_eq!(sorted(None), [3, 2, 4, 1]);
        assert_eq!(sorted(Some(&HashMap::new())), [3, 2, 4, 1]);
        let held = [(Key::Proc(1, 1), 0), (Key::Proc(2, 1), 1)].into();
        assert_eq!(sorted(Some(&held)), [1, 2, 3, 4]);
    }
}
