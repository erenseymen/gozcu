//! Window actions that operate on the selected row.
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

fn current(ctx: &Ctx) -> Option<Selection> {
    resolve(ctx, &ctx.list.get()?.selected()?.key)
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

pub fn menu(ctx: &Rc<Ctx>, r: &Row) -> gio::Menu {
    let m = gio::Menu::new();
    let section = |items: &[(String, &str)]| {
        let s = gio::Menu::new();
        for (l, a) in items {
            s.append(Some(l), Some(a));
        }
        m.append_section(None, &s);
    };
    let service = resolve(ctx, &r.key).is_some_and(|s| s.service().is_some());
    section(&[(t("Details"), "win.details")]);
    let pause = if r.paused { (t("Resume"), "win.resume") } else { (t("Pause"), "win.pause") };
    if service {
        section(&[(t("Stop Service"), "win.end"), (t("Restart Service"), "win.restart")]);
    } else {
        section(&[pause, (t("End"), "win.end"), (t("Force Quit"), "win.kill")]);
    }
    let prio = gio::Menu::new();
    for (l, n) in priorities() {
        prio.append(Some(&l), Some(&format!("win.priority::{n}")));
    }
    let s = gio::Menu::new();
    s.append_submenu(Some(&t("Priority")), &prio);
    if r.pid.is_some() {
        s.append(Some(&t("Copy Command")), Some("win.copy"));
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

/// Enables exactly the actions that make sense for the selection.
pub fn sync(ctx: &Ctx, r: Option<&Row>) {
    let Some(w) = ctx.window.upgrade() else { return };
    let s = r.and_then(|r| resolve(ctx, &r.key));
    let set = |n: &str, on: bool| {
        if let Some(a) = w.lookup_action(n).and_downcast::<gio::SimpleAction>() {
            a.set_enabled(on);
        }
    };
    let stop = s.as_ref().is_some_and(|s| s.can_stop());
    let service = s.as_ref().is_some_and(|s| s.service().is_some());
    let paused = r.is_some_and(|r| r.paused);
    // Freezing the shell or ourselves would leave nobody to press "Resume".
    let pausable = stop && !service && s.as_ref().is_some_and(|s| !s.critical() && s.procs.iter().all(|p| !host::is_me(p)));
    set("details", s.is_some());
    set("end", stop);
    set("kill", stop && !service);
    set("restart", stop && service);
    set("pause", pausable && !paused);
    set("resume", stop && paused);
    set("priority", stop);
    set("copy", r.is_some_and(|r| r.pid.is_some()));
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

async fn end(ctx: Rc<Ctx>, s: Selection, force: bool) {
    let service = s.service();
    let danger = s.critical().then(|| t("Your desktop session depends on this. Stopping it can log you out and lose unsaved work."));
    let body = danger.unwrap_or_else(|| {
        if service.is_some() {
            t("Other programs may depend on this service.")
        } else if force {
            t("It gets no chance to save. Unsaved work will be lost.")
        } else {
            t("It is asked to close. Unsaved work may be lost.")
        }
    });
    let (title, yes) = match (&service, force) {
        (Some(_), _) => (tf("Stop {}?", &[&s.name]), t("Stop Service")),
        (None, true) => (tf("Force {} to quit?", &[&s.name]), t("Force Quit")),
        (None, false) => (tf("End {}?", &[&s.name]), t("End")),
    };
    if !confirm(&ctx, &title, &body, &yes).await {
        return;
    }
    if let Some((unit, user)) = service {
        let r = blocking(move || actions::systemctl(user, &["stop", "--", &unit])).await;
        return report(&ctx, r);
    }
    if force {
        return send(&ctx, &s.targets(), libc::SIGKILL).await;
    }
    // A frozen process would only see the request after being resumed.
    thaw(&s).await;
    let polite = polite_targets(&s.procs);
    send(&ctx, &polite, libc::SIGTERM).await;
    glib::timeout_future(Duration::from_secs(5)).await;
    let left: Vec<Target> = polite.into_iter().filter(|t| actions::alive(*t)).collect();
    if left.is_empty() {
        return;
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

async fn thaw(s: &Selection) {
    let units = s.app_units();
    let _ = blocking(move || {
        units.iter().try_for_each(|u| actions::systemctl(true, &["thaw", "--", u]))
    })
    .await;
    for t in s.targets() {
        actions::signal(t, libc::SIGCONT);
    }
}

async fn pause(ctx: Rc<Ctx>, s: Selection, on: bool) {
    if !on {
        thaw(&s).await;
        ctx.refresh_soon();
        return;
    }
    let units = s.app_units();
    if units.is_empty() {
        return send(&ctx, &s.targets(), libc::SIGSTOP).await;
    }
    // The cgroup freezer stops all processes at once and none of them can tell.
    let r = blocking(move || units.iter().try_for_each(|u| actions::systemctl(true, &["freeze", "--", u]))).await;
    report(&ctx, r);
}

pub fn install(ctx: &Rc<Ctx>, win: &adw::ApplicationWindow) {
    let on = |name: &str, f: Box<dyn Fn(Rc<Ctx>, Selection)>| {
        let c = ctx.clone();
        simple(win, name, move |_| {
            if let Some(s) = current(&c) {
                f(c.clone(), s);
            }
        });
    };
    on("end", Box::new(|c, s| drop(glib::spawn_future_local(end(c, s, false)))));
    on("kill", Box::new(|c, s| drop(glib::spawn_future_local(end(c, s, true)))));
    on("pause", Box::new(|c, s| drop(glib::spawn_future_local(pause(c, s, true)))));
    on("resume", Box::new(|c, s| drop(glib::spawn_future_local(pause(c, s, false)))));
    on("restart", Box::new(|c, s| {
        glib::spawn_future_local(async move {
            let Some((unit, user)) = s.service() else { return };
            let body = if s.critical() {
                t("Your desktop session depends on this. Stopping it can log you out and lose unsaved work.")
            } else {
                t("Other programs may depend on this service.")
            };
            if confirm(&c, &tf("Restart {}?", &[&s.name]), &body, &t("Restart Service")).await {
                let r = blocking(move || actions::systemctl(user, &["restart", "--", &unit])).await;
                report(&c, r);
            }
        });
    }));
    on("copy", Box::new(|c, s| {
        if let (Some(w), Some(p)) = (c.window.upgrade(), s.procs.first()) {
            w.clipboard().set_text(if p.cmd.is_empty() { &p.name } else { &p.cmd });
            c.toast(&t("Command copied"));
        }
    }));
    let c = ctx.clone();
    simple(win, "details", move |_| {
        if let Some(r) = c.list.get().and_then(|l| l.selected()) {
            super::details::open(&c, &r.key);
        }
    });
    let a = gio::SimpleAction::new("priority", Some(glib::VariantTy::STRING));
    let c = ctx.clone();
    a.connect_activate(move |_, v| {
        let n = v.and_then(|v| v.get::<String>()).and_then(|v| v.parse().ok());
        if let (Some(s), Some(n)) = (current(&c), n) {
            set_priority(&c, s.targets(), n);
        }
    });
    win.add_action(&a);
    sync(ctx, None);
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
