use super::chart::{Chart, Hue, Scale, line};
use super::{Ctx, ops};
use crate::actions::{self, Limits};
use crate::collect::Snapshot;
use crate::fmt;
use crate::i18n::{t, tf};
use crate::model::{Key, Usage};
use adw::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

struct Open {
    key: Key,
    charts: Vec<Chart>,
    rows: Vec<(gtk::Label, fn(&Usage) -> String)>,
    dialog: glib::WeakRef<adw::Dialog>,
}

thread_local! {
    static OPEN: RefCell<Weak<Open>> = const { RefCell::new(Weak::new()) };
}

fn series(k: &Key) -> String {
    match k {
        Key::Group(g) => format!("g:{g}"),
        Key::Proc(p, s) => format!("p:{p}.{s}"),
    }
}

fn usage(ctx: &Ctx, s: &Snapshot, k: &Key) -> Option<Usage> {
    match k {
        Key::Group(_) => ctx.group(k).map(|g| g.usage),
        Key::Proc(p, st) => s.procs.iter().find(|x| x.pid == *p && x.start == *st).map(Usage::of),
    }
}

/// Single processes are only charted while someone looks at them.
pub fn record(ctx: &Rc<Ctx>, s: &Snapshot) {
    let Some(o) = OPEN.with(|o| o.borrow().upgrade()) else { return };
    if let (Key::Proc(..), Some(u)) = (&o.key, usage(ctx, s, &o.key)) {
        ctx.hist.borrow_mut().put_process(&series(&o.key), &u);
    }
    // on_sample() publishes the new snapshot right after this, so draw once it is in place.
    let c = ctx.clone();
    glib::idle_add_local_once(move || refresh(&c, &o));
}

fn refresh(ctx: &Rc<Ctx>, o: &Open) {
    let snap = ctx.snap.borrow().clone();
    match usage(ctx, &snap, &o.key) {
        Some(u) => {
            for (l, f) in &o.rows {
                l.set_label(&f(&u));
            }
        }
        None => {
            if let Some(d) = o.dialog.upgrade() {
                if d.is_mapped() {
                    ctx.toast(&t("It is no longer running"));
                }
                d.force_close();
            }
        }
    }
    for c in &o.charts {
        c.update();
    }
}

fn info(g: &adw::PreferencesGroup, title: &str, value: &str) {
    if value.is_empty() {
        return;
    }
    let r = adw::ActionRow::builder()
        .use_markup(false)
        .title(title)
        .subtitle(value)
        .subtitle_selectable(true)
        .css_classes(["property"])
        .build();
    g.add(&r);
}

pub fn open(ctx: &Rc<Ctx>, key: &Key) {
    let snap = ctx.snap.borrow().clone();
    if usage(ctx, &snap, key).is_none() {
        return;
    }
    let page = adw::PreferencesPage::new();
    let id = series(key);
    let mut charts = Vec::new();
    let mut rows: Vec<(gtk::Label, fn(&Usage) -> String)> = Vec::new();

    for (suffix, hue, title, scale, show) in [
        ("cpu", Hue::Blue, t("CPU"), Scale::AutoPercent, (|u| fmt::percent1(u.cpu)) as fn(&Usage) -> String),
        ("mem", Hue::Violet, t("Memory"), Scale::Bytes, |u| fmt::bytes(u.mem as f64)),
    ] {
        let g = adw::PreferencesGroup::new();
        let c = Chart::new(ctx, vec![line(format!("{id}.{suffix}"), hue, title.clone())], scale, 80);
        let v = gtk::Label::builder().css_classes(["numeric", "heading"]).build();
        g.set_title(&title);
        g.set_header_suffix(Some(&v));
        g.add(&c.area);
        page.add(&g);
        rows.push((v, show));
        charts.push(c);
    }

    let g = adw::PreferencesGroup::new();
    for (title, f) in [
        (t("Disk"), (|u| tf("{} read, {} written", &[&fmt::rate(u.read), &fmt::rate(u.write)])) as fn(&Usage) -> String),
        (t("GPU"), |u| format!("{} · {}", fmt::percent1(u.gpu), fmt::bytes(u.vram as f64))),
        (t("Swap"), |u| fmt::bytes(u.swap as f64)),
        (t("Threads"), |u| u.threads.to_string()),
    ] {
        let r = adw::ActionRow::builder().title(&title).build();
        let v = gtk::Label::builder().css_classes(["numeric", "dim-label"]).build();
        r.add_suffix(&v);
        g.add(&r);
        rows.push((v, f));
    }
    page.add(&g);

    let title = match key {
        Key::Group(_) => {
            let Some(g) = ctx.group(key) else { return };
            let units: Vec<(String, String)> =
                g.units.iter().filter(|u| u.1 && u.2.contains("/app.slice/")).map(|u| (u.0.clone(), u.2.clone())).collect();
            if !units.is_empty() {
                page.add(&limits(ctx, units));
            }
            let info_group = adw::PreferencesGroup::new();
            let names: Vec<&str> = g.units.iter().map(|u| u.0.as_str()).collect();
            info(&info_group, &t("Processes"), &g.procs.len().to_string());
            info(&info_group, &t("systemd unit"), &names.join("\n"));
            page.add(&info_group);
            g.name.to_string()
        }
        Key::Proc(pid, start) => {
            let Some(p) = snap.procs.iter().find(|p| p.pid == *pid && p.start == *start) else { return };
            let g = adw::PreferencesGroup::new();
            if !p.kernel {
                g.add(&priority(ctx, (*pid, *start), p.nice));
            }
            info(&g, &t("Command"), &p.cmd);
            info(&g, &t("Program file"), &p.exe);
            info(&g, "PID", &pid.to_string());
            let parent = snap.procs.iter().find(|x| x.pid == p.ppid);
            info(&g, &t("Started by"), &parent.map_or(String::new(), |x| format!("{} ({})", x.name, x.pid)));
            info(&g, &t("User"), &p.user);
            // SAFETY: sysconf has no preconditions.
            let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
            info(&g, &t("Running for"), &fmt::duration((snap.uptime - *start as f64 / hz).max(0.0)));
            info(&g, &t("Control group"), &p.cgroup);
            page.add(&g);
            if !p.kernel {
                files(&page, *pid);
            }
            p.name.to_string()
        }
    };

    let view = adw::ToolbarView::builder().content(&page).build();
    view.add_top_bar(&adw::HeaderBar::new());
    let d = adw::Dialog::builder().title(&title).content_width(560).content_height(720).child(&view).build();
    let o = Rc::new(Open { key: key.clone(), charts, rows, dialog: d.downgrade() });
    refresh(ctx, &o);
    OPEN.with(|x| *x.borrow_mut() = Rc::downgrade(&o));
    // The closure owns the state: once the dialog is gone, recording stops by itself.
    let keep = RefCell::new(Some(o));
    d.connect_closed(move |_| drop(keep.take()));
    d.present(ctx.window.upgrade().as_ref());
}

fn combo(title: &str, items: &[String], selected: usize) -> adw::ComboRow {
    let m = gtk::StringList::new(&items.iter().map(|s| s.as_str()).collect::<Vec<_>>());
    adw::ComboRow::builder().title(title).model(&m).selected(selected as u32).build()
}

fn priority(ctx: &Rc<Ctx>, target: actions::Target, nice: i32) -> adw::ComboRow {
    let mut levels: Vec<(String, i32)> = ops::priorities().into();
    if !levels.iter().any(|l| l.1 == nice) {
        levels.push((tf("Custom ({})", &[&nice.to_string()]), nice));
        levels.sort_by_key(|l| l.1);
    }
    let names: Vec<String> = levels.iter().map(|l| l.0.clone()).collect();
    let r = combo(&t("Priority"), &names, levels.iter().position(|l| l.1 == nice).unwrap_or(0));
    let c = Rc::downgrade(ctx);
    r.connect_selected_notify(move |r| {
        if let (Some(c), Some(l)) = (c.upgrade(), levels.get(r.selected() as usize)) {
            ops::set_priority(&c, vec![target], l.1);
        }
    });
    r
}

/// (units, cgroup paths): reads the strictest current limit and applies changes to every unit.
fn limits(ctx: &Rc<Ctx>, units: Vec<(String, String)>) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::builder()
        .title(t("Limits"))
        .description(t("Keeps a greedy app in check without closing it. Lasts until the app exits."))
        .build();
    let now = units.iter().map(|u| actions::limits(&u.1)).fold(Limits::default(), |a, b| Limits {
        cpu: [a.cpu, b.cpu].into_iter().flatten().min(),
        mem: [a.mem, b.mem].into_iter().flatten().min(),
    });
    let mut cpu: Vec<Option<u32>> = vec![None, Some(25), Some(50), Some(100), Some(200), Some(400)];
    if !cpu.contains(&now.cpu) {
        cpu.push(now.cpu);
    }
    // The kernel rounds limits down to whole pages; the same here, so that they are recognized when read back.
    let mb = |v: u64| Some(v * 1_000_000 / 4096 * 4096);
    let mut mem: Vec<Option<u64>> = vec![None, mb(500), mb(1000), mb(2000), mb(4000), mb(8000)];
    if !mem.contains(&now.mem) {
        mem.push(now.mem);
    }
    let cpu_names: Vec<String> = cpu
        .iter()
        .map(|c| match c {
            None => t("No limit"),
            Some(c) if c % 100 == 0 => tf("{} core(s)", &[&(c / 100).to_string()]),
            Some(c) => tf("{} of a core", &[&fmt::percent(*c as f32)]),
        })
        .collect();
    let mem_names: Vec<String> = mem.iter().map(|m| m.map_or(t("No limit"), |m| fmt::bytes(m as f64))).collect();
    let rc = combo(&t("CPU"), &cpu_names, cpu.iter().position(|c| *c == now.cpu).unwrap_or(0));
    let rm = combo(&t("Memory"), &mem_names, mem.iter().position(|m| *m == now.mem).unwrap_or(0));
    rm.set_subtitle(&t("Above this it is slowed down and moved to swap, not killed"));
    g.add(&rc);
    g.add(&rm);

    let state = Rc::new(Cell::new(now));
    let names: Vec<String> = units.into_iter().map(|u| u.0).collect();
    let apply = {
        let (c, state) = (Rc::downgrade(ctx), state.clone());
        Rc::new(move || {
            let (Some(c), names, l) = (c.upgrade(), names.clone(), state.get()) else { return };
            glib::spawn_future_local(async move {
                if let Err(e) = ops::blocking(move || actions::set_limits(&names, l)).await {
                    c.toast(&tf("That did not work: {}", &[e.lines().next().unwrap_or("")]));
                }
                c.refresh_soon();
            });
        })
    };
    let (s, a) = (state.clone(), apply.clone());
    rc.connect_selected_notify(move |r| {
        s.set(Limits { cpu: cpu.get(r.selected() as usize).copied().flatten(), ..s.get() });
        a();
    });
    rm.connect_selected_notify(move |r| {
        state.set(Limits { mem: mem.get(r.selected() as usize).copied().flatten(), ..state.get() });
        apply();
    });
    g
}

fn files(page: &adw::PreferencesPage, pid: u32) {
    let g = adw::PreferencesGroup::new();
    page.add(&g);
    glib::spawn_future_local(async move {
        let Ok(Some((files, ports))) = gio::spawn_blocking(move || actions::open_files(pid)).await else {
            info(&g, &t("Open files"), &t("Only an administrator can see this for other users' processes"));
            return;
        };
        let ports: Vec<String> = ports.iter().map(|p| p.to_string()).collect();
        info(&g, &t("Listening on ports"), &ports.join(", "));
        if files.is_empty() {
            return;
        }
        let e = adw::ExpanderRow::builder().title(t("Open files")).subtitle(files.len().to_string()).build();
        const MAX: usize = 200;
        for f in files.iter().take(MAX) {
            e.add_row(&adw::ActionRow::builder().use_markup(false).title(f).title_selectable(true).build());
        }
        if files.len() > MAX {
            let more = tf("and {} more", &[&(files.len() - MAX).to_string()]);
            e.add_row(&adw::ActionRow::builder().title(more).build());
        }
        g.add(&e);
    });
}
