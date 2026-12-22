//! The graph above all windows. Clicks go through it to whatever is underneath.
use crate::collect::{self, Cmd, Collector, Snapshot};
use crate::i18n::t;
use crate::model::History;
use crate::ui::chart::{Hue, Scale, rounded};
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
/// The graph runs this many seconds late, so that the next sample is there before it is drawn.
const DELAY: f64 = 1.25;
const SPAN: f64 = 60.0;
const WIDTH: i32 = 250;
const ROW: i32 = 56;
const GAP: i32 = 4;
const PAD: i32 = 6;
/// Distance to the edges of the screen.
const EDGE: i32 = 12;
/// Height of the text line above each graph.
const TEXT: f64 = 24.0;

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

    /// Where a window of this size goes inside `area`.
    fn origin(self, area: gdk::Rectangle, w: i32, h: i32) -> (i32, i32) {
        let (left, top) = (area.x() + EDGE, area.y() + EDGE);
        let (right, bottom) = (area.x() + area.width() - w - EDGE, area.y() + area.height() - h - EDGE);
        match self {
            Corner::TopLeft => (left, top),
            Corner::TopRight => (right, top),
            Corner::BottomLeft => (left, bottom),
            Corner::BottomRight => (right, bottom),
        }
    }
}

struct Row {
    label: String,
    lines: &'static [(&'static str, Hue)],
    scale: Scale,
    text: fn(&Snapshot) -> String,
}

fn rows() -> [Row; 4] {
    [
        Row {
            label: t("CPU"),
            lines: &[("cpu", Hue::Blue)],
            scale: Scale::AutoPercent,
            text: |s| {
                let temp = s.cpu.temp.map(|v| format!("{}  ", fmt::temp(v))).unwrap_or_default();
                format!("{temp}{}", fmt::percent(s.cpu.usage))
            },
        },
        Row {
            label: t("Memory"),
            lines: &[("mem", Hue::Violet)],
            scale: Scale::Percent,
            text: |s| fmt::percent(s.mem.used() as f32 / s.mem.total.max(1) as f32 * 100.0),
        },
        Row {
            label: t("Disk"),
            lines: &[("disk.r", Hue::Orange), ("disk.w", Hue::Blue)],
            scale: Scale::Rate,
            text: |s| fmt::rate(s.disks.iter().map(|d| d.read + d.write).sum()),
        },
        Row {
            label: t("Network"),
            lines: &[("net.rx", Hue::Aqua), ("net.tx", Hue::Orange)],
            scale: Scale::Rate,
            text: |s| {
                let (rx, tx) = s.nets.iter().fold((0.0, 0.0), |a, n| (a.0 + n.rx, a.1 + n.tx));
                format!("↓ {}  ↑ {}", fmt::rate(rx), fmt::rate(tx))
            },
        },
    ]
}

struct Inner {
    win: gtk::Window,
    corner: Cell<Corner>,
    /// Position last asked for, in device pixels.
    at: Cell<Option<(i32, i32)>>,
    hist: RefCell<History>,
    snap: RefCell<Snapshot>,
    /// Current top of each graph; glides to a new scale instead of jumping.
    tops: RefCell<Vec<f32>>,
    /// Label and value of each row. Shaping text is too slow to repeat for every frame.
    texts: RefCell<Vec<(gtk::pango::Layout, gtk::pango::Layout)>>,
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

impl Overlay {
    pub fn new(app: &adw::Application, corner: Corner) -> Self {
        let css = gtk::CssProvider::new();
        css.load_from_string("window.gozcu-overlay { background: none; box-shadow: none; }");
        gtk::style_context_add_provider_for_display(
            &gdk::Display::default().expect("display"),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let rows = rows();
        let n = rows.len() as i32;
        let area = gtk::DrawingArea::builder()
            .content_width(WIDTH)
            .content_height(n * ROW + (n - 1) * GAP + 2 * PAD)
            .build();
        let win = gtk::Window::builder()
            .application(app)
            .title(t("Gözcü"))
            .decorated(false)
            .resizable(false)
            .focusable(false)
            .can_focus(false)
            .css_classes(["gozcu-overlay"])
            .child(&area)
            .build();
        let inner = Rc::new(Inner {
            win: win.clone(),
            corner: Cell::new(corner),
            at: Default::default(),
            hist: Default::default(),
            snap: Default::default(),
            tops: Default::default(),
            texts: Default::default(),
        });
        let weak = Rc::downgrade(&inner);
        area.set_draw_func(move |a, cr, w, _| {
            if let Some(i) = weak.upgrade() {
                let _ = draw(&i, &rows, a, cr, w as f64);
            }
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

        let weak = area.downgrade();
        glib::timeout_add_local(FRAME, move || match weak.upgrade() {
            Some(a) => {
                a.queue_draw();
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
                *i.snap.borrow_mut() = *s;
                i.texts.borrow_mut().clear();
                // Follows monitors and panels that come, go or change size.
                i.place();
            }
        });
        win.present();
        Overlay { inner, _cmd: cmd }
    }

    pub fn place(&self, c: Corner) {
        self.inner.corner.set(c);
        self.inner.place();
    }
}

impl Inner {
    fn place(&self) {
        let (Some(x), Some(s)) = (x11::Window::of(&self.win), self.win.surface()) else { return };
        // Clicks belong to the window below.
        s.set_input_region(Some(&cairo::Region::create()));
        let Some(area) = x11::workarea(&s.display()) else { return };
        let (w, h) = (self.win.width().max(WIDTH), self.win.height());
        if h == 0 {
            return;
        }
        let (px, py) = self.corner.get().origin(area, w, h);
        let k = s.scale_factor();
        let at = (px * k, py * k);
        if self.at.replace(Some(at)) != Some(at) {
            x.move_to(at.0, at.1);
        }
    }
}

fn label(a: &gtk::DrawingArea, s: &str, bold: bool) -> gtk::pango::Layout {
    let l = a.create_pango_layout(Some(s));
    let attrs = gtk::pango::AttrList::new();
    attrs.insert(gtk::pango::AttrFloat::new_scale(0.95));
    let weight = if bold { gtk::pango::Weight::Bold } else { gtk::pango::Weight::Medium };
    attrs.insert(gtk::pango::AttrInt::new_weight(weight));
    // Digits of equal width, so that the numbers do not wobble.
    attrs.insert(gtk::pango::AttrFontFeatures::new("tnum"));
    l.set_attributes(Some(&attrs));
    l
}

/// White with a dark edge, readable on any wallpaper.
fn put(cr: &cairo::Context, l: &gtk::pango::Layout, x: f64, y: f64, alpha: f64) {
    for (dx, dy, c, a) in [(0.0, 1.0, 0.0, 0.7), (0.0, 0.0, 1.0, alpha)] {
        cr.set_source_rgba(c, c, c, a);
        cr.move_to(x + dx, y + dy);
        pangocairo::functions::show_layout(cr, l);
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

fn draw(i: &Inner, rows: &[Row], a: &gtk::DrawingArea, cr: &cairo::Context, w: f64) -> Result<(), cairo::Error> {
    let (hist, snap, mut tops) = (i.hist.borrow(), i.snap.borrow(), i.tops.borrow_mut());
    let mut texts = i.texts.borrow_mut();
    let end = collect::since_boot() - DELAY;
    let start = end - SPAN;
    let (x0, w, h) = (PAD as f64, w - 2.0 * PAD as f64, ROW as f64);
    for (n, r) in rows.iter().enumerate() {
        let y0 = (PAD + n as i32 * (ROW + GAP)) as f64;
        cr.save()?;
        rounded(cr, x0, y0, w, h, 8.0);
        cr.clip();
        cr.set_source_rgba(0.05, 0.05, 0.07, 0.74);
        cr.paint()?;
        let data: Vec<(Vec<(f64, f32)>, Hue)> =
            r.lines.iter().filter_map(|(id, hue)| Some((window(hist.series(id)?, start, end), *hue))).collect();
        let want = r.scale.top(data.iter().flat_map(|d| &d.0).map(|p| p.1).fold(0.0, f32::max));
        if tops.len() <= n {
            tops.push(want);
        }
        tops[n] += (want - tops[n]) * 0.3;
        let top = tops[n].max(f32::MIN_POSITIVE);
        // Room on the right for the dot that marks the present.
        let px = |t: f64| x0 + (t - start) / SPAN * (w - 7.0);
        let py = |v: f32| y0 + h - 4.0 - (v / top).clamp(0.0, 1.0) as f64 * (h - TEXT - 7.0);
        for (d, hue) in &data {
            let (Some(first), Some(last)) = (d.first(), d.last()) else { continue };
            cr.new_path();
            for p in d {
                cr.line_to(px(p.0), py(p.1));
            }
            let line = cr.copy_path()?;
            cr.line_to(px(last.0), y0 + h);
            cr.line_to(px(first.0), y0 + h);
            cr.close_path();
            let (r, g, b) = hue.rgb();
            cr.set_source_rgba(r, g, b, 0.28);
            cr.fill()?;
            cr.append_path(&line);
            cr.set_source_rgb(r, g, b);
            cr.set_line_width(2.0);
            cr.set_line_join(cairo::LineJoin::Round);
            cr.stroke()?;
            cr.arc(px(last.0), py(last.1), 3.0, 0.0, std::f64::consts::TAU);
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.fill()?;
        }
        cr.restore()?;
        if texts.len() <= n {
            let value = if snap.t > 0.0 { (r.text)(&snap) } else { String::new() };
            texts.push((label(a, &r.label, false), label(a, &value, true)));
        }
        let (name, value) = &texts[n];
        put(cr, name, x0 + 8.0, y0 + 3.0, 0.95);
        put(cr, value, x0 + w - 8.0 - value.pixel_size().0 as f64, y0 + 3.0, 1.0);
    }
    Ok(())
}

/// The few things GTK 4 no longer offers. GDK already links to Xlib.
mod x11 {
    use gtk::{gdk, glib::translate::*, prelude::*};
    use std::ffi::{c_int, c_long, c_ulong, c_void};

    #[link(name = "X11")]
    unsafe extern "C" {
        fn XChangeWindowAttributes(d: *mut c_void, w: c_ulong, mask: c_ulong, a: *mut Attributes) -> c_int;
        fn XMoveWindow(d: *mut c_void, w: c_ulong, x: c_int, y: c_int) -> c_int;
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

        pub fn move_to(&self, x: i32, y: i32) {
            // SAFETY: plain request on a live window.
            unsafe {
                XMoveWindow(self.display, self.id, x, y);
                XFlush(self.display);
            }
        }
    }

    /// The primary monitor without its panels.
    pub fn workarea(d: &gdk::Display) -> Option<gdk::Rectangle> {
        // SAFETY: the primary monitor is borrowed or NULL; a new reference is taken.
        let primary: Option<gdk::Monitor> =
            unsafe { from_glib_none(gdk_x11_display_get_primary_monitor(d.to_glib_none().0)) };
        let m = primary.or_else(|| d.monitors().item(0).and_downcast())?;
        let mut r = gdk::Rectangle::new(0, 0, 0, 0);
        // SAFETY: the monitor belongs to the X11 display and the rectangle is a live local.
        unsafe { gdk_x11_monitor_get_workarea(m.to_glib_none().0, r.to_glib_none_mut().0) };
        Some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_stay_inside_the_work_area() {
        let a = gdk::Rectangle::new(100, 30, 1000, 700);
        assert_eq!(Corner::TopLeft.origin(a, 200, 150), (100 + EDGE, 30 + EDGE));
        assert_eq!(Corner::BottomRight.origin(a, 200, 150), (1100 - 200 - EDGE, 730 - 150 - EDGE));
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
