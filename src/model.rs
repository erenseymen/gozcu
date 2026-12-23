//! Turns raw samples into applications, history and plain-language findings.
use crate::apps::{self, Installed};
use crate::collect::proc::{Owner, Proc, owner, unit_of};
use crate::collect::{Snapshot, sys::SensorKind};
use crate::fmt;
use crate::i18n::{t, tf};
use gtk::{gdk, gio, glib, prelude::*};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Group(Rc<str>),
    Proc(u32, u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    App,
    Service,
}

#[derive(Clone, Default)]
pub struct Usage {
    pub cpu: f32,
    pub mem: u64,
    pub swap: u64,
    pub read: f64,
    pub write: f64,
    pub gpu: f32,
    pub vram: u64,
    pub threads: u32,
}

impl Usage {
    pub fn of(p: &Proc) -> Self {
        Usage {
            cpu: p.cpu,
            mem: p.mem,
            swap: p.swap,
            read: p.read.unwrap_or(0.0),
            write: p.write.unwrap_or(0.0),
            gpu: p.gpu,
            vram: p.vram,
            threads: p.threads,
        }
    }
    pub fn add(&mut self, o: &Usage) {
        self.cpu += o.cpu;
        self.mem += o.mem;
        self.swap += o.swap;
        self.read += o.read;
        self.write += o.write;
        self.gpu = (self.gpu + o.gpu).min(100.0);
        self.vram += o.vram;
        self.threads += o.threads;
    }
}

#[derive(Clone)]
pub struct Group {
    pub key: Key,
    pub name: Rc<str>,
    pub kind: Kind,
    pub owner: Owner,
    pub icon: gio::Icon,
    pub usage: Usage,
    /// Indices into the current snapshot.
    pub procs: Vec<usize>,
    /// (unit, managed by the user's own systemd, cgroup path)
    pub units: Vec<(String, bool, String)>,
}

struct App {
    id: String,
    /// Opens a web page or web app inside another application.
    shortcut: bool,
    /// What the launcher runs, with symbolic links followed.
    exe: Option<String>,
    args: usize,
    name: Rc<str>,
    icon: gio::Icon,
}

/// Maps control group names and executables to installed applications.
#[derive(Default)]
pub struct Resolver {
    apps: Vec<Rc<App>>,
    by_id: HashMap<String, Rc<App>>,
    by_exe: HashMap<String, Rc<App>>,
    by_dir: HashMap<String, Rc<App>>,
}

impl Resolver {
    pub fn new() -> Self {
        Self::from(&apps::installed())
    }

    pub fn from(installed: &[Installed]) -> Self {
        let mut r = Resolver::default();
        let mut snaps: HashMap<String, ((bool, bool, bool, usize), Rc<App>)> = HashMap::new();
        let theme = gdk::Display::default().map(|d| gtk::IconTheme::for_display(&d));
        for a in installed {
            let app = Rc::new(App {
                id: a.id.clone(),
                shortcut: a.shortcut,
                exe: a.exe.clone(),
                args: a.args,
                name: a.name.as_str().into(),
                icon: a.icon(|n| theme.as_ref().is_some_and(|t| t.has_icon(n))),
            });
            r.by_id.insert(a.id.to_lowercase(), app.clone());
            if let Some(w) = &a.wm_class {
                r.by_id.entry(w.to_lowercase()).or_insert(app.clone());
            }
            if let Some(exe) = &a.launcher {
                r.learn_exe(exe.as_ref(), &app);
            }
            if let Some(s) = &a.snap {
                // A snap may bring several entries; the main one is visible and named after the snap.
                let rank = (a.launcher.is_none(), a.shortcut, a.id != format!("{s}_{s}"), a.id.len());
                if snaps.get(s).is_none_or(|o| rank < o.0) {
                    snaps.insert(s.clone(), (rank, app.clone()));
                }
            }
            r.apps.push(app);
        }
        for (s, (_, app)) in snaps {
            r.by_id.entry(s.to_lowercase()).or_insert(app);
        }
        r
    }

    fn learn_exe(&mut self, exe: &std::path::Path, app: &Rc<App>) {
        let base = exe.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // Shared launchers say nothing about which application was started.
        const LAUNCHERS: &[&str] =
            &["flatpak", "env", "sh", "bash", "python3", "gjs", "java", "snap", "pkexec", "sudo", "wine", "xdg-open", ""];
        if LAUNCHERS.contains(&base.as_str()) {
            return;
        }
        let Some(f) = app.exe.clone() else { return };
        let rank = |a: &App| (a.shortcut, a.args, a.id.len());
        let better = |m: &HashMap<String, Rc<App>>, k: &str| m.get(k).is_none_or(|o| rank(app) < rank(o));
        let dir = f.rsplit_once('/').map_or("", |x| x.0).to_string();
        if better(&self.by_exe, &f) {
            self.by_exe.insert(f, app.clone());
        }
        let shared = ["/usr/bin", "/usr/sbin", "/bin", "/usr/local/bin", "/usr/games", "/usr/libexec", "/snap/bin", "/var/lib/snapd/snap/bin"];
        if !shared.contains(&dir.as_str()) && !dir.starts_with("/home") && better(&self.by_dir, &dir) {
            self.by_dir.insert(dir, app.clone());
        }
    }

    fn by_path(&self, exe: &str) -> Option<&Rc<App>> {
        self.by_exe.get(exe).or_else(|| {
            let mut d = exe;
            // /usr/share/code/code and /opt/x/app/bin/x both belong to the directory's application
            for _ in 0..2 {
                d = d.rsplit_once('/')?.0;
                if let Some(a) = self.by_dir.get(d) {
                    return Some(a);
                }
            }
            None
        })
    }

    fn resolve(&self, id: &str, exe: &str, launcher: Option<&str>) -> Option<Rc<App>> {
        // Every Chromium derivative names its scope after Chromium, so the executable knows better.
        let generic = id == "org.chromium.Chromium";
        let by_id = || self.by_id.get(&id.to_lowercase()).cloned();
        let by_launcher = || self.by_id.get(&launcher?.to_lowercase()).cloned();
        let app = if generic {
            by_launcher().or_else(|| self.by_path(exe).cloned()).or_else(by_id)
        } else {
            by_id().or_else(|| self.by_path(exe).cloned())
        }?;
        // A web app that happened to start the browser shares its processes with every other tab and window.
        let host = || self.by_path(app.exe.as_deref()?).filter(|h| !h.shortcut).cloned();
        Some(if app.shortcut { host().unwrap_or(app) } else { app })
    }
}

fn service_name(s: &str) -> &str {
    let s = s.strip_suffix("@user").or_else(|| s.strip_suffix("@autostart")).unwrap_or(s);
    if s == "org.gnome.Shell" { "GNOME Shell" } else { s }
}

pub fn groups(snap: &Snapshot, res: &Resolver) -> Vec<Group> {
    let by_pid: HashMap<u32, usize> = snap.procs.iter().enumerate().map(|(i, p)| (p.pid, i)).collect();
    let mut buckets: HashMap<Owner, Vec<usize>> = HashMap::new();
    for (i, p) in snap.procs.iter().enumerate() {
        buckets.entry(owner(&p.cgroup, p.kernel)).or_default().push(i);
    }
    let mut out: HashMap<Rc<str>, Group> = HashMap::new();
    for (own, procs) in buckets {
        let in_bucket: HashSet<u32> = procs.iter().map(|&i| snap.procs[i].pid).collect();
        // The process whose parent lives elsewhere started all the others.
        let main = procs
            .iter()
            .filter(|&&i| !in_bucket.contains(&snap.procs[i].ppid))
            .min_by_key(|&&i| snap.procs[i].start)
            .map_or(&snap.procs[procs[0]], |&i| &snap.procs[i]);
        let themed = |n: &str| gio::ThemedIcon::new(n).upcast::<gio::Icon>();
        let (id, name, icon, kind) = match &own {
            Owner::App(id) => {
                // A wrapper script left behind in the original scope still knows the real name.
                let launcher = by_pid.get(&main.ppid).and_then(|&i| match owner(&snap.procs[i].cgroup, false) {
                    Owner::App(a) => Some(a),
                    _ => None,
                });
                match res.resolve(id, &main.exe, launcher.as_deref()) {
                    Some(a) => (format!("app:{}", a.id), a.name.clone(), a.icon.clone(), Kind::App),
                    None => {
                        let n = id.rsplit('.').next().unwrap_or(id).to_string();
                        (format!("app:{id}"), n.into(), themed("application-x-executable"), Kind::App)
                    }
                }
            }
            Owner::UserService(s) => (format!("user:{s}"), service_name(s).into(), themed("system-run-symbolic"), Kind::Service),
            Owner::SystemService(s) => {
                (format!("sys:{s}"), s.as_str().into(), themed("emblem-system-symbolic"), Kind::Service)
            }
            Owner::Container(c) => (
                format!("ct:{c}"),
                tf("Container {}", &[c]).into(),
                themed("package-x-generic-symbolic"),
                Kind::Service,
            ),
            Owner::Kernel => ("kernel".into(), t("Kernel").into(), themed("computer-symbolic"), Kind::Service),
            Owner::Session => {
                ("session".into(), t("Login session").into(), themed("avatar-default-symbolic"), Kind::Service)
            }
        };
        let id: Rc<str> = id.into();
        let g = out.entry(id.clone()).or_insert_with(|| Group {
            key: Key::Group(id),
            name,
            kind,
            owner: own.clone(),
            icon,
            usage: Usage::default(),
            procs: vec![],
            units: vec![],
        });
        for i in procs {
            let p = &snap.procs[i];
            g.usage.add(&Usage::of(p));
            g.procs.push(i);
            if !g.units.iter().any(|u| u.2 == *p.cgroup) {
                if let Some((u, user)) = unit_of(&p.cgroup) {
                    g.units.push((u, user, p.cgroup.to_string()));
                }
            }
        }
    }
    let mut v: Vec<Group> = out.into_values().collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

pub const KEEP_SECS: f64 = 600.0;

/// One moment that can be revisited from the overview.
#[derive(Clone)]
pub struct Moment {
    pub t: f64,
    pub cpu: Vec<(Rc<str>, Key, f32)>,
    pub mem: Vec<(Rc<str>, Key, u64)>,
    /// For each GPU by PCI address: percent and bytes.
    pub gpus: Vec<(Rc<str>, Vec<(Rc<str>, Key, (f64, u64))>)>,
}

#[derive(Clone, Default)]
pub struct History {
    pub now: f64,
    series: HashMap<String, VecDeque<(f64, f32)>>,
    pub moments: VecDeque<Moment>,
    /// Consecutive seconds a process has kept at least one core busy.
    hogs: HashMap<Key, f64>,
}

/// Raise whenever `Packed` changes: a daemon started before an update may still be running.
const FORMAT: u32 = 2;
type Ranking<T> = Vec<(String, String, T)>;
/// Format, now, series, moments, hogs.
type Packed = (
    u32,
    f64,
    Vec<(String, Vec<(f64, f64)>)>,
    Vec<(f64, Ranking<f64>, Ranking<u64>, Vec<(String, Ranking<(f64, u64)>)>)>,
    Vec<(u32, u64, f64)>,
);

impl History {
    pub fn to_bytes(&self) -> glib::Bytes {
        fn pack<T, U>(v: &[(Rc<str>, Key, T)], f: impl Fn(&T) -> U) -> Ranking<U> {
            v.iter()
                .filter_map(|(n, k, v)| match k {
                    Key::Group(k) => Some((n.to_string(), k.to_string(), f(v))),
                    Key::Proc(..) => None,
                })
                .collect()
        }
        let p: Packed = (
            FORMAT,
            self.now,
            self.series.iter().map(|(k, q)| (k.clone(), q.iter().map(|p| (p.0, p.1 as f64)).collect())).collect(),
            self.moments
                .iter()
                .map(|m| {
                    let gpus = m.gpus.iter().map(|(pci, g)| (pci.to_string(), pack(g, |v| *v))).collect();
                    (m.t, pack(&m.cpu, |v| *v as f64), pack(&m.mem, |v| *v), gpus)
                })
                .collect(),
            self.hogs
                .iter()
                .filter_map(|(k, secs)| match k {
                    Key::Proc(pid, start) => Some((*pid, *start, *secs)),
                    Key::Group(_) => None,
                })
                .collect(),
        );
        p.to_variant().data_as_bytes()
    }

    /// None if the bytes are damaged or come from another version.
    pub fn from_bytes(b: Vec<u8>) -> Option<Self> {
        fn unpack<T, U>(v: Ranking<T>, f: impl Fn(T) -> U) -> Vec<(Rc<str>, Key, U)> {
            v.into_iter().map(|(n, k, v)| (n.into(), Key::Group(k.into()), f(v))).collect()
        }
        let v = glib::Variant::from_data::<Packed, _>(b);
        if !v.is_normal_form() {
            return None;
        }
        let (format, now, series, moments, hogs) = v.get::<Packed>()?;
        (format == FORMAT).then(|| History {
            now,
            series: series.into_iter().map(|(k, q)| (k, q.into_iter().map(|p| (p.0, p.1 as f32)).collect())).collect(),
            moments: moments
                .into_iter()
                .map(|(t, c, m, g)| Moment {
                    t,
                    cpu: unpack(c, |v| v as f32),
                    mem: unpack(m, |v| v),
                    gpus: g.into_iter().map(|(pci, g)| (pci.into(), unpack(g, |v| v))).collect(),
                })
                .collect(),
            hogs: hogs.into_iter().map(|(pid, start, secs)| (Key::Proc(pid, start), secs)).collect(),
        })
    }

    pub fn series(&self, id: &str) -> Option<&VecDeque<(f64, f32)>> {
        self.series.get(id)
    }

    fn put(&mut self, id: String, v: f32) {
        self.series.entry(id).or_default().push_back((self.now, v));
    }

    pub fn put_process(&mut self, id: &str, u: &Usage) {
        self.put(format!("{id}.cpu"), u.cpu);
        self.put(format!("{id}.mem"), u.mem as f32);
    }

    pub fn moment(&self, t: f64) -> Option<&Moment> {
        self.moments.iter().min_by(|a, b| (a.t - t).abs().total_cmp(&(b.t - t).abs()))
    }

    pub fn record(&mut self, s: &Snapshot, groups: &[Group]) {
        self.now = s.t;
        self.put("cpu".into(), s.cpu.usage);
        for (i, c) in s.cpu.cores.iter().enumerate() {
            self.put(format!("cpu.{i}"), *c);
        }
        if let Some(v) = s.cpu.temp {
            self.put("cpu.temp".into(), v);
        }
        self.put("mem".into(), s.mem.used() as f32 / s.mem.total.max(1) as f32 * 100.0);
        if s.mem.swap_total > 0 {
            self.put("swap".into(), s.mem.swap_used() as f32 / s.mem.swap_total as f32 * 100.0);
        }
        for (k, v) in [("cpu", s.psi.cpu), ("mem", s.psi.mem), ("io", s.psi.io)] {
            if let Some(v) = v {
                self.put(format!("psi.{k}"), v);
            }
        }
        for d in &s.disks {
            self.put(format!("disk.{}.r", d.dev), d.read as f32);
            self.put(format!("disk.{}.w", d.dev), d.write as f32);
            self.put(format!("disk.{}.a", d.dev), d.active);
        }
        for n in &s.nets {
            self.put(format!("net.{}.rx", n.dev), n.rx as f32);
            self.put(format!("net.{}.tx", n.dev), n.tx as f32);
        }
        self.put("disk.r".into(), s.disks.iter().map(|d| d.read as f32).sum());
        self.put("disk.w".into(), s.disks.iter().map(|d| d.write as f32).sum());
        self.put("net.rx".into(), s.nets.iter().map(|n| n.rx as f32).sum());
        self.put("net.tx".into(), s.nets.iter().map(|n| n.tx as f32).sum());
        for g in &s.gpus {
            self.put(format!("gpu.{}", g.pci), g.usage);
            if let (Some(u), Some(t)) = (g.vram_used, g.vram_total.filter(|t| *t > 0)) {
                self.put(format!("gpu.{}.vram", g.pci), u as f32 / t as f32 * 100.0);
            }
        }
        for b in &s.batteries {
            self.put(format!("bat.{}", b.name), b.watts.abs());
        }
        for g in groups {
            let Key::Group(k) = &g.key else { continue };
            self.put(format!("g:{k}.cpu"), g.usage.cpu);
            self.put(format!("g:{k}.mem"), g.usage.mem as f32);
        }
        let cutoff = self.now - KEEP_SECS;
        self.series.retain(|_, q| {
            while q.front().is_some_and(|x| x.0 < cutoff) {
                q.pop_front();
            }
            !q.is_empty()
        });

        let mut c: Vec<&Group> = groups.iter().collect();
        c.sort_by(|a, b| b.usage.cpu.total_cmp(&a.usage.cpu));
        let cpu = c.iter().take(5).map(|g| (g.name.clone(), g.key.clone(), g.usage.cpu)).collect();
        c.sort_by(|a, b| b.usage.mem.cmp(&a.usage.mem));
        let mem = c.iter().take(5).map(|g| (g.name.clone(), g.key.clone(), g.usage.mem)).collect();
        let gpus = s.gpus.iter().enumerate().map(|(i, gpu)| (gpu.pci.as_str().into(), top_of_gpu(i, s, groups))).collect();
        self.moments.push_back(Moment { t: self.now, cpu, mem, gpus });
        while self.moments.front().is_some_and(|m| m.t < cutoff) {
            self.moments.pop_front();
        }

        let one_core = 100.0 / s.cpu.cores.len().max(1) as f32;
        let mut hogs = HashMap::new();
        for p in s.procs.iter().filter(|p| !p.kernel && p.cpu >= one_core * 0.9) {
            let k = Key::Proc(p.pid, p.start);
            hogs.insert(k.clone(), self.hogs.get(&k).copied().unwrap_or(0.0) + s.dt);
        }
        self.hogs = hogs;
    }
}

/// Who uses one GPU the most; those that only hold memory on it come last.
fn top_of_gpu(gpu: usize, s: &Snapshot, groups: &[Group]) -> Vec<(Rc<str>, Key, (f64, u64))> {
    let mut v: Vec<_> = groups
        .iter()
        .filter_map(|g| {
            let mine = g.procs.iter().filter_map(|&i| s.procs[i].gpus.iter().find(|x| x.0 == gpu));
            let (pct, mem) = mine.fold((0.0, 0), |a, x| (a.0 + x.1 as f64, a.1 + x.2));
            (pct > 0.0 || mem > 0).then(|| (g.name.clone(), g.key.clone(), (pct.min(100.0), mem)))
        })
        .collect();
    // To the tenth that is shown, so that noise does not decide the order.
    let rank = |x: &(f64, u64)| ((x.0 * 10.0).round() as u64, x.1);
    v.sort_by_key(|x| std::cmp::Reverse(rank(&x.2)));
    v.truncate(5);
    v
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Severity {
    Notice,
    Warning,
    Critical,
}

pub struct Finding {
    pub severity: Severity,
    pub title: String,
    pub detail: String,
    pub target: Option<Key>,
}

/// Answers "why is my computer slow?" from pressure data rather than raw utilisation:
/// a busy CPU is fine, tasks that wait for it are not.
pub fn findings(s: &Snapshot, h: &History, groups: &[Group]) -> Vec<Finding> {
    let mut out = Vec::new();
    let top = |f: &dyn Fn(&Group) -> f64| groups.iter().max_by(|a, b| f(a).total_cmp(&f(b))).filter(|g| f(g) > 0.0);
    let free = s.mem.available as f64 / s.mem.total.max(1) as f64;
    let stalled = s.psi.mem.unwrap_or(0.0);
    if s.mem.total > 0 && (stalled > 10.0 || free < 0.06) {
        let g = top(&|g| g.usage.mem as f64);
        out.push(Finding {
            severity: if stalled > 30.0 || free < 0.03 { Severity::Critical } else { Severity::Warning },
            title: t("Memory is running out"),
            detail: g.map_or(String::new(), |g| {
                tf("{} uses the most: {}", &[&g.name, &fmt::bytes(g.usage.mem as f64)])
            }),
            target: g.map(|g| g.key.clone()),
        });
    }
    if s.psi.io.unwrap_or(0.0) > 25.0 {
        let g = top(&|g| g.usage.read + g.usage.write);
        out.push(Finding {
            severity: Severity::Warning,
            title: t("Programs are waiting for the disk"),
            detail: g.map_or(String::new(), |g| {
                tf("{} transfers the most: {}", &[&g.name, &fmt::rate(g.usage.read + g.usage.write)])
            }),
            target: g.map(|g| g.key.clone()),
        });
    }
    if s.psi.cpu.unwrap_or(0.0) > 30.0 {
        let g = top(&|g| g.usage.cpu as f64);
        out.push(Finding {
            severity: Severity::Warning,
            title: t("Programs are waiting for the processor"),
            detail: g.map_or(String::new(), |g| tf("{} uses the most: {}", &[&g.name, &fmt::percent(g.usage.cpu)])),
            target: g.map(|g| g.key.clone()),
        });
    }
    if let Some(v) = s.cpu.temp.filter(|v| *v >= 90.0) {
        let g = top(&|g| g.usage.cpu as f64);
        out.push(Finding {
            severity: Severity::Warning,
            title: tf("The processor is hot: {}", &[&fmt::temp(v)]),
            detail: g.map_or(String::new(), |g| tf("{} uses the most: {}", &[&g.name, &fmt::percent(g.usage.cpu)])),
            target: g.map(|g| g.key.clone()),
        });
    }
    for (k, secs) in h.hogs.iter().filter(|x| *x.1 >= 60.0) {
        if let Some(p) = s.procs.iter().find(|p| Key::Proc(p.pid, p.start) == *k) {
            out.push(Finding {
                severity: Severity::Notice,
                title: tf("{} has kept a core busy for {}", &[&p.name, &fmt::duration(*secs)]),
                detail: t("Fine if it is working on something, otherwise it may be stuck"),
                target: Some(k.clone()),
            });
        }
    }
    for m in s.mounts.iter().filter(|m| m.fraction() >= 0.95 && !m.path.starts_with("/boot")) {
        out.push(Finding {
            severity: if m.fraction() >= 0.985 { Severity::Critical } else { Severity::Warning },
            title: tf("{} is almost full", &[&m.path]),
            detail: tf("{} free", &[&fmt::bytes(m.avail as f64)]),
            target: None,
        });
    }
    let dead_fan = s.sensors.iter().any(|x| x.kind == SensorKind::Fan && x.value == 0.0);
    if dead_fan && s.cpu.temp.is_some_and(|v| v >= 95.0) {
        out.push(Finding {
            severity: Severity::Critical,
            title: t("A fan is not spinning although the processor is hot"),
            detail: String::new(),
            target: None,
        });
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.severity));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap() -> Snapshot {
        let mut s = Snapshot::default();
        s.mem.total = 100;
        s.mem.available = 50;
        s.cpu.cores = vec![0.0; 4];
        s
    }

    #[test]
    fn web_apps_belong_to_their_browser() {
        let app = |id: &str, exe: &str, shortcut| {
            Rc::new(App {
                id: id.into(),
                shortcut,
                exe: Some(exe.into()),
                args: 0,
                name: id.into(),
                icon: gio::ThemedIcon::new("x").upcast(),
            })
        };
        let browser = app("brave-browser", "/opt/brave/brave-browser", false);
        let keep = app("brave-keep-Default", "/opt/brave/brave-browser", true);
        let site = app("site", "/usr/bin/xdg-open", true);
        let r = Resolver {
            by_id: [&browser, &keep, &site].map(|a| (a.id.to_lowercase(), a.clone())).into(),
            by_exe: [("/opt/brave/brave-browser".to_string(), browser.clone())].into(),
            by_dir: [("/opt/brave".to_string(), browser.clone())].into(),
            apps: vec![],
        };
        let id = |id: &str, exe: &str, launcher| r.resolve(id, exe, launcher).unwrap().id.clone();
        // The browser itself, and the wrapper script left in the web app's scope.
        assert_eq!(id("org.chromium.Chromium", "/opt/brave/brave", Some("brave-keep-Default")), "brave-browser");
        assert_eq!(id("brave-keep-Default", "/usr/bin/bash", None), "brave-browser");
        // Nothing better is known about this one.
        assert_eq!(id("site", "/usr/bin/bash", None), "site");
    }

    #[test]
    fn snaps_are_found_by_their_name() {
        let entry = |id: &str, snap: &str, exe: &str, shown: bool| Installed {
            id: id.into(),
            name: id.into(),
            launcher: shown.then(|| exe.into()),
            exe: Some(exe.into()),
            snap: Some(snap.into()),
            ..Default::default()
        };
        let mut site = entry("chromium_site", "chromium", "/snap/bin/chromium", true);
        site.shortcut = true;
        let r = Resolver::from(&[
            entry("office_a", "office", "/snap/bin/office.a", false),
            entry("office_office", "office", "/snap/bin/office", true),
            entry("office_b", "office", "/snap/bin/office.b", true),
            site,
            entry("chromium_chromium", "chromium", "/snap/bin/chromium", true),
        ]);
        let id = |id: &str| r.resolve(id, "/snap/x/1/bin/x", None).map(|a| a.id.clone());
        assert_eq!(id("office").as_deref(), Some("office_office"));
        assert_eq!(id("chromium").as_deref(), Some("chromium_chromium"));
        assert_eq!(id("chromium_site").as_deref(), Some("chromium_chromium"));
        assert_eq!(id("onefetch"), None);
    }

    #[test]
    fn quiet_system_has_no_findings() {
        let mut s = snap();
        s.cpu.usage = 100.0; // busy is not a problem by itself
        assert!(findings(&s, &History::default(), &[]).is_empty());
    }

    #[test]
    fn worst_finding_first() {
        let mut s = snap();
        s.cpu.temp = Some(92.0);
        s.mem.available = 2;
        let f = findings(&s, &History::default(), &[]);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].severity, Severity::Critical);
    }

    #[test]
    fn history_is_bounded_and_finds_moments() {
        let mut h = History::default();
        let mut s = snap();
        for i in 0..1000 {
            s.t = 1.0 + i as f64;
            s.cpu.usage = i as f32 % 100.0;
            h.record(&s, &[]);
        }
        assert!(h.series("cpu").unwrap().len() <= 601);
        assert!(h.moments.len() <= 601);
        assert_eq!(h.moment(700.2).unwrap().t, 700.0);
        assert!(h.moment(1.0).unwrap().t >= 400.0);
    }

    #[test]
    fn history_survives_packing() {
        let mut h = History { now: 7.5, ..Default::default() };
        h.put("cpu".into(), 12.5);
        let k = |s: &str| Key::Group(s.into());
        h.moments.push_back(Moment {
            t: 7.5,
            cpu: vec![("Ağ".into(), k("app:a"), 3.5)],
            mem: vec![("B".into(), k("sys:b"), u64::MAX)],
            gpus: vec![("0000:00:02.0".into(), vec![("C".into(), k("app:c"), (1.5, 9))])],
        });
        h.hogs.insert(Key::Proc(4, 9), 61.0);
        let b = h.to_bytes().to_vec();
        let g = History::from_bytes(b.clone()).unwrap();
        assert_eq!((g.now, &g.series, &g.hogs), (h.now, &h.series, &h.hogs));
        assert_eq!((&g.moments[0].cpu, &g.moments[0].mem), (&h.moments[0].cpu, &h.moments[0].mem));
        assert_eq!(g.moments[0].gpus, h.moments[0].gpus);
        assert!(History::from_bytes(vec![]).is_none());
        assert!(History::from_bytes(b[..b.len() / 2].to_vec()).is_none());
        assert!(History::from_bytes((FORMAT + 1, 0.0).to_variant().data().to_vec()).is_none());
    }
}
