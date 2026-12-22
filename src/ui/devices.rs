//! One page per piece of hardware, assembled from charts, tiles and tables.
use super::chart::{Chart, Hue, Line, Scale, line, rounded, swatch};
use super::{Ctx, Page};
use crate::collect::{Snapshot, gpu::Gpu, sys::*};
use crate::fmt;
use crate::i18n::{t, tf};
use adw::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Clone, PartialEq)]
pub enum DevKind {
    Cpu,
    Mem,
    Gpu(String),
    Disk(String),
    Net(String),
    Power,
}

pub struct Device {
    pub id: String,
    pub title: String,
    pub icon: &'static str,
    pub kind: DevKind,
    pub spark: Line,
    pub scale: Scale,
    pub text: Box<dyn Fn(&Snapshot) -> String>,
}

fn gpu<'a>(s: &'a Snapshot, id: &str) -> Option<&'a Gpu> {
    s.gpus.iter().find(|g| g.pci == id)
}
fn disk<'a>(s: &'a Snapshot, id: &str) -> Option<&'a Disk> {
    s.disks.iter().find(|d| d.dev == id)
}
fn net<'a>(s: &'a Snapshot, id: &str) -> Option<&'a Net> {
    s.nets.iter().find(|n| n.dev == id)
}

pub fn list(s: &Snapshot) -> Vec<Device> {
    let mut v = vec![
        Device {
            id: "cpu".into(),
            title: t("CPU"),
            icon: "computer-symbolic",
            kind: DevKind::Cpu,
            spark: line("cpu", Hue::Blue, ""),
            scale: Scale::Percent,
            text: Box::new(|s| {
                let temp = s.cpu.temp.map(|v| format!(" · {}", fmt::temp(v))).unwrap_or_default();
                format!("{}{temp}", fmt::percent(s.cpu.usage))
            }),
        },
        Device {
            id: "mem".into(),
            title: t("Memory"),
            icon: "media-flash-symbolic",
            kind: DevKind::Mem,
            spark: line("mem", Hue::Violet, ""),
            scale: Scale::Percent,
            text: Box::new(|s| {
                format!("{} / {}", fmt::bytes(s.mem.used() as f64), fmt::bytes(s.mem.total as f64))
            }),
        },
    ];
    for g in &s.gpus {
        let id = g.pci.clone();
        v.push(Device {
            id: format!("gpu.{id}"),
            title: if s.gpus.len() > 1 { format!("GPU · {}", g.vendor) } else { "GPU".into() },
            icon: "video-display-symbolic",
            kind: DevKind::Gpu(id.clone()),
            spark: line(format!("gpu.{id}"), Hue::Green, ""),
            scale: Scale::Percent,
            text: Box::new(move |s| match gpu(s, &id) {
                Some(g) if g.asleep => t("Asleep"),
                Some(g) => {
                    let temp = g.temp.map(|v| format!(" · {}", fmt::temp(v))).unwrap_or_default();
                    format!("{}{temp}", fmt::percent(g.usage))
                }
                None => String::new(),
            }),
        });
    }
    for d in &s.disks {
        let id = d.dev.clone();
        v.push(Device {
            id: format!("disk.{id}"),
            title: format!("{} · {id}", t("Disk")),
            icon: "drive-harddisk-symbolic",
            kind: DevKind::Disk(id.clone()),
            spark: line(format!("disk.{id}.a"), Hue::Orange, ""),
            scale: Scale::Percent,
            text: Box::new(move |s| disk(s, &id).map_or(String::new(), |d| fmt::rate(d.read + d.write))),
        });
    }
    // A cable that is not plugged in is not worth a sidebar entry. Name order keeps the list steady.
    let mut nets: Vec<&Net> = s.nets.iter().filter(|n| n.up).collect();
    nets.sort_by(|a, b| a.dev.cmp(&b.dev));
    for n in nets {
        let id = n.dev.clone();
        v.push(Device {
            id: format!("net.{id}"),
            title: if n.wireless { "Wi-Fi".into() } else { format!("{} · {id}", t("Network")) },
            icon: if n.wireless { "network-wireless-symbolic" } else { "network-wired-symbolic" },
            kind: DevKind::Net(id.clone()),
            spark: line(format!("net.{id}.rx"), Hue::Aqua, ""),
            scale: Scale::Rate,
            text: Box::new(move |s| {
                net(s, &id).map_or(String::new(), |n| format!("↓ {}  ↑ {}", fmt::rate(n.rx), fmt::rate(n.tx)))
            }),
        });
    }
    if !s.batteries.is_empty() || !s.sensors.is_empty() {
        let bat = s.batteries.first().map(|b| b.name.clone());
        v.push(Device {
            id: "power".into(),
            title: if bat.is_some() { t("Battery & Sensors") } else { t("Sensors") },
            icon: if bat.is_some() { "battery-good-symbolic" } else { "sensors-temperature-symbolic" },
            kind: DevKind::Power,
            spark: match bat {
                Some(b) => line(format!("bat.{b}"), Hue::Magenta, ""),
                None => line("cpu.temp", Hue::Magenta, ""),
            },
            scale: if s.batteries.is_empty() { Scale::Temp } else { Scale::Watts },
            text: Box::new(|s| match s.batteries.first() {
                Some(b) => format!("{} · {}", fmt::percent(b.percent), battery_state(b)),
                None => String::new(),
            }),
        });
    }
    v
}

fn battery_state(b: &Battery) -> String {
    match b.status.as_str() {
        "Charging" => t("Charging"),
        "Discharging" => t("On battery"),
        "Full" => t("Full"),
        "Not charging" => t("Plugged in"),
        _ => t("Unknown"),
    }
}

type Update = Box<dyn Fn(&Snapshot)>;

struct DevicePage {
    root: adw::ToolbarView,
    body: gtk::Box,
    charts: RefCell<Vec<Chart>>,
    updates: RefCell<Vec<Update>>,
}

impl Page for DevicePage {
    fn root(&self) -> gtk::Widget {
        self.root.clone().upcast()
    }
    fn update(&self, ctx: &Rc<Ctx>) {
        for c in self.charts.borrow().iter() {
            c.update();
        }
        let s = ctx.snap.borrow().clone();
        for u in self.updates.borrow().iter() {
            u(&s);
        }
    }
}

impl DevicePage {
    fn new(title: &str) -> Self {
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(24)
            .margin_start(16)
            .margin_end(16)
            .build();
        if !title.is_empty() {
            body.append(
                &gtk::Label::builder().label(title).css_classes(["title-2"]).xalign(0.0).wrap(true).selectable(true).build(),
            );
        }
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&adw::Clamp::builder().maximum_size(1100).tightening_threshold(1000).child(&body).build())
            .build();
        let root = adw::ToolbarView::builder().content(&scroll).build();
        root.add_top_bar(&adw::HeaderBar::new());
        DevicePage { root, body, charts: Default::default(), updates: Default::default() }
    }

    fn heading(&self, s: &str) {
        self.body
            .append(&gtk::Label::builder().label(s).css_classes(["heading"]).xalign(0.0).margin_top(8).build());
    }

    fn chart(&self, ctx: &Rc<Ctx>, title: &str, lines: Vec<Line>, scale: Scale, height: i32) {
        let many = lines.len() > 1;
        let c = Chart::new(ctx, lines, scale, height);
        let head = gtk::Box::builder().spacing(12).margin_top(8).build();
        head.append(&gtk::Label::builder().label(title).css_classes(["heading"]).xalign(0.0).hexpand(true).build());
        if many {
            head.append(&c.legend());
        }
        self.body.append(&head);
        self.body.append(&c.area);
        self.charts.borrow_mut().push(c);
    }

    /// Label/value tiles; a tile without a value hides itself.
    fn tiles(&self, items: Vec<Tile>) {
        let flow = gtk::FlowBox::builder()
            .homogeneous(true)
            .min_children_per_line(2)
            .max_children_per_line(5)
            .column_spacing(8)
            .row_spacing(8)
            .margin_top(8)
            .selection_mode(gtk::SelectionMode::None)
            .build();
        for (name, f) in items {
            let b = gtk::Box::builder().orientation(gtk::Orientation::Vertical).css_classes(["card", "tile"]).build();
            b.append(&gtk::Label::builder().label(&name).css_classes(["caption", "dim-label"]).xalign(0.0).build());
            let v = gtk::Label::builder()
                .css_classes(["value", "numeric"])
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            b.append(&v);
            let child = gtk::FlowBoxChild::builder().child(&b).focusable(false).build();
            flow.append(&child);
            self.updates.borrow_mut().push(Box::new(move |s| {
                let text = f(s);
                child.set_visible(text.is_some());
                if let Some(x) = text {
                    v.set_label(&x);
                    v.set_tooltip_text(Some(&x));
                }
            }));
        }
        self.body.append(&flow);
    }

    /// Rows that come and go, such as mounts and sensors: (title, subtitle, value, fraction).
    fn table(&self, title: &str, f: impl Fn(&Snapshot) -> Vec<(String, String, String, Option<f64>)> + 'static) {
        self.heading(title);
        let list = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
        self.body.append(&list);
        let rows: RefCell<Vec<(adw::ActionRow, gtk::Label, gtk::ProgressBar)>> = Default::default();
        let head = list.prev_sibling();
        self.updates.borrow_mut().push(Box::new(move |s| {
            let data = f(s);
            list.set_visible(!data.is_empty());
            if let Some(h) = &head {
                h.set_visible(!data.is_empty());
            }
            let mut rows = rows.borrow_mut();
            while rows.len() < data.len() {
                let r = adw::ActionRow::builder().use_markup(false).build();
                let bar = gtk::ProgressBar::builder().valign(gtk::Align::Center).width_request(120).build();
                let v = gtk::Label::builder().css_classes(["numeric", "dim-label"]).build();
                r.add_suffix(&bar);
                r.add_suffix(&v);
                list.append(&r);
                rows.push((r, v, bar));
            }
            for (i, (r, v, bar)) in rows.iter().enumerate() {
                r.set_visible(i < data.len());
                if let Some((title, sub, val, frac)) = data.get(i) {
                    r.set_title(title);
                    r.set_subtitle(sub);
                    v.set_label(val);
                    bar.set_visible(frac.is_some());
                    bar.set_fraction(frac.unwrap_or(0.0));
                }
            }
        }));
    }
}

type Tile = (String, Box<dyn Fn(&Snapshot) -> Option<String>>);

fn tile(name: String, f: impl Fn(&Snapshot) -> Option<String> + 'static) -> Tile {
    (name, Box::new(f))
}

pub fn page(ctx: &Rc<Ctx>, kind: &DevKind) -> Rc<dyn Page> {
    let snap = ctx.snap.borrow().clone();
    let psi_note = t("Share of time in which something had to wait");
    Rc::new(match kind {
        DevKind::Cpu => {
            let p = DevicePage::new(&snap.cpu.model);
            p.chart(ctx, &t("Usage"), vec![line("cpu", Hue::Blue, t("CPU"))], Scale::Percent, 180);
            p.tiles(vec![
                tile(t("Usage"), |s| Some(fmt::percent(s.cpu.usage))),
                tile(t("Speed"), |s| (s.cpu.mhz > 0.0).then(|| fmt::num(s.cpu.mhz as f64 / 1000.0, 2, "GHz"))),
                tile(t("Temperature"), |s| s.cpu.temp.map(fmt::temp)),
                tile(t("Load (1 min)"), |s| Some(fmt::num(s.cpu.load[0] as f64, 2, "").trim().into())),
                tile(t("Uptime"), |s| Some(fmt::duration(s.uptime))),
            ]);
            p.heading(&t("Cores"));
            let grid = gtk::FlowBox::builder()
                .homogeneous(true)
                .min_children_per_line(2)
                .max_children_per_line(if snap.cpu.cores.len() > 24 { 8 } else { 4 })
                .column_spacing(8)
                .row_spacing(8)
                .selection_mode(gtk::SelectionMode::None)
                .build();
            for i in 0..snap.cpu.cores.len() {
                let b = gtk::Box::new(gtk::Orientation::Vertical, 2);
                let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let n = gtk::Label::builder().label(i.to_string()).css_classes(["caption", "dim-label"]).build();
                let v = gtk::Label::builder().css_classes(["caption", "numeric"]).hexpand(true).xalign(1.0).build();
                h.append(&n);
                h.append(&v);
                let c = Chart::new(ctx, vec![line(format!("cpu.{i}"), Hue::Blue, t("Core"))], Scale::Percent, 46);
                b.append(&h);
                b.append(&c.area);
                p.charts.borrow_mut().push(c);
                grid.append(&gtk::FlowBoxChild::builder().child(&b).focusable(false).width_request(110).build());
                p.updates.borrow_mut().push(Box::new(move |s| {
                    v.set_label(&s.cpu.cores.get(i).map_or(String::new(), |c| fmt::percent(*c)));
                }));
            }
            p.body.append(&grid);
            if snap.psi.cpu.is_some() {
                let l = vec![line("psi.cpu", Hue::Orange, t("Waiting"))];
                p.chart(ctx, &tf("Pressure: {}", &[&psi_note]), l, Scale::AutoPercent, 90);
            }
            p
        }
        DevKind::Mem => {
            let p = DevicePage::new(&fmt::bytes(snap.mem.total as f64));
            p.body.append(&composition(&p));
            let mut lines = vec![line("mem", Hue::Violet, t("Memory"))];
            if snap.mem.swap_total > 0 {
                lines.push(line("swap", Hue::Orange, t("Swap")));
            }
            p.chart(ctx, &t("Usage"), lines, Scale::Percent, 180);
            p.tiles(vec![
                tile(t("Available"), |s| Some(fmt::bytes(s.mem.available as f64))),
                tile(t("Cache"), |s| Some(fmt::bytes(s.mem.cached as f64))),
                tile(t("Swap used"), |s| (s.mem.swap_total > 0).then(|| fmt::bytes(s.mem.swap_used() as f64))),
                tile(t("Compressed (zswap)"), |s| (s.mem.zswap > 0).then(|| fmt::bytes(s.mem.zswap as f64))),
                tile(t("Waiting to be written"), |s| Some(fmt::bytes(s.mem.dirty as f64))),
            ]);
            if snap.psi.mem.is_some() {
                let l = vec![line("psi.mem", Hue::Orange, t("Waiting"))];
                p.chart(ctx, &tf("Pressure: {}", &[&psi_note]), l, Scale::AutoPercent, 90);
            }
            p
        }
        DevKind::Gpu(id) => {
            let g = gpu(&snap, id).cloned().unwrap_or_default();
            let p = DevicePage::new(&g.name);
            let banner = adw::Banner::builder()
                .title(t("This GPU is powered down to save energy. Gözcü does not wake it up."))
                .build();
            p.root.add_top_bar(&banner);
            let i = id.clone();
            p.updates.borrow_mut().push(Box::new(move |s| {
                banner.set_revealed(gpu(s, &i).is_some_and(|g| g.asleep));
            }));
            p.chart(ctx, &t("Usage"), vec![line(format!("gpu.{id}"), Hue::Green, "GPU")], Scale::Percent, 180);
            if g.vram_total.is_some() || g.vendor != "Intel" {
                let l = vec![line(format!("gpu.{id}.vram"), Hue::Violet, t("Video memory"))];
                p.chart(ctx, &t("Video memory"), l, Scale::Percent, 110);
            }
            let f = |get: fn(&Gpu) -> Option<String>| {
                let id = id.clone();
                move |s: &Snapshot| gpu(s, &id).filter(|g| !g.asleep).and_then(get)
            };
            p.tiles(vec![
                tile(t("Usage"), f(|g| Some(fmt::percent(g.usage)))),
                tile(t("Video engine"), f(|g| g.video.map(fmt::percent))),
                tile(t("Memory used"), f(|g| g.vram_used.map(|v| fmt::bytes(v as f64)))),
                tile(t("Temperature"), f(|g| g.temp.map(fmt::temp))),
                tile(t("Power"), f(|g| g.watts.map(|w| fmt::num(w as f64, 1, "W")))),
                tile(t("Speed"), f(|g| g.mhz.map(|m| fmt::num(m as f64, 0, "MHz")))),
            ]);
            if g.vendor == "Intel" {
                p.body.append(
                    &gtk::Label::builder()
                        .label(t("Counts your own programs only; the driver hides the others."))
                        .css_classes(["caption", "dim-label"])
                        .xalign(0.0)
                        .wrap(true)
                        .build(),
                );
            }
            p
        }
        DevKind::Disk(id) => {
            let d = disk(&snap, id).cloned().unwrap_or_default();
            let name = if d.model.is_empty() { d.dev.clone() } else { d.model.clone() };
            let p = DevicePage::new(&name);
            let lines = vec![
                line(format!("disk.{id}.r"), Hue::Orange, t("Read")),
                line(format!("disk.{id}.w"), Hue::Blue, t("Write")),
            ];
            p.chart(ctx, &t("Transfer"), lines, Scale::Rate, 180);
            p.chart(ctx, &t("Active time"), vec![line(format!("disk.{id}.a"), Hue::Orange, t("Active"))], Scale::Percent, 90);
            let f = |get: fn(&Disk) -> Option<String>| {
                let id = id.clone();
                move |s: &Snapshot| disk(s, &id).and_then(get)
            };
            p.tiles(vec![
                tile(t("Read"), f(|d| Some(fmt::rate(d.read)))),
                tile(t("Write"), f(|d| Some(fmt::rate(d.write)))),
                tile(t("Active"), f(|d| Some(fmt::percent(d.active)))),
                tile(t("Temperature"), f(|d| d.temp.map(fmt::temp))),
                tile(t("Capacity"), f(|d| Some(fmt::bytes(d.size as f64)))),
            ]);
            let id = id.clone();
            p.table(&t("File systems"), move |s| {
                // LVM and LUKS volumes cannot be attributed by name; show them on every disk.
                let mine = |m: &&Mount| m.source.starts_with(&format!("/dev/{id}")) || m.source.starts_with("/dev/mapper/");
                s.mounts
                    .iter()
                    .filter(mine)
                    .map(|m| {
                        let free = tf("{} free", &[&fmt::bytes(m.avail as f64)]);
                        (m.path.clone(), format!("{} · {}", m.fs, m.source), free, Some(m.fraction()))
                    })
                    .collect()
            });
            p
        }
        DevKind::Net(id) => {
            let p = DevicePage::new(id);
            let lines = vec![
                line(format!("net.{id}.rx"), Hue::Aqua, t("Download")),
                line(format!("net.{id}.tx"), Hue::Orange, t("Upload")),
            ];
            p.chart(ctx, &t("Transfer"), lines, Scale::Rate, 180);
            let f = |get: fn(&Net) -> Option<String>| {
                let id = id.clone();
                move |s: &Snapshot| net(s, &id).and_then(get)
            };
            p.tiles(vec![
                tile(t("Download"), f(|n| Some(fmt::rate(n.rx)))),
                tile(t("Upload"), f(|n| Some(fmt::rate(n.tx)))),
                tile(t("Downloaded since boot"), f(|n| Some(fmt::bytes(n.rx_total as f64)))),
                tile(t("Uploaded since boot"), f(|n| Some(fmt::bytes(n.tx_total as f64)))),
                tile(t("Link speed"), f(|n| n.speed.map(|v| fmt::num(v, 0, "Mb/s")))),
            ]);
            let id = id.clone();
            p.table(&t("Addresses"), move |s| {
                let a = net(s, &id).map(|n| n.addrs.clone()).unwrap_or_default();
                a.into_iter()
                    .map(|a| {
                        let v = if a.contains(':') { "IPv6" } else { "IPv4" };
                        (a, String::new(), v.into(), None)
                    })
                    .collect()
            });
            p
        }
        DevKind::Power => {
            let p = DevicePage::new("");
            for b in &snap.batteries {
                let id = b.name.clone();
                p.chart(ctx, &t("Battery power"), vec![line(format!("bat.{id}"), Hue::Magenta, t("Power"))], Scale::Watts, 130);
                let f = |get: fn(&Battery) -> Option<String>| {
                    let id = id.clone();
                    move |s: &Snapshot| s.batteries.iter().find(|b| b.name == id).and_then(get)
                };
                p.tiles(vec![
                    tile(t("Charge"), f(|b| Some(fmt::percent(b.percent)))),
                    tile(t("State"), f(|b| Some(battery_state(b)))),
                    tile(t("Remaining"), f(|b| b.hours.map(|h| fmt::duration(h as f64 * 3600.0)))),
                    tile(t("Health"), f(|b| b.health.map(fmt::percent))),
                    tile(t("Charge cycles"), f(|b| b.cycles.map(|c| c.to_string()))),
                ]);
            }
            for (title, kind) in [(t("Temperatures"), SensorKind::Temp), (t("Fans"), SensorKind::Fan)] {
                p.table(&title, move |s| {
                    s.sensors
                        .iter()
                        .filter(|x| x.kind == kind)
                        .map(|x| {
                            let temp = kind == SensorKind::Temp;
                            let v = if temp { fmt::temp(x.value) } else { fmt::num(x.value as f64, 0, "RPM") };
                            (x.label.clone(), x.chip.clone(), v, temp.then_some(x.value as f64 / 100.0))
                        })
                        .collect()
                });
            }
            p
        }
    })
}

/// Used, cache and free as one bar.
fn composition(p: &DevicePage) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let parts: Rc<Cell<(f64, f64)>> = Rc::new(Cell::new((0.0, 0.0)));
    let area = gtk::DrawingArea::builder().content_height(22).build();
    let q = parts.clone();
    area.set_draw_func(move |a, cr, w, h| {
        let (w, h) = (w as f64, h as f64);
        let (used, cache) = q.get();
        let (r, g, bl) = Hue::Violet.rgb();
        let ink = a.color();
        rounded(cr, 0.0, 0.0, w, h, 6.0);
        cr.clip();
        let (x1, x2) = (w * used, w * (used + cache));
        cr.set_source_rgb(r, g, bl);
        cr.rectangle(0.0, 0.0, x1, h);
        let _ = cr.fill();
        cr.set_source_rgba(r, g, bl, 0.4);
        cr.rectangle(x1 + 2.0, 0.0, (x2 - x1 - 2.0).max(0.0), h);
        let _ = cr.fill();
        cr.set_source_rgba(ink.red() as f64, ink.green() as f64, ink.blue() as f64, 0.1);
        cr.rectangle(x2 + 2.0, 0.0, (w - x2 - 2.0).max(0.0), h);
        let _ = cr.fill();
    });
    let legend = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let used = swatch(Hue::Violet, 1.0, "");
    let cache = swatch(Hue::Violet, 0.4, "");
    let free = gtk::Label::builder().css_classes(["caption", "dim-label"]).build();
    legend.append(&used);
    legend.append(&cache);
    legend.append(&free);
    b.append(&area);
    b.append(&legend);
    let label = |b: &gtk::Box| b.last_child().and_downcast::<gtk::Label>().unwrap();
    let (lu, lc) = (label(&used), label(&cache));
    p.updates.borrow_mut().push(Box::new(move |s| {
        let m = &s.mem;
        let total = m.total.max(1) as f64;
        let cache = m.available.saturating_sub(m.free);
        parts.set((m.used() as f64 / total, cache as f64 / total));
        area.queue_draw();
        lu.set_label(&tf("Used {}", &[&fmt::bytes(m.used() as f64)]));
        lc.set_label(&tf("Reclaimable cache {}", &[&fmt::bytes(cache as f64)]));
        free.set_label(&tf("Free {}", &[&fmt::bytes(m.free as f64)]));
    }));
    b
}
