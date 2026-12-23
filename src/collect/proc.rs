use super::read;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// Start time in clock ticks. (pid, start) identifies a process even if the PID is reused.
    pub start: u64,
    pub name: Arc<str>,
    pub cmd: Arc<str>,
    pub exe: Arc<str>,
    pub cgroup: Arc<str>,
    pub user: Arc<str>,
    pub state: char,
    pub nice: i32,
    pub threads: u32,
    /// Share of the whole machine, 0..=100.
    pub cpu: f32,
    pub mem: u64,
    pub swap: u64,
    /// None when the kernel does not let us see it (other users' processes).
    pub read: Option<f64>,
    pub write: Option<f64>,
    pub gpu: f32,
    pub vram: u64,
    /// The same for each GPU it uses: index into `Snapshot::gpus`, percent, bytes.
    pub gpus: Vec<(usize, f32, u64)>,
    pub kernel: bool,
}

const PF_KTHREAD: u64 = 0x0020_0000;

#[derive(Debug, PartialEq)]
pub struct Stat {
    pub comm: String,
    pub state: char,
    pub ppid: u32,
    pub ticks: u64,
    pub nice: i32,
    pub threads: u32,
    pub start: u64,
    pub flags: u64,
}

/// The command name may itself contain spaces and parentheses, so split at the last ')'.
pub fn parse_stat(s: &str) -> Option<Stat> {
    let (open, close) = (s.find('(')?, s.rfind(')')?);
    let comm = s.get(open + 1..close)?.to_string();
    let f: Vec<&str> = s.get(close + 1..)?.split_ascii_whitespace().collect();
    let n = |i: usize| f.get(i).and_then(|v| v.parse::<i64>().ok());
    Some(Stat {
        comm,
        state: f.first()?.chars().next()?,
        ppid: n(1)? as u32,
        flags: n(6)? as u64,
        ticks: (n(11)? + n(12)?) as u64,
        nice: n(16)? as i32,
        threads: n(17)? as u32,
        start: n(19)? as u64,
    })
}

pub fn start_time(pid: u32) -> Option<u64> {
    parse_stat(&read(format!("/proc/{pid}/stat"))?).map(|s| s.start)
}

struct Cached {
    start: u64,
    comm: String,
    name: Arc<str>,
    cmd: Arc<str>,
    exe: Arc<str>,
    cgroup: Arc<str>,
    ticks: u64,
    io: Option<(u64, u64)>,
    seen: u64,
}

pub struct ProcReader {
    cache: HashMap<u32, Cached>,
    users: HashMap<u32, Arc<str>>,
    round: u64,
    page: u64,
    hz: f64,
}

fn cgroup_of(pid: u32) -> Arc<str> {
    read(format!("/proc/{pid}/cgroup"))
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("0::").map(Arc::from)))
        .unwrap_or_else(|| "".into())
}

/// The kernel truncates comm to 15 bytes; recover the full name from argv[0] or the executable.
pub fn full_name(comm: &str, cmd: &str, exe: &str) -> String {
    if comm.len() >= 15 {
        let argv0 = cmd.split('\0').next().unwrap_or("");
        for c in [exe, argv0] {
            let base = c.rsplit('/').next().unwrap_or("");
            if base.starts_with(comm) {
                return base.to_string();
            }
        }
    }
    comm.to_string()
}

fn user_name(uid: u32) -> Arc<str> {
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut out = std::ptr::null_mut();
    // SAFETY: all pointers refer to live locals and the buffer length is passed correctly.
    let ok = unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) };
    if ok == 0 && !out.is_null() {
        // SAFETY: on success pw_name points to a NUL-terminated string inside buf.
        return unsafe { std::ffi::CStr::from_ptr(pw.pw_name) }.to_string_lossy().into();
    }
    uid.to_string().into()
}

impl ProcReader {
    pub fn new() -> Self {
        // SAFETY: sysconf has no preconditions.
        let (page, hz) = unsafe { (libc::sysconf(libc::_SC_PAGESIZE), libc::sysconf(libc::_SC_CLK_TCK)) };
        Self { cache: HashMap::new(), users: HashMap::new(), round: 0, page: page as u64, hz: hz as f64 }
    }

    pub fn read(&mut self, dt: f64, cores: usize) -> Vec<Proc> {
        self.round += 1;
        let mut out = Vec::with_capacity(self.cache.len() + 16);
        let Ok(dir) = std::fs::read_dir("/proc") else { return out };
        for e in dir.flatten() {
            if let Some(pid) = e.file_name().to_str().and_then(|n| n.parse().ok()) {
                // A process can vanish between any two reads; just skip it then.
                if let Some(p) = self.one(pid, dt, cores) {
                    out.push(p);
                }
            }
        }
        let round = self.round;
        self.cache.retain(|_, c| c.seen == round);
        out
    }

    fn one(&mut self, pid: u32, dt: f64, cores: usize) -> Option<Proc> {
        let st = parse_stat(&read(format!("/proc/{pid}/stat"))?)?;
        let kernel = st.flags & PF_KTHREAD != 0;

        let (mut uid, mut swap) = (0, 0);
        let status = if kernel { String::new() } else { read(format!("/proc/{pid}/status"))? };
        for l in status.lines() {
            if let Some(v) = l.strip_prefix("Uid:") {
                uid = v.split_ascii_whitespace().nth(1)?.parse().ok()?;
            } else if let Some(v) = l.strip_prefix("VmSwap:") {
                swap = v.split_ascii_whitespace().next()?.parse::<u64>().ok()? * 1024;
                break;
            }
        }
        let mem = if kernel {
            0
        } else {
            let s = read(format!("/proc/{pid}/statm"))?;
            let mut f = s.split(' ').skip(1).map(|v| v.parse::<u64>().unwrap_or(0));
            let (rss, shared) = (f.next()?, f.next()?);
            rss.saturating_sub(shared) * self.page
        };
        let io = if kernel {
            None
        } else {
            read(format!("/proc/{pid}/io")).and_then(|s| {
                let g = |k: &str| s.lines().find_map(|l| l.strip_prefix(k)?.trim().parse::<u64>().ok());
                Some((g("read_bytes:")?, g("write_bytes:")?))
            })
        };

        let stale = match self.cache.get(&pid) {
            Some(c) => c.start != st.start || c.comm != st.comm,
            None => true,
        };
        let is_new = self.cache.get(&pid).is_none_or(|c| c.start != st.start);
        if stale {
            let cmd = read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let cmd = cmd.trim_end_matches('\0');
            let exe = std::fs::read_link(format!("/proc/{pid}/exe"))
                .map(|p| p.to_string_lossy().trim_end_matches(" (deleted)").to_string())
                .unwrap_or_default();
            let (ticks, old_io) = match self.cache.get(&pid) {
                Some(c) if !is_new => (c.ticks, c.io),
                _ => (st.ticks, io),
            };
            self.cache.insert(pid, Cached {
                start: st.start,
                name: full_name(&st.comm, cmd, &exe).into(),
                comm: st.comm.clone(),
                cmd: cmd.replace('\0', " ").into(),
                exe: exe.into(),
                cgroup: cgroup_of(pid),
                ticks,
                io: old_io,
                seen: 0,
            });
        }
        let round = self.round;
        let c = self.cache.get_mut(&pid)?;
        // Launchers move processes into their own scope shortly after start.
        if !stale && !kernel && (round + pid as u64) % 5 == 0 {
            let cg = cgroup_of(pid);
            if cg != c.cgroup {
                c.cgroup = cg;
            }
        }
        let cpu = if dt > 0.0 {
            (st.ticks.saturating_sub(c.ticks) as f64 / self.hz / dt / cores as f64 * 100.0).min(100.0)
        } else {
            0.0
        };
        let rate = |new: u64, old: u64| if dt > 0.0 { new.saturating_sub(old) as f64 / dt } else { 0.0 };
        let (rd, wr) = match (io, c.io) {
            (Some(n), Some(o)) => (Some(rate(n.0, o.0)), Some(rate(n.1, o.1))),
            (Some(_), None) => (Some(0.0), Some(0.0)),
            _ => (None, None),
        };
        c.ticks = st.ticks;
        c.io = io;
        c.seen = round;
        Some(Proc {
            pid,
            ppid: st.ppid,
            start: st.start,
            name: c.name.clone(),
            cmd: c.cmd.clone(),
            exe: c.exe.clone(),
            cgroup: c.cgroup.clone(),
            user: self.users.entry(uid).or_insert_with(|| user_name(uid)).clone(),
            state: st.state,
            nice: st.nice,
            threads: st.threads,
            cpu: cpu as f32,
            mem,
            swap,
            read: rd,
            write: wr,
            gpu: 0.0,
            vram: 0,
            gpus: vec![],
            kernel,
        })
    }
}

/// Only who uses the processor, at a fraction of the cost of `ProcReader`.
pub struct TopReader {
    last: Option<Instant>,
    /// Ticks and start time at the last reading.
    ticks: HashMap<u32, (u64, u64)>,
    /// Kernel threads, usually more than half of everything in /proc.
    skip: HashSet<u32>,
    round: u64,
    hz: f64,
}

impl TopReader {
    pub fn new() -> Self {
        // SAFETY: sysconf has no preconditions.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        Self { last: None, ticks: HashMap::new(), skip: HashSet::new(), round: 0, hz }
    }

    /// Everything seen by the last reading, with nothing but the identity filled in.
    pub fn programs(&self) -> Vec<Proc> {
        self.ticks.iter().map(|(&pid, &(_, start))| Proc { pid, start, ..Default::default() }).collect()
    }

    /// The busiest programs by name, processes of the same name added up. Shares of the whole machine.
    pub fn read(&mut self, cores: usize, count: usize) -> Vec<(String, f32)> {
        let now = Instant::now();
        let dt = self.last.replace(now).map_or(0.0, |l| (now - l).as_secs_f64());
        // A number may pass from a kernel thread to a program.
        if self.round % 60 == 0 {
            self.skip.clear();
        }
        self.round += 1;
        let mut ticks = HashMap::with_capacity(self.ticks.len() + 16);
        let mut used: HashMap<String, (u64, u32)> = HashMap::new();
        for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            if self.skip.contains(&pid) {
                continue;
            }
            let Some(st) = read(format!("/proc/{pid}/stat")).and_then(|s| parse_stat(&s)) else { continue };
            if st.flags & PF_KTHREAD != 0 {
                self.skip.insert(pid);
                continue;
            }
            // Something new has used all its time since we last looked, unless this is the first look.
            let old = self.ticks.get(&pid).filter(|o| o.1 == st.start).map_or(0, |o| o.0);
            ticks.insert(pid, (st.ticks, st.start));
            let d = st.ticks.saturating_sub(old);
            if d > 0 {
                let u = used.entry(st.comm).or_insert((0, pid));
                u.0 += d;
            }
        }
        self.ticks = ticks;
        if dt <= 0.0 {
            return Vec::new();
        }
        let mut v: Vec<_> = used.into_iter().collect();
        v.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(&b.0)));
        v.truncate(count);
        v.into_iter()
            .map(|(comm, (d, pid))| {
                let name = if comm.len() < 15 {
                    comm
                } else {
                    let cmd = read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_default();
                    full_name(&comm, &cmd, exe.to_string_lossy().trim_end_matches(" (deleted)"))
                };
                (name, (d as f64 / self.hz / dt / cores.max(1) as f64 * 100.0).min(100.0) as f32)
            })
            .collect()
    }
}

/// What a control group says about who a process belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Owner {
    App(String),
    UserService(String),
    SystemService(String),
    Container(String),
    Kernel,
    Session,
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        if b[i] == b'\\' && b.get(i + 1) == Some(&b'x') {
            if let Some(v) = s.get(i + 2..i + 4).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `app[-<launcher>]-<ApplicationID>-<RANDOM>.scope` or `app[-<launcher>]-<ApplicationID>[@<RANDOM>].service`,
/// see the XDG "Desktop Environments" document of systemd.
fn app_id(unit: &str) -> Option<String> {
    let body = unit.strip_prefix("app-")?;
    let body = if let Some(b) = body.strip_suffix(".scope") {
        b.rsplit_once('-').map_or(b, |x| x.0)
    } else if let Some(b) = body.strip_suffix(".service") {
        b.split_once('@').map_or(b, |x| x.0)
    } else {
        body.strip_suffix(".slice")?
    };
    // '-' inside the ID is escaped, so a remaining one separates the launcher.
    Some(unescape(body.rsplit_once('-').map_or(body, |x| x.1)))
}

pub fn owner(cgroup: &str, kernel: bool) -> Owner {
    if kernel {
        return Owner::Kernel;
    }
    let mut parts = cgroup.split('/').filter(|p| !p.is_empty());
    let in_user = cgroup.contains("/user@");
    for p in parts.by_ref() {
        if let Some(id) = app_id(p) {
            return Owner::App(id);
        }
        // snap.<name>.<app>-<uuid>.scope
        if in_user && p.ends_with(".scope") {
            if let Some(name) = p.strip_prefix("snap.").and_then(|s| s.split('.').next()) {
                return Owner::App(name.to_string());
            }
        }
        for prefix in ["docker-", "libpod-", "cri-containerd-"] {
            if let Some(id) = p.strip_prefix(prefix).and_then(|s| s.strip_suffix(".scope")) {
                return Owner::Container(id.chars().take(12).collect());
            }
        }
        if let Some(id) = p.strip_prefix("lxc.payload.") {
            return Owner::Container(id.to_string());
        }
        if let Some(s) = p.strip_suffix(".service") {
            if !s.starts_with("user@") {
                let s = unescape(s);
                return if in_user { Owner::UserService(s) } else { Owner::SystemService(s) };
            }
        }
    }
    Owner::Session
}

/// Unit name plus whether the user's own service manager runs it.
pub fn unit_of(cgroup: &str) -> Option<(String, bool)> {
    let u = cgroup.split('/').rfind(|p| p.ends_with(".scope") || p.ends_with(".service"))?;
    let user = cgroup.contains("/user@") && !u.starts_with("user@");
    Some((u.to_string(), user))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_with_hostile_comm() {
        let s = "42 (a) R (b c) S 7 42 42 0 -1 4194304 1 2 3 4 100 50 0 0 20 -5 9 0 12345 1 2";
        let p = parse_stat(s).unwrap();
        assert_eq!(p.comm, "a) R (b c");
        assert_eq!((p.state, p.ppid, p.ticks, p.nice, p.threads, p.start), ('S', 7, 150, -5, 9, 12345));
        assert!(parse_stat("42 (x").is_none());
        assert!(parse_stat("").is_none());
    }

    #[test]
    fn owners() {
        let u = "/user.slice/user-1000.slice/user@1000.service/app.slice/";
        let app = |s: &str| Owner::App(s.into());
        assert_eq!(owner(&format!("{u}app-gnome-brave\\x2dbrowser-10715.scope"), false), app("brave-browser"));
        assert_eq!(owner(&format!("{u}app-flatpak-com.spotify.Client-414.scope"), false), app("com.spotify.Client"));
        assert_eq!(owner(&format!("{u}app-com.microsoft.VSCode-50798.scope"), false), app("com.microsoft.VSCode"));
        assert_eq!(owner(&format!("{u}app-gnome-foo@autostart.service"), false), app("foo"));
        assert_eq!(owner(&format!("{u}snap.firefox.firefox-ab-cd.scope"), false), app("firefox"));
        assert_eq!(
            owner("/user.slice/user-1000.slice/user@1000.service/session.slice/org.gnome.Shell@user.service", false),
            Owner::UserService("org.gnome.Shell@user".into())
        );
        assert_eq!(owner("/system.slice/smbd.service", false), Owner::SystemService("smbd".into()));
        assert_eq!(
            owner("/system.slice/docker-e549a0c0c36d989cb66a.scope", false),
            Owner::Container("e549a0c0c36d".into())
        );
        assert_eq!(owner("/user.slice/user-1000.slice/session-1.scope", false), Owner::Session);
        assert_eq!(owner("/user.slice/user-1000.slice/user@1000.service/init.scope", false), Owner::Session);
        assert_eq!(owner("/", true), Owner::Kernel);
    }

    #[test]
    fn units() {
        assert_eq!(unit_of("/system.slice/a.service"), Some(("a.service".into(), false)));
        assert_eq!(unit_of("/user.slice/user@1.service/app.slice/x.scope"), Some(("x.scope".into(), true)));
        assert_eq!(unit_of("/user.slice/user@1.service"), Some(("user@1.service".into(), false)));
        assert_eq!(unit_of("/"), None);
    }

    #[test]
    fn sees_itself() {
        let me = std::process::id();
        let procs = ProcReader::new().read(0.0, 1);
        let p = procs.iter().find(|p| p.pid == me).expect("own process");
        assert!(p.mem > 0 && !p.kernel);
        assert_eq!(Some(p.start), start_time(me));
    }

    #[test]
    fn a_busy_program_is_on_top() {
        let mut top = TopReader::new();
        assert!(top.read(1, 3).is_empty());
        let t = Instant::now();
        while t.elapsed().as_millis() < 200 {
            std::hint::spin_loop();
        }
        let me = parse_stat(&read("/proc/self/stat").unwrap()).unwrap().comm;
        let v = top.read(1, usize::MAX);
        assert!(v.iter().any(|(n, cpu)| n.starts_with(&me) && *cpu > 20.0), "{v:?}");
        assert!(v.is_sorted_by(|a, b| a.1 >= b.1));
    }
}
