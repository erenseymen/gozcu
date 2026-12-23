use super::chart::{Chart, Hue, Line, Scale, line};
use super::{Ctx, Page};
use crate::collect::{Snapshot, gpu::Gpu};
use crate::fmt;
use crate::i18n::{t, tf};
use crate::model::{self, Key, Severity};
use adw::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

type Text = Box<dyn Fn(&Snapshot) -> Option<(String, String)>>;

struct Card {
    chart: Chart,
    value: gtk::Label,
    sub: gtk::Label,
    widget: gtk::Box,
    text: Text,
}

struct TopRow {
    row: gtk::ListBoxRow,
    name: gtk::Label,
    value: gtk::Label,
    bar: gtk::ProgressBar,
}

struct TopList {
    list: gtk::ListBox,
    rows: Vec<TopRow>,
    /// Shown when there is nothing to list.
    empty: gtk::Label,
    keys: Rc<RefCell<Vec<Key>>>,
}

/// What the overview shows about one GPU.
struct GpuPane {
    pci: String,
    card: Card,
    top: TopList,
}

pub struct Overview {
    root: adw::ToolbarView,
    findings: gtk::ListBox,
    shown: RefCell<Vec<String>>,
    targets: Rc<RefCell<Vec<Option<Key>>>>,
    cards: Vec<Card>,
    gpus: RefCell<Vec<GpuPane>>,
    card_flow: gtk::FlowBox,
    top_flow: gtk::FlowBox,
    when: gtk::Label,
    live: gtk::Button,
    cpu: TopList,
    mem: TopList,
}

fn card(
    ctx: &Rc<Ctx>,
    title: &str,
    lines: Vec<Line>,
    scale: Scale,
    text: impl Fn(&Snapshot) -> Option<(String, String)> + 'static,
) -> Card {
    let widget = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .css_classes(["card", "metric"])
        .build();
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    head.append(&gtk::Label::builder().label(title).css_classes(["heading"]).xalign(0.0).hexpand(true).build());
    let value = gtk::Label::builder().css_classes(["value", "numeric"]).build();
    head.append(&value);
    widget.append(&head);
    let many = lines.len() > 1;
    let chart = Chart::shared(ctx, lines, scale, 86);
    widget.append(&chart.area);
    let foot = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let sub = gtk::Label::builder()
        .css_classes(["caption", "dim-label", "numeric"])
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    foot.append(&sub);
    if many {
        foot.append(&chart.legend());
    }
    widget.append(&foot);
    widget.set_width_request(280);
    Card { chart, value, sub, widget, text: Box::new(text) }
}

fn top_list(ctx: &Rc<Ctx>, class: &str) -> TopList {
    let list = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
    let rows = (0..5)
        .map(|_| {
            let b = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .margin_top(8)
                .margin_bottom(8)
                .margin_start(12)
                .margin_end(12)
                .build();
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let name = gtk::Label::builder()
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            let value = gtk::Label::builder().css_classes(["numeric", "dim-label"]).build();
            h.append(&name);
            h.append(&value);
            let bar = gtk::ProgressBar::new();
            bar.add_css_class(class);
            b.append(&h);
            b.append(&bar);
            let row = gtk::ListBoxRow::builder().child(&b).build();
            list.append(&row);
            TopRow { row, name, value, bar }
        })
        .collect();
    let empty = gtk::Label::builder().css_classes(["dim-label"]).margin_top(18).margin_bottom(18).wrap(true).build();
    let row = gtk::ListBoxRow::builder().child(&empty).activatable(false).focusable(false).build();
    empty.bind_property("visible", &row, "visible").sync_create().build();
    empty.set_visible(false);
    list.append(&row);
    let keys: Rc<RefCell<Vec<Key>>> = Default::default();
    let (k, c) = (keys.clone(), Rc::downgrade(ctx));
    list.connect_row_activated(move |_, r| {
        let key = k.borrow().get(r.index() as usize).cloned();
        if let (Some(key), Some(c)) = (key, c.upgrade()) {
            c.reveal(&key);
        }
    });
    TopList { list, rows, empty, keys }
}

impl TopList {
    fn fill(&self, items: impl Iterator<Item = (Rc<str>, Key, String, f64)>) {
        let items: Vec<_> = items.collect();
        for (i, r) in self.rows.iter().enumerate() {
            r.row.set_visible(i < items.len());
            if let Some((n, _, v, f)) = items.get(i) {
                r.name.set_label(n);
                r.value.set_label(v);
                r.bar.set_fraction(f.clamp(0.0, 1.0));
            }
        }
        self.empty.set_visible(items.is_empty());
        *self.keys.borrow_mut() = items.into_iter().map(|i| i.1).collect();
    }
}

fn two_columns() -> gtk::FlowBox {
    gtk::FlowBox::builder()
        .homogeneous(true)
        .min_children_per_line(1)
        .max_children_per_line(2)
        .column_spacing(12)
        .row_spacing(12)
        .selection_mode(gtk::SelectionMode::None)
        .build()
}

fn put(flow: &gtk::FlowBox, w: &gtk::Box) {
    flow.append(w);
    if let Some(p) = w.parent() {
        p.set_focusable(false);
    }
}

fn titled(title: &str, l: &TopList) -> gtk::Box {
    let b = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).width_request(280).build();
    b.append(&gtk::Label::builder().label(title).css_classes(["heading"]).xalign(0.0).build());
    b.append(&l.list);
    b
}

fn gpu_title(g: &Gpu) -> String {
    if g.integrated { t("Integrated GPU") } else { t("Dedicated GPU") }
}

fn gpu_card(ctx: &Rc<Ctx>, g: &Gpu) -> Card {
    let pci = g.pci.clone();
    card(ctx, &gpu_title(g), vec![line(format!("gpu.{pci}"), Hue::Green, t("GPU"))], Scale::Percent, move |s| {
        let g = s.gpus.iter().find(|g| g.pci == pci)?;
        if g.asleep {
            return Some((t("Asleep"), g.name.clone()));
        }
        let temp = g.temp.map(|v| format!("{} · ", fmt::temp(v))).unwrap_or_default();
        Some((fmt::percent(g.usage), format!("{temp}{}", g.name)))
    })
}

pub fn new(ctx: &Rc<Ctx>) -> Rc<dyn Page> {
    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(16)
        .margin_end(16)
        .build();
    let findings = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
    body.append(&findings);

    let cards = vec![
        card(ctx, &t("CPU"), vec![line("cpu", Hue::Blue, t("CPU"))], Scale::Percent, |s| {
            let temp = s.cpu.temp.map(|v| format!(" · {}", fmt::temp(v))).unwrap_or_default();
            Some((fmt::percent(s.cpu.usage), format!("{}{temp}", fmt::num(s.cpu.mhz as f64 / 1000.0, 1, "GHz"))))
        }),
        card(ctx, &t("Memory"), vec![line("mem", Hue::Violet, t("Memory"))], Scale::Percent, |s| {
            let (u, tot) = (fmt::bytes(s.mem.used() as f64), fmt::bytes(s.mem.total as f64));
            Some((fmt::percent(s.mem.used() as f32 / s.mem.total.max(1) as f32 * 100.0), format!("{u} / {tot}")))
        }),
        card(
            ctx,
            &t("Disk"),
            vec![line("disk.r", Hue::Orange, t("Read")), line("disk.w", Hue::Blue, t("Write"))],
            Scale::Rate,
            |s| {
                let r: f64 = s.disks.iter().map(|d| d.read + d.write).sum();
                let a = s.disks.iter().map(|d| d.active).fold(0.0, f32::max);
                (!s.disks.is_empty()).then(|| (fmt::rate(r), tf("Active {} of the time", &[&fmt::percent(a)])))
            },
        ),
        card(
            ctx,
            &t("Network"),
            vec![line("net.rx", Hue::Aqua, t("Download")), line("net.tx", Hue::Orange, t("Upload"))],
            Scale::Rate,
            |s| {
                let n = s.nets.iter().find(|n| n.up)?;
                Some((fmt::rate(s.nets.iter().map(|n| n.rx + n.tx).sum()), n.dev.clone()))
            },
        ),
    ];
    let flow = two_columns();
    for c in &cards {
        put(&flow, &c.widget);
    }
    body.append(&flow);

    let head = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let when = gtk::Label::builder().css_classes(["title-4"]).xalign(0.0).hexpand(true).build();
    let live = gtk::Button::builder().label(t("Back to Live")).css_classes(["suggested-action"]).build();
    live.set_visible(false);
    head.append(&when);
    head.append(&live);
    head.set_height_request(38);
    body.append(&head);
    let c = Rc::downgrade(ctx);
    live.connect_clicked(move |_| {
        if let Some(c) = c.upgrade() {
            c.set_cursor(None, false);
        }
    });

    let (cpu, mem) = (top_list(ctx, "bar-cpu"), top_list(ctx, "bar-mem"));
    let tops = two_columns();
    for (n, l) in [(t("CPU"), &cpu), (t("Memory"), &mem)] {
        put(&tops, &titled(&n, l));
    }
    body.append(&tops);

    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&adw::Clamp::builder().maximum_size(1100).tightening_threshold(1000).child(&body).build())
        .build();
    let root = adw::ToolbarView::builder().content(&scroll).build();
    root.add_top_bar(&adw::HeaderBar::new());

    let targets: Rc<RefCell<Vec<Option<Key>>>> = Default::default();
    let (tg, c) = (targets.clone(), Rc::downgrade(ctx));
    findings.connect_row_activated(move |_, r| {
        let key = tg.borrow().get(r.index() as usize).cloned().flatten();
        if let (Some(k), Some(c)) = (key, c.upgrade()) {
            c.reveal(&k);
        }
    });

    let o = Rc::new(Overview {
        root,
        findings,
        shown: Default::default(),
        targets,
        cards,
        gpus: Default::default(),
        card_flow: flow,
        top_flow: tops,
        when,
        live,
        cpu,
        mem,
    });
    let (weak, c) = (Rc::downgrade(&o), Rc::downgrade(ctx));
    ctx.on_cursor.borrow_mut().push(Box::new(move || {
        if let (Some(o), Some(c)) = (weak.upgrade(), c.upgrade()) {
            o.moment(&c);
        }
    }));
    o
}

impl Overview {
    /// GPUs are known only once the first sample is in, and an external one can come and go.
    fn sync_gpus(&self, ctx: &Rc<Ctx>, s: &Snapshot) {
        let mut have = self.gpus.borrow_mut();
        if have.iter().map(|p| &p.pci).eq(s.gpus.iter().map(|g| &g.pci)) {
            return;
        }
        // The cards of the CPU, memory and so on come first and stay.
        for (flow, keep) in [(&self.card_flow, self.cards.len()), (&self.top_flow, 2)] {
            while let Some(c) = flow.child_at_index(keep as i32) {
                flow.remove(&c);
            }
        }
        *have = s
            .gpus
            .iter()
            .map(|g| {
                let (card, top) = (gpu_card(ctx, g), top_list(ctx, "bar-gpu"));
                put(&self.card_flow, &card.widget);
                put(&self.top_flow, &titled(&gpu_title(g), &top));
                GpuPane { pci: g.pci.clone(), card, top }
            })
            .collect();
    }

    fn moment(&self, ctx: &Rc<Ctx>) {
        let h = ctx.hist.borrow();
        let Some(m) = (match ctx.cursor.get() {
            Some(c) => h.moment(c),
            None => h.moments.back(),
        }) else {
            return;
        };
        let past = ctx.cursor.get().is_some() && h.now - m.t >= 1.0;
        self.when.set_label(&if past {
            tf("Busiest {}", &[&fmt::ago(h.now - m.t)])
        } else {
            t("Busiest right now")
        });
        self.live.set_visible(ctx.pinned.get());
        self.cpu.fill(m.cpu.iter().map(|(n, k, v)| (n.clone(), k.clone(), fmt::percent1(*v), *v as f64 / 100.0)));
        let total = ctx.snap.borrow().mem.total.max(1) as f64;
        self.mem.fill(m.mem.iter().map(|(n, k, v)| (n.clone(), k.clone(), fmt::bytes(*v as f64), *v as f64 / total)));
        for p in self.gpus.borrow().iter() {
            let users = m.gpus.iter().find(|g| *g.0 == *p.pci).map(|g| &g.1);
            p.top.empty.set_label(&if users.is_some() { t("Not used by any program") } else { t("Not recorded") });
            p.top.fill(users.into_iter().flatten().map(|(n, k, (pct, mem))| {
                let text = format!("{} · {}", fmt::percent1(*pct as f32), fmt::bytes(*mem as f64));
                (n.clone(), k.clone(), text, pct / 100.0)
            }));
        }
    }

    fn findings(&self, ctx: &Rc<Ctx>) {
        let snap = ctx.snap.borrow().clone();
        let mut f = model::findings(&snap, &ctx.hist.borrow(), &ctx.groups.borrow());
        f.truncate(4);
        if snap.procs.is_empty() {
            return;
        }
        let sig: Vec<String> = f.iter().map(|x| format!("{}\n{}", x.title, x.detail)).collect();
        *self.targets.borrow_mut() = f.iter().map(|x| x.target.clone()).collect();
        let calm = f.is_empty();
        let up = tf("Running for {}", &[&fmt::duration(snap.uptime)]);
        let sig = if calm { vec![up.clone()] } else { sig };
        if *self.shown.borrow() == sig {
            return;
        }
        *self.shown.borrow_mut() = sig;
        self.findings.remove_all();
        let add = |icon: &str, class: &str, title: &str, detail: &str, go: bool| {
            let r = adw::ActionRow::builder()
                .use_markup(false)
                .title(title)
                .subtitle(detail)
                .activatable(go)
                .build();
            r.add_css_class(class);
            r.add_prefix(&gtk::Image::builder().icon_name(icon).css_classes(["sev"]).build());
            if go {
                r.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            }
            self.findings.append(&r);
        };
        if calm {
            add("object-select-symbolic", "calm", &t("Everything is running smoothly"), &up, false);
        }
        for x in &f {
            let (icon, class) = match x.severity {
                Severity::Notice => ("dialog-information-symbolic", "finding-notice"),
                Severity::Warning => ("dialog-warning-symbolic", "finding-warning"),
                Severity::Critical => ("dialog-error-symbolic", "finding-critical"),
            };
            add(icon, class, &x.title, &x.detail, x.target.is_some());
        }
    }
}

impl Page for Overview {
    fn root(&self) -> gtk::Widget {
        self.root.clone().upcast()
    }
    fn update(&self, ctx: &Rc<Ctx>) {
        let snap = ctx.snap.borrow().clone();
        self.sync_gpus(ctx, &snap);
        let gpus = self.gpus.borrow();
        for c in self.cards.iter().chain(gpus.iter().map(|p| &p.card)) {
            c.chart.update();
            let (v, s) = (c.text)(&snap).unwrap_or_else(|| ("—".into(), t("Not connected")));
            c.value.set_label(&v);
            c.sub.set_label(&s);
        }
        drop(gpus);
        self.findings(ctx);
        self.moment(ctx);
    }
}
