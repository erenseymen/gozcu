//! `gozcu --guard`: closes a program before memory runs out and the computer freezes.
//! A process of its own, so that it can be turned on without the recorder and has little to swap out.
use crate::actions::{self, Outcome, Target};
use crate::collect::{proc, read};
use crate::host::{self, Ask};
use crate::i18n::{t, tf};
use crate::ui::Settings;
use crate::{APP_ID, fmt};
use gtk::{gio, glib, prelude::*};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

pub const FILE: &str = "guard.ini";

/// Closing anything smaller would not help, and there would be no end to it.
const FLOOR: u64 = 100 << 20;
/// Per mille of all memory that a preferred program is counted heavier; the same as in earlyoom.
const BONUS: i64 = 300;
/// How long a program may take to quit by itself.
const PATIENCE: Duration = Duration::from_secs(10);
const BROWSERS: &[&str] = &["brave", "firefox", "chrome", "chromium"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    /// Percent of all memory that is still available.
    pub mem: u32,
    /// Percent of swap that is still free; 100 leaves swap out of it.
    pub swap: u32,
    pub first: Vec<String>,
    pub never: Vec<String>,
}

impl Rules {
    pub fn load(s: &Settings) -> Self {
        let list = |k: &str| s.get(k).map(|v| v.split(';').filter(|n| !n.is_empty()).map(String::from).collect());
        Rules {
            mem: s.int("mem", 7).clamp(1, 50) as u32,
            swap: s.int("swap", 10).clamp(0, 100) as u32,
            first: list("first").unwrap_or_else(|| BROWSERS.iter().map(|b| b.to_string()).collect()),
            never: list("never").unwrap_or_default(),
        }
    }

    pub fn save(&self, s: &Settings) {
        s.set("mem", &self.mem.to_string());
        s.set("swap", &self.swap.to_string());
        s.set("first", &self.first.join(";"));
        s.set("never", &self.never.join(";"));
    }
}

#[derive(Clone, Copy, Default)]
pub struct Free {
    pub total: u64,
    pub avail: u64,
    pub swap_total: u64,
    pub swap: u64,
}

impl Free {
    pub fn now() -> Option<Self> {
        Self::parse(&read("/proc/meminfo")?)
    }

    fn parse(s: &str) -> Option<Self> {
        let get = |k: &str| {
            let l = s.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix(':'))?;
            Some(l.split_ascii_whitespace().next()?.parse::<u64>().ok()? * 1024)
        };
        Some(Free {
            total: get("MemTotal")?,
            avail: get("MemAvailable")?,
            swap_total: get("SwapTotal").unwrap_or(0),
            swap: get("SwapFree").unwrap_or(0),
        })
    }

    /// Bytes until each limit is reached; zero once it is.
    fn room(&self, r: &Rules, scale: f64) -> (f64, f64) {
        let left = |free: u64, total: u64, pct: u32| (free as f64 - total as f64 * pct as f64 / 100.0 * scale).max(0.0);
        let swap = if r.swap >= 100 { 0.0 } else { left(self.swap, self.swap_total, r.swap) };
        (left(self.avail, self.total, r.mem), swap)
    }

    fn low(&self, r: &Rules) -> bool {
        self.room(r, 1.0) == (0.0, 0.0)
    }

    /// Half of the limits: no time left to ask politely.
    fn critical(&self, r: &Rules) -> bool {
        self.room(r, 0.5) == (0.0, 0.0)
    }

    /// Sleeps no longer than memory and swap could take to fill up to the limits.
    fn pause(&self, r: &Rules) -> Duration {
        let (mem, swap) = self.room(r, 1.0);
        Duration::from_secs_f64((mem / 6e9 + swap / 8e8).clamp(0.1, 1.0))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Program {
    pub target: Target,
    pub name: String,
    exe: String,
    /// One page of a browser, which survives without it.
    tab: bool,
    pub mem: u64,
    /// The kernel's own opinion of how much would be gained, 0..=2000.
    score: i64,
}

impl Program {
    pub fn title(&self) -> String {
        if self.tab { tf("A {} tab", &[&self.exe]) } else { self.name.clone() }
    }

    fn is_any(&self, names: &[String]) -> bool {
        names.iter().any(|n| n.eq_ignore_ascii_case(&self.name) || n.eq_ignore_ascii_case(&self.exe))
    }
}

fn program(pid: u32, me: u32) -> Option<Program> {
    let status = read(format!("/proc/{pid}/status"))?;
    let get = |k: &str| status.lines().find_map(|l| l.strip_prefix(k));
    // We are not allowed to signal anybody else's.
    if get("Uid:")?.split_ascii_whitespace().take(2).any(|u| u.parse() != Ok(me)) {
        return None;
    }
    let kb = |k: &str| get(k).and_then(|v| v.split_ascii_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0);
    let mem = (kb("RssAnon:") + kb("RssShmem:") + kb("VmSwap:")) * 1024;
    if mem < FLOOR {
        return None;
    }
    let st = proc::parse_stat(&read(format!("/proc/{pid}/stat"))?)?;
    let cmd = read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let path = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_default();
    let path = path.to_string_lossy().trim_end_matches(" (deleted)").to_string();
    // The kernel hides the executable of a sandboxed browser tab; its command line still has it.
    let from = if path.is_empty() { cmd.split(['\0', ' ']).next().unwrap_or("") } else { &path };
    let exe = from.rsplit('/').next().unwrap_or("").to_string();
    Some(Program {
        target: (pid, st.start),
        name: proc::full_name(&st.comm, &cmd, &path),
        // Chromium replaces the zero bytes between its arguments with spaces.
        tab: BROWSERS.contains(&exe.as_str())
            && cmd.split(['\0', ' ']).any(|a| a == "--type=renderer" || a == "-contentproc"),
        exe,
        mem,
        score: read(format!("/proc/{pid}/oom_score"))?.parse().ok()?,
    })
}

fn programs() -> Vec<Program> {
    // SAFETY: has no preconditions.
    let me = unsafe { libc::getuid() };
    let dir = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    dir.filter_map(|e| program(e.file_name().to_str()?.parse().ok()?, me)).collect()
}

/// What closing would cost more than it brings, whatever the settings say.
pub fn untouchable(name: &str, pid: u32) -> bool {
    const NAMES: &[&str] = &["gozcu", "sshd", "sshd-session", "apt", "apt-get", "nala", "dpkg", "packagekitd"];
    actions::is_critical(name, pid) || NAMES.contains(&name)
}

fn pick(all: Vec<Program>, r: &Rules, skip: &HashSet<Target>) -> Option<Program> {
    all.into_iter()
        .filter(|p| !skip.contains(&p.target) && !p.is_any(&r.never))
        .filter(|p| !untouchable(&p.name, p.target.0) && !untouchable(&p.exe, p.target.0))
        .max_by_key(|p| (p.score + if p.is_any(&r.first) { BONUS } else { 0 }, p.mem))
}

/// Which program would have to go if memory ran out right now.
pub fn next(r: &Rules) -> Option<Program> {
    if host::sandboxed() {
        return host::ask(Ask::Next(r.clone())).flatten();
    }
    pick(programs(), r, &HashSet::new())
}

/// Asks first and forces when there is no time or no answer. False if the program is still there.
fn close(target: Target, patience: Duration, low: impl Fn() -> bool, critical: impl Fn() -> bool) -> bool {
    if actions::signal(target, libc::SIGTERM) == Outcome::Denied {
        return false;
    }
    let (start, mut forced) = (Instant::now(), None);
    loop {
        std::thread::sleep(Duration::from_millis(100));
        if !actions::alive(target) {
            return true;
        }
        match forced {
            None if critical() || (start.elapsed() > patience && low()) => {
                actions::signal(target, libc::SIGKILL);
                forced = Some(Instant::now());
            }
            // Memory is fine again, so it may take all the time it wants.
            None if start.elapsed() > patience => return false,
            Some(at) if at.elapsed() > patience => return false,
            _ => {}
        }
    }
}

fn journal() -> PathBuf {
    host::data_dir().join("closed")
}

fn parse_closed(s: &str) -> Vec<(f64, u64, String)> {
    s.lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            Some((f.next()?.parse().ok()?, f.next()?.parse().ok()?, f.next()?.to_string()))
        })
        .collect()
}

/// Programs that had to go, oldest first: Unix time, bytes, name.
pub fn closed() -> Vec<(f64, u64, String)> {
    if host::sandboxed() {
        return host::ask(Ask::Closed).unwrap_or_default();
    }
    parse_closed(&read(journal()).unwrap_or_default())
}

fn remember(p: &Program) {
    let now = std::time::UNIX_EPOCH.elapsed().map_or(0.0, |d| d.as_secs_f64());
    let mut all = closed();
    all.push((now.round(), p.mem, p.title().replace(['\n', '\t'], " ")));
    let text: String = all.iter().rev().take(20).rev().map(|(t, m, n)| format!("{t}\t{m}\t{n}\n")).collect();
    let path = journal();
    let saved = std::fs::create_dir_all(path.parent().unwrap_or(&path)).and_then(|_| std::fs::write(&path, text));
    if let Err(e) = saved {
        eprintln!("gozcu: cannot write {}: {e}", path.display());
    }
}

/// On a thread of its own: a desktop that is short of memory may take its time to answer.
fn notify(title: String, body: String) {
    std::thread::spawn(move || {
        let hints = HashMap::from([("desktop-entry", APP_ID.to_variant())]);
        let args = (t("Gözcü"), 0u32, APP_ID, title, body, Vec::<String>::new(), hints, -1i32);
        let name = "org.freedesktop.Notifications";
        let r = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).and_then(|bus| {
            bus.call_sync(
                Some(name),
                "/org/freedesktop/Notifications",
                name,
                "Notify",
                Some(&args.to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                10_000,
                gio::Cancellable::NONE,
            )
        });
        if let Err(e) = r {
            eprintln!("gozcu: cannot show a notification: {e}");
        }
    });
}

pub fn run() -> glib::ExitCode {
    let file = host::config_dir().join(FILE);
    let changed = || -> Option<SystemTime> { file.metadata().ok()?.modified().ok() };
    let mut version = changed();
    let mut rules = Rules::load(&Settings::load(FILE));
    let mut stubborn = HashSet::new();
    let mut helpless = false;
    loop {
        let v = changed();
        if v != version {
            version = v;
            rules = Rules::load(&Settings::load(FILE));
        }
        let Some(free) = Free::now() else {
            eprintln!("gozcu: cannot read /proc/meminfo");
            return glib::ExitCode::FAILURE;
        };
        if !free.low(&rules) {
            helpless = false;
            stubborn.clear();
            std::thread::sleep(free.pause(&rules));
            continue;
        }
        let Some(p) = pick(programs(), &rules, &stubborn) else {
            if !helpless {
                helpless = true;
                eprintln!("gozcu: memory is low, but there is nothing to close");
                notify(t("Memory is running out"), t("Gözcü found no program it could close"));
            }
            std::thread::sleep(Duration::from_secs(1));
            continue;
        };
        eprintln!("gozcu: {} available, closing {} ({})", fmt::bytes(free.avail as f64), p.name, p.target.0);
        let now = |f: fn(&Free, &Rules) -> bool| Free::now().is_some_and(|x| f(&x, &rules));
        if close(p.target, PATIENCE, || now(Free::low), || now(Free::critical)) {
            remember(&p);
            notify(
                tf("Closed to free memory: {}", &[&p.title()]),
                tf("It was using {}. Memory was about to run out.", &[&fmt::bytes(p.mem as f64)]),
            );
        } else {
            stubborn.insert(p.target);
        }
        // The kernel needs a moment to take the memory back.
        std::thread::sleep(Duration::from_millis(300));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    fn rules() -> Rules {
        Rules { mem: 10, swap: 10, first: vec!["brave".into()], never: vec!["Code".into()] }
    }

    fn p(pid: u32, name: &str, score: i64) -> Program {
        Program { target: (pid, 1), name: name.into(), exe: name.into(), tab: false, mem: FLOOR, score }
    }

    #[test]
    fn acts_only_when_memory_and_swap_are_both_low() {
        let f = |avail, swap| Free { total: 1000, avail, swap_total: 1000, swap };
        let r = rules();
        assert!(!f(500, 0).low(&r));
        assert!(!f(50, 500).low(&r));
        assert!(f(100, 100).low(&r) && !f(100, 100).critical(&r));
        assert!(f(50, 50).critical(&r));
        // Without swap, or when told to ignore it, memory alone decides.
        assert!(Free { total: 1000, avail: 90, ..Default::default() }.low(&r));
        assert!(f(90, 900).low(&Rules { swap: 100, ..r }));
    }

    #[test]
    fn picks_the_heaviest_but_respects_the_lists() {
        let best = |v: Vec<Program>| pick(v, &rules(), &HashSet::from([(9, 1)])).map(|p| p.target.0);
        assert_eq!(best(vec![p(1000, "a", 700), p(1001, "b", 800)]), Some(1001));
        assert_eq!(best(vec![p(1000, "a", 700), p(1001, "Brave", 500)]), Some(1001));
        assert_eq!(best(vec![p(1000, "a", 900), p(1001, "brave", 500)]), Some(1000));
        assert_eq!(best(vec![p(1000, "code", 900), p(1001, "gnome-shell", 900), p(9, "x", 900)]), None);
    }

    #[test]
    fn meminfo() {
        let f = Free::parse("MemTotal:  100 kB\nMemFree: 1 kB\nMemAvailable:  40 kB\n").unwrap();
        assert_eq!((f.total, f.avail, f.swap_total), (102400, 40960, 0));
        assert!(Free::now().is_some());
    }

    #[test]
    fn journal_lines() {
        assert_eq!(parse_closed("5\t7\ta b\nbroken\n"), [(5.0, 7, "a b".to_string())]);
    }

    /// A child that says when it is ready, and is reaped in the background once it ends.
    fn child(script: &str) -> Target {
        use std::io::Read;
        let mut c = Command::new("sh").args(["-c", script]).stdout(Stdio::piped()).spawn().unwrap();
        c.stdout.take().unwrap().read_exact(&mut [0; 3]).unwrap();
        let pid = c.id();
        let start = proc::start_time(pid).unwrap();
        std::thread::spawn(move || c.wait());
        (pid, start)
    }

    #[test]
    fn asks_before_it_forces() {
        const DEAF: &str = "trap '' TERM; echo ok; while :; do sleep 0.05; done";
        let short = Duration::from_millis(300);
        assert!(close(child("echo ok; exec sleep 9"), PATIENCE, || true, || false));
        assert!(close(child(DEAF), PATIENCE, || true, || true));
        assert!(close(child(DEAF), short, || true, || false));
        // Memory recovered in the meantime: nothing is forced.
        let c = child(DEAF);
        assert!(!close(c, short, || false, || false));
        assert!(actions::alive(c));
        actions::signal(c, libc::SIGKILL);
    }
}
