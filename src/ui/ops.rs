//! Window actions that operate on the selected rows.
use super::list::Row;
use super::{Ctx, simple};
use crate::actions::{self, Outcome, Target};
use crate::collect::proc::{Owner, Proc};
use crate::host;
use crate::i18n::{t, tf};
use crate::model::{Group, Key};
use adw::prelude::*;
use gtk::{gio, glib};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

/// What a selected row stands for.
struct Selection {
    name: String,
    procs: Vec<Proc>,
    group: Option<Group>,
}

impl Selection {
    fn targets(&self) -> Vec<Target> {
        self.procs.iter().map(|p| (p.pid, p.start)).collect()
    }
    fn critical(&self) -> bool {
        self.procs.iter().any(|p| actions::is_critical(&p.name, p.pid) || host::is_me(p))
    }
    /// The unit to stop when this is a service rather than an application.
    fn service(&self) -> Option<(String, bool)> {
        let g = self.group.as_ref()?;
        match g.owner {
            Owner::UserService(_) | Owner::SystemService(_) => g.units.first().map(|u| (u.0.clone(), u.1)),
            _ => None,
        }
    }
    fn app_units(&self) -> Vec<String> {
        match &self.group {
            Some(g) if matches!(g.owner, Owner::App(_)) => {
                g.units.iter().filter(|u| u.1).map(|u| u.0.clone()).collect()
            }
            _ => vec![],
        }
    }
    fn can_stop(&self) -> bool {
        let by_hand = match self.group.as_ref().map(|g| &g.owner) {
            Some(Owner::Kernel | Owner::Session | Owner::Container(_)) => false,
            _ => true,
        };
        by_hand && !self.procs.is_empty() && self.procs.iter().all(|p| !p.kernel && p.pid != 1)
    }
}

fn resolve(ctx: &Ctx, key: &Key) -> Option<Selection> {
    let snap = ctx.snap.borrow().clone();
    match key {
        Key::Proc(pid, start) => {
            let p = snap.procs.iter().find(|p| p.pid == *pid && p.start == *start)?.clone();
            Some(Selection { name: p.name.to_string(), procs: vec![p], group: None })
        }
        Key::Group(_) => {
            let g = ctx.group(key)?;
            let procs = g.procs.iter().map(|&i| snap.procs[i].clone()).collect();
            Some(Selection { name: g.name.to_string(), procs, group: Some(g) })
        }
    }
}

fn current(ctx: &Ctx) -> Vec<Selection> {
    let rows = ctx.list.get().map(|l| l.selected()).unwrap_or_default();
    rows.iter().filter_map(|r| resolve(ctx, &r.key)).collect()
}

/// A program and one of its processes can both be selected.
fn unique(ts: impl IntoIterator<Item = Target>) -> Vec<Target> {
    let mut seen = HashSet::new();
    ts.into_iter().filter(|t| seen.insert(*t)).collect()
}

fn targets(all: &[Selection]) -> Vec<Target> {
    unique(all.iter().flat_map(|s| s.targets()))
}

/// Asking the top process lets an application shut down its own helpers and save its state.
/// bwrap, Flatpak's sandbox launcher, would just die and take everything with it, so look past it.
fn polite_targets(procs: &[Proc]) -> Vec<Target> {
    let pids: HashSet<u32> = procs.iter().map(|p| p.pid).collect();
    let wrapper = |p: &Proc| matches!(&*p.name, "bwrap" | "flatpak-spawn" | "xdg-dbus-proxy");
    let mut out = Vec::new();
    let mut todo: Vec<&Proc> = procs.iter().filter(|p| !pids.contains(&p.ppid)).collect();
    while let Some(p) = todo.pop() {
        if wrapper(p) {
            todo.extend(procs.iter().filter(|c| c.ppid == p.pid && c.pid != p.pid));
        } else {
            out.push((p.pid, p.start));
        }
    }
    if out.is_empty() { procs.iter().map(|p| (p.pid, p.start)).collect() } else { out }
}

pub fn menu(ctx: &Rc<Ctx>, rows: &[Row]) -> gio::Menu {
    let m = gio::Menu::new();
    let section = |items: &[(String, &str)]| {
        let s = gio::Menu::new();
        for (l, a) in items {
            s.append(Some(l), Some(a));
        }
        m.append_section(None, &s);
    };
    let services = rows.iter().all(|r| resolve(ctx, &r.key).is_some_and(|s| s.service().is_some()));
    if rows.len() == 1 {
        section(&[(t("Details"), "win.details")]);
    }
    match (services, rows.len()) {
        (true, 1) => section(&[(t("Stop Service"), "win.end"), (t("Restart Service"), "win.restart")]),
        (true, _) => section(&[(t("Stop Services"), "win.end"), (t("Restart Services"), "win.restart")]),
        _ => {
            let mut items = Vec::new();
            if rows.iter().any(|r| !r.paused) {
                items.push((t("Pause"), "win.pause"));
            }
            if rows.iter().any(|r| r.paused) {
                items.push((t("Resume"), "win.resume"));
            }
            items.extend([(t("End"), "win.end"), (t("Force Quit"), "win.kill")]);
            section(&items);
        }
    }
    let prio = gio::Menu::new();
    for (l, n) in priorities() {
        prio.append(Some(&l), Some(&format!("win.priority::{n}")));
    }
    let s = gio::Menu::new();
    s.append_submenu(Some(&t("Priority")), &prio);
    if rows.iter().all(|r| r.pid.is_some()) {
        let label = if rows.len() == 1 { t("Copy Command") } else { t("Copy Commands") };
        s.append(Some(&label), Some("win.copy"));
    }
    m.append_section(None, &s);
    m
}

pub fn priorities() -> [(String, i32); 5] {
    [
        (t("Very high"), -15),
        (t("High"), -5),
        (t("Normal"), 0),
        (t("Low"), 5),
        (t("Very low"), 19),
    ]
}

/// Enables exactly the actions that make sense for everything selected.
pub fn sync(ctx: &Ctx, rows: &[Row]) {
    let Some(w) = ctx.window.upgrade() else { return };
    let all: Vec<Selection> = rows.iter().filter_map(|r| resolve(ctx, &r.key)).collect();
    let set = |n: &str, on: bool| {
        if let Some(a) = w.lookup_action(n).and_downcast::<gio::SimpleAction>() {
            a.set_enabled(on);
        }
    };
    let stop = !all.is_empty() && all.iter().all(|s| s.can_stop());
    let services = all.iter().filter(|s| s.service().is_some()).count();
    // Freezing the shell or ourselves would leave nobody to press "Resume".
    let pausable = stop && services == 0 && !all.iter().any(|s| s.critical());
    set("details", all.len() == 1);
    set("end", stop);
    set("kill", stop && services == 0);
    set("restart", stop && services == all.len());
    set("pause", pausable && rows.iter().any(|r| !r.paused));
    set("resume", stop && rows.iter().any(|r| r.paused));
    set("priority", stop);
    set("copy", !rows.is_empty() && rows.iter().all(|r| r.pid.is_some()));
}

fn report(ctx: &Ctx, r: Result<(), String>) {
    if let Err(e) = r {
        ctx.toast(&tf("That did not work: {}", &[e.lines().next().unwrap_or("")]));
    }
    ctx.refresh_soon();
}

pub async fn blocking(f: impl FnOnce() -> Result<(), String> + Send + 'static) -> Result<(), String> {
    gio::spawn_blocking(f).await.unwrap_or_else(|_| Err("panic".into()))
}

/// Signals what we may signal, then asks once for administrator rights for the rest.
async fn send(ctx: &Rc<Ctx>, ts: &[Target], sig: i32) {
    let denied: Vec<Target> = ts.iter().copied().filter(|t| actions::signal(*t, sig) == Outcome::Denied).collect();
    let r = if denied.is_empty() { Ok(()) } else { blocking(move || actions::signal_as_admin(&denied, sig)).await };
    report(ctx, r);
}

async fn confirm(ctx: &Ctx, title: &str, body: &str, yes: &str) -> bool {
    let d = adw::AlertDialog::new(Some(title), Some(body));
    d.add_responses(&[("cancel", &t("Cancel")), ("yes", yes)]);
    d.set_response_appearance("yes", adw::ResponseAppearance::Destructive);
    d.set_close_response("cancel");
    d.set_default_response(Some("cancel"));
    let Some(w) = ctx.window.upgrade() else { return false };
    d.choose_future(Some(&w)).await == "yes"
}

/// "firefox × 3, code": what a question about several rows is about.
fn names(all: &[Selection]) -> String {
    const MAX: usize = 10;
    let mut n: Vec<(&str, usize)> = Vec::new();
    for s in all {
        match n.iter_mut().find(|x| x.0 == s.name) {
            Some(x) => x.1 += 1,
            None => n.push((&s.name, 1)),
        }
    }
    let mut v: Vec<String> =
        n.iter().take(MAX).map(|(s, c)| if *c > 1 { format!("{s} × {c}") } else { s.to_string() }).collect();
    if n.len() > MAX {
        v.push(tf("and {} more", &[&(n.len() - MAX).to_string()]));
    }
    v.join(", ")
}

/// Asks about one row by its name, about several by their number.
async fn confirm_all(ctx: &Ctx, all: &[Selection], title: fn(&str) -> String, consequence: &str, yes: &str) -> bool {
    match all {
        [s] => confirm(ctx, &title(&s.name), consequence, yes).await,
        _ => {
            let n = tf("{} selected items", &[&all.len().to_string()]);
            confirm(ctx, &title(&n), &format!("{}\n\n{consequence}", names(all)), yes).await
        }
    }
}

fn danger(all: &[Selection]) -> Option<String> {
    let one = all.len() == 1;
    all.iter().any(|s| s.critical()).then(|| {
        if one {
            t("Your desktop session depends on this. Stopping it can log you out and lose unsaved work.")
        } else {
            t("Your desktop session depends on some of these. Stopping them can log you out and lose unsaved work.")
        }
    })
}

fn service_warning(one: bool) -> String {
    if one { t("Other programs may depend on this service.") } else { t("Other programs may depend on these services.") }
}

/// One call for the system's services and one for the user's, so that a password is asked for only once.
async fn systemctl_all(verb: &'static str, services: Vec<(String, bool)>) -> Result<(), String> {
    blocking(move || {
        let mut r = Ok(());
        for user in [true, false] {
            let units = services.iter().filter(|s| s.1 == user).map(|s| s.0.as_str());
            let args: Vec<&str> = [verb, "--"].into_iter().chain(units).collect();
            if args.len() > 2 {
                r = r.and(actions::systemctl(user, &args));
            }
        }
        r
    })
    .await
}

async fn end(ctx: Rc<Ctx>, all: Vec<Selection>, force: bool) {
    let services: Vec<(String, bool)> = all.iter().filter_map(|s| s.service()).collect();
    let (one, only_services) = (all.len() == 1, services.len() == all.len());
    let body = danger(&all).unwrap_or_else(|| match (only_services, force) {
        (true, _) => service_warning(one),
        (_, true) if one => t("It gets no chance to save. Unsaved work will be lost."),
        (_, true) => t("They get no chance to save. Unsaved work will be lost."),
        (_, false) if one => t("It is asked to close. Unsaved work may be lost."),
        (_, false) => t("They are asked to close. Unsaved work may be lost."),
    });
    let (title, yes): (fn(&str) -> String, String) = match (only_services, force) {
        (true, _) => (|n| tf("Stop {}?", &[n]), if one { t("Stop Service") } else { t("Stop Services") }),
        (_, true) => (|n| tf("Force {} to quit?", &[n]), t("Force Quit")),
        (_, false) => (|n| tf("End {}?", &[n]), t("End")),
    };
    if !confirm_all(&ctx, &all, title, &body, &yes).await {
        return;
    }
    if !services.is_empty() {
        let r = systemctl_all("stop", services).await;
        report(&ctx, r);
    }
    let all: Vec<Selection> = all.into_iter().filter(|s| s.service().is_none()).collect();
    if all.is_empty() {
        return;
    }
    if force {
        return send(&ctx, &targets(&all), libc::SIGKILL).await;
    }
    // A frozen process would only see the request after being resumed.
    thaw(&all).await;
    let polite: Vec<Vec<Target>> = all.iter().map(|s| polite_targets(&s.procs)).collect();
    send(&ctx, &unique(polite.iter().flatten().copied()), libc::SIGTERM).await;
    glib::timeout_future(Duration::from_secs(5)).await;
    for (s, polite) in all.iter().zip(polite) {
        if !polite.into_iter().any(actions::alive) {
            continue;
        }
        let left: Vec<Target> = s.targets().into_iter().filter(|t| actions::alive(*t)).collect();
        let toast = adw::Toast::builder()
            .title(tf("{} is still running", &[&s.name]))
            .use_markup(false)
            .button_label(t("Force Quit"))
            .timeout(10)
            .build();
        let c = ctx.clone();
        toast.connect_button_clicked(move |_| {
            let (c, left) = (c.clone(), left.clone());
            glib::spawn_future_local(async move { send(&c, &left, libc::SIGKILL).await });
        });
        ctx.toasts.add_toast(toast);
    }
}

async fn thaw(all: &[Selection]) {
    let units: Vec<String> = all.iter().flat_map(|s| s.app_units()).collect();
    let _ = blocking(move || {
        units.iter().try_for_each(|u| actions::systemctl(true, &["thaw", "--", u]))
    })
    .await;
    for t in targets(all) {
        actions::signal(t, libc::SIGCONT);
    }
}

async fn pause(ctx: Rc<Ctx>, all: Vec<Selection>, on: bool) {
    if !on {
        thaw(&all).await;
        ctx.refresh_soon();
        return;
    }
    // The cgroup freezer stops all processes at once and none of them can tell.
    let (apps, others): (Vec<Selection>, Vec<Selection>) = all.into_iter().partition(|s| !s.app_units().is_empty());
    if !others.is_empty() {
        send(&ctx, &targets(&others), libc::SIGSTOP).await;
    }
    if !apps.is_empty() {
        let units: Vec<String> = apps.iter().flat_map(|s| s.app_units()).collect();
        let r = blocking(move || units.iter().try_for_each(|u| actions::systemctl(true, &["freeze", "--", u]))).await;
        report(&ctx, r);
    }
}

async fn restart(ctx: Rc<Ctx>, all: Vec<Selection>) {
    let one = all.len() == 1;
    let body = danger(&all).unwrap_or_else(|| service_warning(one));
    let yes = if one { t("Restart Service") } else { t("Restart Services") };
    if confirm_all(&ctx, &all, |n| tf("Restart {}?", &[n]), &body, &yes).await {
        let r = systemctl_all("restart", all.iter().filter_map(|s| s.service()).collect()).await;
        report(&ctx, r);
    }
}

pub fn install(ctx: &Rc<Ctx>, win: &adw::ApplicationWindow) {
    let on = |name: &str, f: Box<dyn Fn(Rc<Ctx>, Vec<Selection>)>| {
        let c = ctx.clone();
        simple(win, name, move |_| {
            let all = current(&c);
            if !all.is_empty() {
                f(c.clone(), all);
            }
        });
    };
    on("end", Box::new(|c, s| drop(glib::spawn_future_local(end(c, s, false)))));
    on("kill", Box::new(|c, s| drop(glib::spawn_future_local(end(c, s, true)))));
    on("pause", Box::new(|c, s| drop(glib::spawn_future_local(pause(c, s, true)))));
    on("resume", Box::new(|c, s| drop(glib::spawn_future_local(pause(c, s, false)))));
    on("restart", Box::new(|c, s| drop(glib::spawn_future_local(restart(c, s)))));
    on("copy", Box::new(|c, all| {
        let Some(w) = c.window.upgrade() else { return };
        let cmds: Vec<&str> =
            all.iter().flat_map(|s| &s.procs).map(|p| if p.cmd.is_empty() { &*p.name } else { &*p.cmd }).collect();
        w.clipboard().set_text(&cmds.join("\n"));
        c.toast(&match cmds.len() {
            1 => t("Command copied"),
            n => tf("{} commands copied", &[&n.to_string()]),
        });
    }));
    let c = ctx.clone();
    simple(win, "details", move |_| {
        if let Some([r]) = c.list.get().map(|l| l.selected()).as_deref() {
            super::details::open(&c, &r.key);
        }
    });
    let a = gio::SimpleAction::new("priority", Some(glib::VariantTy::STRING));
    let c = ctx.clone();
    a.connect_activate(move |_, v| {
        let ts = targets(&current(&c));
        if let (Some(n), false) = (v.and_then(|v| v.get::<String>()).and_then(|v| v.parse().ok()), ts.is_empty()) {
            set_priority(&c, ts, n);
        }
    });
    win.add_action(&a);
    sync(ctx, &[]);
}

pub fn set_priority(ctx: &Rc<Ctx>, ts: Vec<Target>, nice: i32) {
    let c = ctx.clone();
    glib::spawn_future_local(async move {
        let r = blocking(move || actions::renice(&ts, nice)).await;
        report(&c, r);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, name: &str) -> Proc {
        Proc {
            pid,
            ppid,
            start: 1,
            name: name.into(),
            cmd: "".into(),
            exe: "".into(),
            cgroup: "".into(),
            user: "".into(),
            state: 'S',
            nice: 0,
            threads: 1,
            cpu: 0.0,
            mem: 0,
            swap: 0,
            read: None,
            write: None,
            gpu: 0.0,
            vram: 0,
            gpus: vec![],
            kernel: false,
        }
    }

    #[test]
    fn asks_the_app_not_its_helpers_or_sandbox() {
        let native = [p(10, 1, "code"), p(11, 10, "code"), p(12, 11, "node")];
        assert_eq!(polite_targets(&native), vec![(10, 1)]);
        let flatpak = [p(10, 1, "bwrap"), p(11, 10, "bwrap"), p(12, 11, "spotify"), p(13, 12, "spotify"), p(9, 1, "xdg-dbus-proxy")];
        assert_eq!(polite_targets(&flatpak), vec![(12, 1)]);
        assert_eq!(polite_targets(&[p(10, 1, "bwrap")]), vec![(10, 1)]);
    }
}
