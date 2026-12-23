//! The graph above all windows. It can be dragged anywhere and closed with a double click, or let clicks
//! through to what is underneath.
use crate::collect::{self, Cmd, Collector, Snapshot, TOP};
use crate::i18n::t;
use crate::model::History;
use crate::ui::chart::{Hue, Scale};
use crate::{daemon, fmt};
use adw::prelude::*;
use gtk::{cairo, gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

const EVERY: Duration = Duration::from_secs(1);
/// The line creeps about four pixels per second, so this still moves it by less than half a pixel.
const FRAME: Duration = Duration::from_millis(100);
const SPAN: f64 = 60.0;
const WIDTH: i32 = 230;
/// Height of one graph.
const GRAPH: i32 = 24;
/// Distance to the edges of the screen.
const EDGE: i32 = 12;

/// No text shadow: GTK would blur it again for every frame, which costs as much as the graphs.
const CSS: &str = "
window.gozcu-overlay { background: none; box-shadow: none; }
.gozcu-panel { background: rgba(13, 13, 18, 0.78); border-radius: 14px; padding: 8px 12px 10px;
  color: white; }
.gozcu-panel label { font-size: 0.92em; font-weight: 500; }
.gozcu-panel .value { font-weight: 700; font-feature-settings: \"tnum\"; }
.gozcu-panel .program label { font-size: 0.85em; }
";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight];

    pub fn id(self) -> &'static str {
        match self {
            Corner::TopLeft => "top-left",
            Corner::TopRight => "top-right",
            Corner::BottomLeft => "bottom-left",
            Corner::BottomRight => "bottom-right",
        }
    }

    pub fn label(self) -> String {
        match self {
            Corner::TopLeft => t("Top Left"),
            Corner::TopRight => t("Top Right"),
            Corner::BottomLeft => t("Bottom Left"),
            Corner::BottomRight => t("Bottom Right"),
        }
    }
}

/// Kept relative to the nearest corner, so that it still fits when the screen changes.
#[derive(Clone, PartialEq, Debug)]
pub struct Place {
    pub corner: Corner,
    /// Distance from that corner.
    pub dx: i32,
    pub dy: i32,
    /// None for the primary monitor.
    pub monitor: Option<String>,
}

impl Place {
    pub fn corner(corner: Corner) -> Self {
        Place { corner, dx: EDGE, dy: EDGE, monitor: None }
    }

    /// Top left of a window of this size inside `area`.
    fn origin(&self, area: gdk::Rectangle, w: i32, h: i32) -> (i32, i32) {
        let (right, bottom) = ((area.width() - w).max(0), (area.height() - h).max(0));
        let (left_side, top_side) = match self.corner {
            Corner::TopLeft => (true, true),
            Corner::TopRight => (false, true),
            Corner::BottomLeft => (true, false),
            Corner::BottomRight => (false, false),
        };
        let x = if left_side { self.dx } else { right - self.dx };
        let y = if top_side { self.dy } else { bottom - self.dy };
        (area.x() + x.clamp(0, right), area.y() + y.clamp(0, bottom))
    }

    fn at(x: i32, y: i32, area: gdk::Rectangle, w: i32, h: i32, monitor: Option<String>) -> Self {
        let (right, bottom) = ((area.width() - w).max(0), (area.height() - h).max(0));
        let (x, y) = ((x - area.x()).clamp(0, right), (y - area.y()).clamp(0, bottom));
        let (left_side, top_side) = (x <= right / 2, y <= bottom / 2);
        let corner = match (left_side, top_side) {
            (true, true) => Corner::TopLeft,
            (false, true) => Corner::TopRight,
            (true, false) => Corner::BottomLeft,
            (false, false) => Corner::BottomRight,
        };
        let (dx, dy) = (if left_side { x } else { right - x }, if top_side { y } else { bottom - y });
        Place { corner, dx, dy, monitor }
    }
}

struct Row {
    label: String,
    lines: Vec<(String, Hue)>,
    scale: Scale,
    /// Seconds that the graph runs late, so that the next sample is there before it is drawn.
    delay: f64,
    /// None when this sample says nothing about it.
    text: Box<dyn Fn(&Snapshot) -> Option<String>>,
}

fn percent_and_temp(v: f32, temp: Option<f32>) -> String {
    format!("{}{}", temp.map(|v| format!("{}  ", fmt::temp(v))).unwrap_or_default(), fmt::percent(v))
}

/// The processor comes first: the names of the busiest programs go below it.
fn rows(s: &Snapshot) -> Vec<Row> {
    let row = |label, lines: &[(&str, Hue)], scale, text: fn(&Snapshot) -> String| Row {
        label,
        lines: lines.iter().map(|l| (l.0.to_string(), l.1)).collect(),
        scale,
        delay: 1.25,
        text: Box::new(move |s| Some(text(s))),
    };
    let mut v = vec![row(t("CPU"), &[("cpu", Hue::Blue)], Scale::AutoPercent, |s| {
        percent_and_temp(s.cpu.usage, s.cpu.temp)
    })];
    for g in &s.gpus {
        let id = g.pci.clone();
        v.push(Row {
            label: if s.gpus.len() > 1 { format!("GPU · {}", g.vendor) } else { "GPU".into() },
            lines: vec![(format!("gpu.{id}"), Hue::Green)],
            scale: Scale::AutoPercent,
            // Only every other sample has them.
            delay: 2.35,
            text: Box::new(move |s| {
                let g = s.gpus.iter().find(|g| g.pci == id)?;
                Some(if g.asleep { t("Asleep") } else { percent_and_temp(g.usage, g.temp) })
            }),
        });
    }
    v.push(row(t("Memory"), &[("mem", Hue::Violet)], Scale::Percent, |s| {
        fmt::percent(s.mem.used() as f32 / s.mem.total.max(1) as f32 * 100.0)
    }));
    v.push(row(t("Disk"), &[("disk.r", Hue::Orange), ("disk.w", Hue::Blue)], Scale::Rate, |s| {
        fmt::rate(s.disks.iter().map(|d| d.read + d.write).sum())
    }));
    v.push(row(t("Network"), &[("net.rx", Hue::Aqua), ("net.tx", Hue::Orange)], Scale::Rate, |s| {
        let (rx, tx) = s.nets.iter().fold((0.0, 0.0), |a, n| (a.0 + n.rx, a.1 + n.tx));
        format!("↓ {}  ↑ {}", fmt::rate(rx), fmt::rate(tx))
    }));
    v
}

/// A row on the screen.
struct Shown {
    row: Rc<Row>,
    graph: gtk::DrawingArea,
    value: gtk::Label,
}

struct Inner {
    win: gtk::Window,
    place: RefCell<Place>,
    click_through: Cell<bool>,
    /// Position last asked for, in device pixels.
    at: Cell<Option<(i32, i32)>>,
    hist: RefCell<History>,
    panel: gtk::Box,
    /// Empty until the first sample tells which GPUs there are.
    rows: RefCell<Vec<Shown>>,
    programs: RefCell<Vec<(gtk::Label, gtk::Label)>>,
}

pub struct Overlay {
    inner: Rc<Inner>,
    /// The collector stops once this is gone.
    _cmd: mpsc::Sender<Cmd>,
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.inner.win.destroy();
    }
}

/// A name on the left that gives way to the value on the right.
fn text_line() -> (gtk::Box, gtk::Label, gtk::Label) {
    let name = gtk::Label::builder()
        .xalign(0.0)
        .hexpand(true)
        .width_chars(1)
        .max_width_chars(1)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    let value = gtk::Label::builder().css_classes(["value"]).build();
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    b.append(&name);
    b.append(&value);
    (b, name, value)
}

impl Overlay {
    /// `moved` is told where the user dropped it, `close` that it should go away.
    pub fn new(
        app: &adw::Application, place: Place, click_through: bool, moved: impl Fn(&Place) + 'static,
        close: impl Fn() + 'static,
    ) -> Self {
        let css = gtk::CssProvider::new();
        css.load_from_string(CSS);
        gtk::style_context_add_provider_for_display(
            &gdk::Display::default().expect("display"),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let panel = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .width_request(WIDTH)
            .css_classes(["gozcu-panel"])
            .build();
        let win = gtk::Window::builder()
            .application(app)
            .title(t("Gözcü"))
            .decorated(false)
            .resizable(false)
            .focusable(false)
            .can_focus(false)
            .css_classes(["gozcu-overlay"])
            .child(&panel)
            .build();
        let inner = Rc::new(Inner {
            win: win.clone(),
            place: RefCell::new(place),
            click_through: Cell::new(click_through),
            at: Default::default(),
            hist: Default::default(),
            panel: panel.clone(),
            rows: Default::default(),
            programs: Default::default(),
        });
        win.connect_realize(|w| {
            if let Some(x) = x11::Window::of(w) {
                x.bypass_window_manager();
            }
        });
        let weak = Rc::downgrade(&inner);
        win.connect_map(move |_| {
            if let Some(i) = weak.upgrade() {
                i.place();
            }
        });
        inner.make_draggable(&panel, moved);
        inner.on_double_click(&panel, close);

        let weak = Rc::downgrade(&inner);
        glib::timeout_add_local(FRAME, move || match weak.upgrade() {
            Some(i) => {
                i.rows.borrow().iter().for_each(|r| r.graph.queue_draw());
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });

        let (cmd, cmd_rx) = mpsc::channel();
        let (tx, rx) = async_channel::bounded(2);
        std::thread::Builder::new()
            .name("collector".into())
            .spawn(move || collect::run(Collector::system(), cmd_rx, tx, EVERY))
            .expect("spawn collector");
        let weak = Rc::downgrade(&inner);
        glib::spawn_future_local(async move {
            let mut past = gio::spawn_blocking(daemon::fetch).await.ok().flatten().and_then(History::from_bytes);
            while let Ok(s) = rx.recv().await {
                let Some(i) = weak.upgrade() else { return };
                if let Some(h) = past.take() {
                    *i.hist.borrow_mut() = h;
                }
                i.hist.borrow_mut().record(&s, &[]);
                let first = i.rows.borrow().is_empty();
                if first {
                    i.fill(&s);
                }
                for r in i.rows.borrow().iter() {
                    if let Some(v) = (r.row.text)(&s) {
                        r.value.set_label(&v);
                    }
                }
                for (n, (name, value)) in i.programs.borrow().iter().enumerate() {
                    let p = s.top.get(n);
                    name.set_label(p.map_or("", |p| &p.0));
                    value.set_label(&p.map_or(String::new(), |p| fmt::percent1(p.1)));
                }
                if first {
                    i.win.present();
                }
                // Follows monitors and panels that come, go or change size.
                i.place();
            }
        });
        Overlay { inner, _cmd: cmd }
    }

    pub fn set_place(&self, p: Place) {
        *self.inner.place.borrow_mut() = p;
        self.inner.place();
    }

    pub fn set_click_through(&self, on: bool) {
        self.inner.click_through.set(on);
        self.inner.place();
    }
}

impl Inner {
    /// Areas of their own for the graphs: a frame of the animation then repaints nothing else.
    fn fill(self: &Rc<Self>, s: &Snapshot) {
        for (n, row) in rows(s).into_iter().enumerate() {
            let (line, name, value) = text_line();
            name.set_label(&row.label);
            if n > 0 {
                line.set_margin_top(5);
            }
            let graph = gtk::DrawingArea::builder().content_height(GRAPH).build();
            let row = Rc::new(row);
            let (weak, r) = (Rc::downgrade(self), row.clone());
            // Glides to a new scale instead of jumping.
            let top = Cell::new(None);
            graph.set_draw_func(move |_, cr, w, h| {
                if let Some(i) = weak.upgrade() {
                    let _ = draw(&i.hist.borrow(), &r, &top, cr, w as f64, h as f64);
                }
            });
            self.panel.append(&line);
            self.panel.append(&graph);
            self.rows.borrow_mut().push(Shown { row, graph, value });
            if n == 0 {
                for _ in 0..TOP {
                    let (line, name, value) = text_line();
                    line.add_css_class("program");
                    self.panel.append(&line);
                    self.programs.borrow_mut().push((name, value));
                }
            }
        }
    }

    fn size(&self) -> (i32, i32) {
        (self.win.width(), self.win.height())
    }

    fn place(&self) {
        let (Some(x), Some(s)) = (x11::Window::of(&self.win), self.win.surface()) else { return };
        let nothing = cairo::Region::create();
        s.set_input_region(self.click_through.get().then_some(&nothing));
        let place = self.place.borrow();
        let Some(m) = x11::monitor(&s.display(), place.monitor.as_deref()) else { return };
        let (w, h) = self.size();
        if h == 0 {
            return;
        }
        let (px, py) = place.origin(x11::workarea(&m), w, h);
        let k = s.scale_factor();
        let at = (px * k, py * k);
        if self.at.replace(Some(at)) != Some(at) {
            x.move_to(at.0, at.1);
        }
    }

    fn make_draggable(self: &Rc<Self>, panel: &gtk::Box, moved: impl Fn(&Place) + 'static) {
        panel.set_cursor_from_name(Some("grab"));
        // Pointer and window at the start. The pointer is asked for its place on the screen, because
        // its place in the window lags behind while the window itself moves.
        let start: Rc<Cell<Option<((i32, i32), (i32, i32))>>> = Default::default();
        let g = gtk::GestureDrag::new();
        let (weak, st) = (Rc::downgrade(self), start.clone());
        g.connect_drag_begin(move |g, _, _| {
            let Some(i) = weak.upgrade() else { return };
            let pointer = x11::Window::of(&i.win).and_then(|x| x.pointer());
            st.set(pointer.zip(i.at.get()));
            if let Some(w) = g.widget() {
                w.set_cursor_from_name(Some("grabbing"));
            }
        });
        let (weak, st) = (Rc::downgrade(self), start.clone());
        g.connect_drag_update(move |_, _, _| {
            let (Some(i), Some((from, at))) = (weak.upgrade(), st.get()) else { return };
            let (Some(p), Some(s)) = (x11::Window::of(&i.win).and_then(|x| x.pointer()), i.win.surface()) else { return };
            let k = s.scale_factor();
            let d = s.display();
            // The monitor under the pointer, so that it can be carried to another one.
            let Some(m) = x11::monitor_at(&d, p.0 / k, p.1 / k).or_else(|| x11::monitor(&d, None)) else { return };
            let (x, y) = ((at.0 + p.0 - from.0) / k, (at.1 + p.1 - from.1) / k);
            let (w, h) = i.size();
            *i.place.borrow_mut() = Place::at(x, y, x11::workarea(&m), w, h, m.connector().map(|c| c.to_string()));
            i.place();
        });
        let weak = Rc::downgrade(self);
        g.connect_drag_end(move |g, _, _| {
            if let Some(w) = g.widget() {
                w.set_cursor_from_name(Some("grab"));
            }
            if let (Some(i), Some(_)) = (weak.upgrade(), start.take()) {
                moved(&i.place.borrow());
            }
        });
        panel.add_controller(g);
    }

    fn on_double_click(self: &Rc<Self>, panel: &gtk::Box, f: impl Fn() + 'static) {
        let g = gtk::GestureClick::new();
        // Where the second press found the graph: carrying it away right after a click is not a double click.
        let start = Rc::new(Cell::new(None));
        let (weak, st) = (Rc::downgrade(self), start.clone());
        g.connect_pressed(move |_, n, _, _| st.set(weak.upgrade().filter(|_| n == 2).and_then(|i| i.at.get())));
        let weak = Rc::downgrade(self);
        // On release, or the window underneath would get the rest of the click.
        g.connect_released(move |_, _, _, _| {
            if let (Some(i), Some(at)) = (weak.upgrade(), start.take()) {
                if i.at.get() == Some(at) {
                    f();
                }
            }
        });
        panel.add_controller(g);
    }
}

/// The part of a series between two times, with interpolated points at both ends.
fn window(q: &VecDeque<(f64, f32)>, start: f64, end: f64) -> Vec<(f64, f32)> {
    let at = |t: f64| {
        let n = q.partition_point(|p| p.0 <= t);
        let (a, b) = (q.get(n.checked_sub(1)?)?, q.get(n));
        Some((t, b.map_or(a.1, |b| a.1 + (b.1 - a.1) * ((t - a.0) / (b.0 - a.0)) as f32)))
    };
    let inner = q.iter().filter(|p| p.0 > start && p.0 < end).copied();
    at(start).into_iter().chain(inner).chain(at(end)).collect()
}

fn draw(hist: &History, r: &Row, top: &Cell<Option<f32>>, cr: &cairo::Context, w: f64, h: f64) -> Result<(), cairo::Error> {
    let end = collect::since_boot() - r.delay;
    let start = end - SPAN;
    let data: Vec<(Vec<(f64, f32)>, Hue)> =
        r.lines.iter().filter_map(|(id, hue)| Some((window(hist.series(id)?, start, end), *hue))).collect();
    let want = r.scale.top(data.iter().flat_map(|d| &d.0).map(|p| p.1).fold(0.0, f32::max));
    let scale = top.get().map_or(want, |t| t + (want - t) * 0.3);
    top.set(Some(scale));
    // Room on the right for the dot that marks the present.
    let px = |t: f64| (t - start) / SPAN * (w - 4.0);
    let py = |v: f32| h - 3.0 - (v / scale).clamp(0.0, 1.0) as f64 * (h - 6.0);
    for (d, hue) in &data {
        let (Some(first), Some(last)) = (d.first(), d.last()) else { continue };
        let (r, g, b) = hue.rgb();
        cr.new_path();
        for p in d {
            cr.line_to(px(p.0), py(p.1));
        }
        let line = cr.copy_path()?;
        cr.line_to(px(last.0), h);
        cr.line_to(px(first.0), h);
        cr.close_path();
        cr.set_source_rgba(r, g, b, 0.22);
        cr.fill()?;
        cr.append_path(&line);
        cr.set_source_rgb(r, g, b);
        cr.set_line_width(1.8);
        cr.set_line_join(cairo::LineJoin::Round);
        cr.stroke()?;
        cr.arc(px(last.0), py(last.1), 2.5, 0.0, std::f64::consts::TAU);
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.fill()?;
    }
    Ok(())
}

/// The few things GTK 4 no longer offers. GDK already links to Xlib.
mod x11 {
    use gtk::{gdk, glib::translate::*, prelude::*};
    use std::ffi::{c_int, c_long, c_uint, c_ulong, c_void};

    #[link(name = "X11")]
    unsafe extern "C" {
        fn XChangeWindowAttributes(d: *mut c_void, w: c_ulong, mask: c_ulong, a: *mut Attributes) -> c_int;
        fn XMoveWindow(d: *mut c_void, w: c_ulong, x: c_int, y: c_int) -> c_int;
        fn XDefaultRootWindow(d: *mut c_void) -> c_ulong;
        fn XQueryPointer(
            d: *mut c_void, w: c_ulong, root: *mut c_ulong, child: *mut c_ulong, root_x: *mut c_int, root_y: *mut c_int,
            x: *mut c_int, y: *mut c_int, mask: *mut c_uint,
        ) -> c_int;
        fn XFlush(d: *mut c_void) -> c_int;
    }
    // Part of libgtk-4.
    unsafe extern "C" {
        fn gdk_x11_surface_get_xid(s: *mut gdk::ffi::GdkSurface) -> c_ulong;
        fn gdk_x11_display_get_xdisplay(d: *mut gdk::ffi::GdkDisplay) -> *mut c_void;
        fn gdk_x11_display_get_primary_monitor(d: *mut gdk::ffi::GdkDisplay) -> *mut gdk::ffi::GdkMonitor;
        fn gdk_x11_monitor_get_workarea(m: *mut gdk::ffi::GdkMonitor, r: *mut gdk::ffi::GdkRectangle);
    }

    /// XSetWindowAttributes
    #[repr(C)]
    #[derive(Default)]
    struct Attributes {
        background_border: [c_ulong; 4],
        gravity_backing: [c_int; 3],
        planes_pixel: [c_ulong; 2],
        save_under: c_int,
        masks: [c_long; 2],
        override_redirect: c_int,
        colormap_cursor: [c_ulong; 2],
    }

    /// Only X11 is allowed as a backend in this process, so every display and surface is an X11 one.
    pub struct Window {
        display: *mut c_void,
        id: c_ulong,
    }

    impl Window {
        pub fn of(w: &gtk::Window) -> Option<Self> {
            let s = w.surface()?;
            // SAFETY: both objects are alive and belong to the X11 backend.
            unsafe {
                Some(Window {
                    display: gdk_x11_display_get_xdisplay(s.display().to_glib_none().0),
                    id: gdk_x11_surface_get_xid(s.to_glib_none().0),
                })
            }
        }

        /// Call before mapping. The window manager then never focuses, animates, lists or restacks it,
        /// and GNOME keeps such windows above all others on every workspace.
        pub fn bypass_window_manager(&self) {
            const OVERRIDE_REDIRECT: c_ulong = 1 << 9;
            let mut a = Attributes { override_redirect: 1, ..Default::default() };
            // SAFETY: the mask says that only the one field is read.
            unsafe { XChangeWindowAttributes(self.display, self.id, OVERRIDE_REDIRECT, &mut a) };
        }

        /// Where the pointer is on the screen, in device pixels.
        pub fn pointer(&self) -> Option<(i32, i32)> {
            let (mut root, mut child, mut mask) = (0, 0, 0);
            let (mut rx, mut ry, mut x, mut y) = (0, 0, 0, 0);
            // SAFETY: every out pointer is a live local.
            let same_screen = unsafe {
                let w = XDefaultRootWindow(self.display);
                XQueryPointer(self.display, w, &mut root, &mut child, &mut rx, &mut ry, &mut x, &mut y, &mut mask)
            };
            (same_screen != 0).then_some((rx, ry))
        }

        pub fn move_to(&self, x: i32, y: i32) {
            // SAFETY: plain request on a live window.
            unsafe {
                XMoveWindow(self.display, self.id, x, y);
                XFlush(self.display);
            }
        }
    }

    fn monitors(d: &gdk::Display) -> impl Iterator<Item = gdk::Monitor> {
        let l = d.monitors();
        (0..l.n_items()).filter_map(move |i| l.item(i).and_downcast())
    }

    /// The monitor of that name if it is connected, otherwise the primary one.
    pub fn monitor(d: &gdk::Display, name: Option<&str>) -> Option<gdk::Monitor> {
        let named = name.and_then(|n| monitors(d).find(|m| m.connector().as_deref() == Some(n)));
        // SAFETY: the primary monitor is borrowed or NULL; a new reference is taken.
        let primary = || unsafe { from_glib_none(gdk_x11_display_get_primary_monitor(d.to_glib_none().0)) };
        named.or_else(primary).or_else(|| monitors(d).next())
    }

    pub fn monitor_at(d: &gdk::Display, x: i32, y: i32) -> Option<gdk::Monitor> {
        monitors(d).find(|m| m.geometry().contains_point(x, y))
    }

    /// The monitor without its panels.
    pub fn workarea(m: &gdk::Monitor) -> gdk::Rectangle {
        let mut r = gdk::Rectangle::new(0, 0, 0, 0);
        // SAFETY: the monitor belongs to the X11 display and the rectangle is a live local.
        unsafe { gdk_x11_monitor_get_workarea(m.to_glib_none().0, r.to_glib_none_mut().0) };
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_stay_inside_the_work_area() {
        let a = gdk::Rectangle::new(100, 30, 1000, 700);
        let (w, h) = (200, 150);
        assert_eq!(Place::corner(Corner::TopLeft).origin(a, w, h), (100 + EDGE, 30 + EDGE));
        assert_eq!(Place::corner(Corner::BottomRight).origin(a, w, h), (1100 - w - EDGE, 730 - h - EDGE));
        for (x, y) in [(100, 30), (350, 90), (800, 40), (120, 500), (900, 580), (501, 306)] {
            assert_eq!(Place::at(x, y, a, w, h, None).origin(a, w, h), (x, y));
        }
        assert_eq!(Place::at(-50, 5000, a, w, h, None).origin(a, w, h), (100, 580));
        // Dropped near the right edge, it stays there on a smaller screen.
        let p = Place::at(880, 40, a, w, h, None);
        assert_eq!(p.origin(gdk::Rectangle::new(0, 0, 640, 480), w, h), (640 - w - 20, 10));
        assert_eq!(p.origin(gdk::Rectangle::new(0, 0, 100, 100), w, h), (0, 0));
    }

    #[test]
    fn window_interpolates_its_ends() {
        let q: VecDeque<(f64, f32)> = [(0.0, 0.0), (10.0, 10.0), (20.0, 0.0)].into();
        assert_eq!(window(&q, 5.0, 15.0), [(5.0, 5.0), (10.0, 10.0), (15.0, 5.0)]);
        assert_eq!(window(&q, -5.0, 5.0), [(0.0, 0.0), (5.0, 5.0)]);
        // Late samples hold the last value.
        assert_eq!(window(&q, 15.0, 25.0), [(15.0, 5.0), (20.0, 0.0), (25.0, 0.0)]);
    }
}
