use super::Ctx;
use crate::fmt;
use crate::i18n::t;
use gtk::{cairo, gdk, glib, prelude::*};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Validated for colour-vision deficiency on both Adwaita surfaces; each metric keeps its hue everywhere.
#[derive(Clone, Copy, PartialEq)]
pub enum Hue {
    Blue,
    Orange,
    Aqua,
    Green,
    Violet,
    Magenta,
}

impl Hue {
    pub fn rgb(self) -> (f64, f64, f64) {
        let dark = adw::StyleManager::default().is_dark();
        let v: u32 = match (self, dark) {
            (Hue::Blue, false) => 0x257de0,
            (Hue::Blue, true) => 0x338ced,
            (Hue::Orange, false) => 0xf47230,
            (Hue::Orange, true) => 0xe76624,
            (Hue::Aqua, false) => 0x00b894,
            (Hue::Aqua, true) => 0x00a888,
            (Hue::Green, false) => 0x008a17,
            (Hue::Green, true) => 0x0aac23,
            (Hue::Violet, false) => 0x6a4ce2,
            (Hue::Violet, true) => 0x9887ef,
            (Hue::Magenta, false) => 0xee7fac,
            (Hue::Magenta, true) => 0xe24d8b,
        };
        let c = |s: u32| ((v >> s) & 255) as f64 / 255.0;
        (c(16), c(8), c(0))
    }
}

#[derive(Clone)]
pub struct Line {
    pub id: String,
    pub hue: Hue,
    pub label: String,
}

pub fn line(id: impl Into<String>, hue: Hue, label: impl Into<String>) -> Line {
    Line { id: id.into(), hue, label: label.into() }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Scale {
    Percent,
    /// Percent, but zoomed in when everything is small.
    AutoPercent,
    Bytes,
    Rate,
    Temp,
    Watts,
}

impl Scale {
    pub fn show(self, v: f32) -> String {
        match self {
            Scale::Percent => fmt::percent(v),
            Scale::AutoPercent => fmt::percent1(v),
            Scale::Bytes => fmt::bytes(v as f64),
            Scale::Rate => fmt::rate(v as f64),
            Scale::Temp => fmt::temp(v),
            Scale::Watts => fmt::num(v as f64, 1, "W"),
        }
    }

    pub fn top(self, max: f32) -> f32 {
        match self {
            Scale::Percent | Scale::Temp => 100.0,
            Scale::AutoPercent => [5.0, 10.0, 25.0, 50.0].into_iter().find(|s| max <= *s).unwrap_or(100.0),
            Scale::Watts => [5.0, 10.0, 20.0, 50.0, 100.0].into_iter().find(|s| max <= *s).unwrap_or(max * 1.1),
            Scale::Bytes | Scale::Rate => {
                let mut unit = 1000f32;
                while unit * 1000.0 <= max {
                    unit *= 1000.0;
                }
                let steps = [1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0];
                steps.into_iter().map(|s| s * unit).find(|s| max <= *s).unwrap_or(max * 1.1).max(10_000.0)
            }
        }
    }
}

struct Inner {
    ctx: Rc<Ctx>,
    lines: RefCell<Vec<Line>>,
    scale: Scale,
    spark: bool,
    /// Overview charts share one cursor so that all of them show the same moment.
    shared: bool,
    cursor: Cell<Option<f64>>,
}

impl Inner {
    fn cursor(&self) -> Option<f64> {
        if self.shared { self.ctx.cursor.get() } else { self.cursor.get() }
    }
    fn set_cursor(&self, area: &gtk::DrawingArea, v: Option<f64>) {
        if self.shared {
            self.ctx.set_cursor(v, self.ctx.pinned.get());
        } else {
            self.cursor.set(v);
            area.queue_draw();
        }
    }
}

#[derive(Clone)]
pub struct Chart {
    pub area: gtk::DrawingArea,
    inner: Rc<Inner>,
}

const SPAN: f64 = crate::model::KEEP_SECS;
const SPARK_SPAN: f64 = 60.0;

impl Chart {
    pub fn new(ctx: &Rc<Ctx>, lines: Vec<Line>, scale: Scale, height: i32) -> Self {
        Self::build(ctx, lines, scale, height, false, false)
    }

    pub fn shared(ctx: &Rc<Ctx>, lines: Vec<Line>, scale: Scale, height: i32) -> Self {
        let c = Self::build(ctx, lines, scale, height, false, true);
        ctx.cursor_areas.borrow_mut().push(c.area.downgrade());
        c
    }

    pub fn spark(ctx: &Rc<Ctx>, line: Line, scale: Scale) -> Self {
        let c = Self::build(ctx, vec![line], scale, 24, true, false);
        c.area.set_content_width(56);
        c
    }

    fn build(ctx: &Rc<Ctx>, lines: Vec<Line>, scale: Scale, height: i32, spark: bool, shared: bool) -> Self {
        let area = gtk::DrawingArea::builder().content_height(height).hexpand(!spark).build();
        let inner = Rc::new(Inner {
            ctx: ctx.clone(),
            lines: RefCell::new(lines),
            scale,
            spark,
            shared,
            cursor: Cell::new(None),
        });
        let i = inner.clone();
        area.set_draw_func(move |a, cr, w, h| {
            let _ = draw(&i, a, cr, w as f64, h as f64);
        });
        if spark {
            area.set_accessible_role(gtk::AccessibleRole::Presentation);
        } else {
            interact(&area, &inner);
        }
        Chart { area, inner }
    }

    pub fn update(&self) {
        self.area.queue_draw();
        if self.inner.spark {
            return;
        }
        let h = self.inner.ctx.hist.borrow();
        let text: Vec<String> = self
            .inner
            .lines
            .borrow()
            .iter()
            .filter_map(|l| Some(format!("{} {}", l.label, self.inner.scale.show(h.series(&l.id)?.back()?.1))))
            .collect();
        self.area.update_property(&[gtk::accessible::Property::Label(&text.join(", "))]);
    }

    /// Legend for charts with more than one line.
    pub fn legend(&self) -> gtk::Box {
        let b = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        for l in self.inner.lines.borrow().iter() {
            b.append(&swatch(l.hue, 1.0, &l.label));
        }
        b
    }
}

pub fn swatch(hue: Hue, alpha: f64, label: &str) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let dot = gtk::DrawingArea::builder().content_width(10).content_height(10).valign(gtk::Align::Center).build();
    dot.set_draw_func(move |_, cr, w, h| {
        let (r, g, b) = hue.rgb();
        cr.set_source_rgba(r, g, b, alpha);
        rounded(cr, 0.0, 0.0, w as f64, h as f64, 3.0);
        let _ = cr.fill();
    });
    b.append(&dot);
    b.append(&gtk::Label::builder().label(label).css_classes(["caption", "dim-label"]).build());
    b
}

fn interact(area: &gtk::DrawingArea, inner: &Rc<Inner>) {
    let time_at = |i: &Inner, a: &gtk::DrawingArea, x: f64| {
        let now = i.ctx.hist.borrow().now;
        now - SPAN * (1.0 - (x / a.width().max(1) as f64).clamp(0.0, 1.0))
    };
    let m = gtk::EventControllerMotion::new();
    let (i, a) = (inner.clone(), area.downgrade());
    m.connect_motion(move |_, x, _| {
        let Some(a) = a.upgrade() else { return };
        if !(i.shared && i.ctx.pinned.get()) {
            i.set_cursor(&a, Some(time_at(&i, &a, x)));
        }
    });
    let (i, a) = (inner.clone(), area.downgrade());
    m.connect_leave(move |_| {
        let Some(a) = a.upgrade() else { return };
        if !(i.shared && i.ctx.pinned.get()) {
            i.set_cursor(&a, None);
        }
    });
    area.add_controller(m);

    if inner.shared {
        let c = gtk::GestureClick::new();
        let (i, a) = (inner.clone(), area.downgrade());
        c.connect_released(move |_, _, x, _| {
            let Some(a) = a.upgrade() else { return };
            i.ctx.set_cursor(Some(time_at(&i, &a, x)), true);
        });
        area.add_controller(c);
    }

    area.set_focusable(true);
    let k = gtk::EventControllerKey::new();
    let (i, a) = (inner.clone(), area.downgrade());
    k.connect_key_pressed(move |_, key, _, _| {
        let Some(a) = a.upgrade() else { return glib::Propagation::Proceed };
        let now = i.ctx.hist.borrow().now;
        let step = match key {
            gdk::Key::Left => -5.0,
            gdk::Key::Right => 5.0,
            gdk::Key::Escape if i.cursor().is_some() => {
                i.ctx.pinned.set(false);
                i.set_cursor(&a, None);
                return glib::Propagation::Stop;
            }
            _ => return glib::Propagation::Proceed,
        };
        let v = (i.cursor().unwrap_or(now) + step).clamp(now - SPAN, now);
        if i.shared {
            i.ctx.set_cursor(Some(v), true);
        } else {
            i.set_cursor(&a, Some(v));
        }
        glib::Propagation::Stop
    });
    area.add_controller(k);
}

pub fn rounded(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    use std::f64::consts::{FRAC_PI_2, PI};
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * FRAC_PI_2);
    cr.close_path();
}

fn text(a: &gtk::DrawingArea, s: &str) -> gtk::pango::Layout {
    let l = a.create_pango_layout(Some(s));
    let attrs = gtk::pango::AttrList::new();
    attrs.insert(gtk::pango::AttrFloat::new_scale(0.82));
    l.set_attributes(Some(&attrs));
    l
}

fn draw(i: &Inner, a: &gtk::DrawingArea, cr: &cairo::Context, w: f64, h: f64) -> Result<(), cairo::Error> {
    let hist = i.ctx.hist.borrow();
    let lines = i.lines.borrow();
    let span = if i.spark { SPARK_SPAN } else { SPAN };
    let start = hist.now - span;
    let ink = a.color();
    let ink = |alpha: f64| cr.set_source_rgba(ink.red() as f64, ink.green() as f64, ink.blue() as f64, alpha);

    // One extra point left of the window so that the line reaches the edge.
    let data: Vec<Vec<(f64, f32)>> = lines
        .iter()
        .map(|l| {
            hist.series(&l.id).map_or(vec![], |q| {
                let first = q.partition_point(|p| p.0 < start).saturating_sub(1);
                q.iter().skip(first).copied().collect()
            })
        })
        .collect();
    let max = data.iter().flatten().map(|p| p.1).fold(0.0, f32::max);
    let top = i.scale.top(max);
    let (y0, y1) = (1.5, h - 1.5);
    let px = |t: f64| (t - start) / span * w;
    let py = |v: f32| y1 - (v / top).clamp(0.0, 1.0) as f64 * (y1 - y0);

    rounded(cr, 0.0, 0.0, w, h, if i.spark { 4.0 } else { 8.0 });
    cr.clip();
    ink(0.045);
    cr.paint()?;
    if !i.spark {
        ink(0.09);
        cr.set_line_width(1.0);
        for k in 1..4 {
            let y = (h * k as f64 / 4.0).round() + 0.5;
            cr.move_to(0.0, y);
            cr.line_to(w, y);
        }
        cr.stroke()?;
    }

    for (l, d) in lines.iter().zip(&data) {
        let (Some(first), Some(last)) = (d.first(), d.last()) else { continue };
        let (r, g, b) = l.hue.rgb();
        cr.new_path();
        for p in d {
            cr.line_to(px(p.0), py(p.1));
        }
        let line = cr.copy_path()?;
        cr.line_to(px(last.0), h);
        cr.line_to(px(first.0), h);
        cr.close_path();
        cr.set_source_rgba(r, g, b, if lines.len() > 1 { 0.10 } else { 0.18 });
        cr.fill()?;
        cr.append_path(&line);
        cr.set_source_rgb(r, g, b);
        cr.set_line_width(if i.spark { 1.5 } else { 2.0 });
        cr.set_line_join(cairo::LineJoin::Round);
        cr.stroke()?;
    }
    if i.spark {
        return Ok(());
    }

    if h >= 70.0 {
        ink(0.55);
        cr.move_to(8.0, 5.0);
        pangocairo::functions::show_layout(cr, &text(a, &i.scale.show(top)));
    }

    let Some(cur) = i.cursor() else { return Ok(()) };
    let cur = cur.max(start);
    let mut rows = Vec::new();
    let mut at = None;
    for (l, d) in lines.iter().zip(&data) {
        let Some(p) = d.iter().min_by(|x, y| (x.0 - cur).abs().total_cmp(&(y.0 - cur).abs())) else { continue };
        at = Some(p.0);
        let v = i.scale.show(p.1);
        rows.push((if lines.len() > 1 { format!("{}  {v}", l.label) } else { v }, l.hue, p.1));
    }
    let Some(at) = at else { return Ok(()) };
    let x = px(at).clamp(1.0, w - 1.0);
    ink(0.45);
    cr.set_line_width(1.0);
    cr.move_to(x.round() + 0.5, 0.0);
    cr.line_to(x.round() + 0.5, h);
    cr.stroke()?;
    let dark = adw::StyleManager::default().is_dark();
    let surface = if dark { (0.21, 0.21, 0.23) } else { (1.0, 1.0, 1.0) };
    for (_, hue, v) in &rows {
        cr.arc(x, py(*v), 6.0, 0.0, std::f64::consts::TAU);
        cr.set_source_rgb(surface.0, surface.1, surface.2);
        cr.fill()?;
        cr.arc(x, py(*v), 4.0, 0.0, std::f64::consts::TAU);
        let (r, g, b) = hue.rgb();
        cr.set_source_rgb(r, g, b);
        cr.fill()?;
    }
    let mut body: Vec<String> = rows.into_iter().map(|r| r.0).collect();
    let age = hist.now - at;
    body.push(if age < 1.0 { t("now") } else { fmt::ago(age) });
    let l = text(a, &body.join("\n"));
    let (tw, th) = l.pixel_size();
    let (bw, bh) = (tw as f64 + 16.0, th as f64 + 10.0);
    let bx = if x + 10.0 + bw > w { x - 10.0 - bw } else { x + 10.0 };
    let (bx, by) = (bx.max(2.0), ((h - bh) / 2.0).max(0.0));
    rounded(cr, bx, by, bw, bh, 6.0);
    cr.set_source_rgba(surface.0, surface.1, surface.2, 0.95);
    cr.fill_preserve()?;
    ink(0.2);
    cr.stroke()?;
    ink(1.0);
    cr.move_to(bx + 8.0, by + 5.0);
    pangocairo::functions::show_layout(cr, &l);
    Ok(())
}
