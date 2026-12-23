//! Things that change the system.
use crate::collect::{proc, read};
use crate::host::{self, Ask};
use serde::{Deserialize, Serialize};
use std::process::Command;

pub type Target = (u32, u64);

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
    Done,
    /// Belongs to someone else; needs an administrator.
    Denied,
    /// Exited already, or the PID now belongs to another process.
    Gone,
}

/// Signals through a pidfd opened *before* checking the start time, so a recycled PID can never be hit.
pub fn signal(t: Target, sig: i32) -> Outcome {
    if host::sandboxed() {
        return host::ask(Ask::Signal(t, sig)).unwrap_or(Outcome::Gone);
    }
    // SAFETY: plain system calls on integers; the descriptor is closed on every path.
    unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, t.0, 0) as i32;
        if fd < 0 {
            return Outcome::Gone;
        }
        let r = if proc::start_time(t.0) != Some(t.1) {
            Outcome::Gone
        } else if libc::syscall(libc::SYS_pidfd_send_signal, fd, sig, std::ptr::null::<u8>(), 0) == 0 {
            Outcome::Done
        } else if *libc::__errno_location() == libc::EPERM {
            Outcome::Denied
        } else {
            Outcome::Gone
        };
        libc::close(fd);
        r
    }
}

pub fn alive(t: Target) -> bool {
    if host::sandboxed() {
        return host::ask(Ask::Alive(t)).unwrap_or(false);
    }
    read(format!("/proc/{}/stat", t.0))
        .and_then(|s| proc::parse_stat(&s))
        .is_some_and(|s| s.start == t.1 && s.state != 'Z')
}

fn still_same(ts: &[Target]) -> Vec<String> {
    ts.iter().filter(|t| proc::start_time(t.0) == Some(t.1)).map(|t| t.0.to_string()).collect()
}

fn run(cmd: &mut Command) -> Result<(), String> {
    let o = cmd.output().map_err(|e| e.to_string())?;
    if o.status.success() {
        return Ok(());
    }
    // pkexec: 126 = dialog dismissed, 127 = not authorised
    let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
    Err(if err.is_empty() { format!("exit code {}", o.status.code().unwrap_or(-1)) } else { err })
}

/// Blocks on the password dialog: call from a worker thread.
pub fn signal_as_admin(ts: &[Target], sig: i32) -> Result<(), String> {
    if host::sandboxed() {
        return host::try_ask(Ask::SignalAsAdmin(ts.to_vec(), sig));
    }
    let pids = still_same(ts);
    if pids.is_empty() {
        return Ok(());
    }
    run(Command::new("pkexec").arg("kill").arg(format!("-{sig}")).arg("--").args(pids))
}

/// Sets every thread, since nice is per thread on Linux. Falls back to pkexec when raising priority.
pub fn renice(ts: &[Target], nice: i32) -> Result<(), String> {
    if host::sandboxed() {
        return host::try_ask(Ask::Renice(ts.to_vec(), nice));
    }
    let mut denied = Vec::new();
    for t in ts {
        if proc::start_time(t.0) != Some(t.1) {
            continue;
        }
        for task in std::fs::read_dir(format!("/proc/{}/task", t.0)).into_iter().flatten().flatten() {
            let Some(tid) = task.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
            // SAFETY: no pointers involved.
            let r = unsafe { libc::setpriority(libc::PRIO_PROCESS, tid, nice) };
            if r != 0 && matches!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EPERM | libc::EACCES)) {
                denied.push(tid.to_string());
            }
        }
    }
    if denied.is_empty() {
        return Ok(());
    }
    run(Command::new("pkexec").arg("renice").arg("-n").arg(nice.to_string()).arg("-p").args(denied))
}

/// Polkit asks for a password by itself when a system unit is involved.
pub fn systemctl(user: bool, args: &[&str]) -> Result<(), String> {
    if host::sandboxed() {
        return host::try_ask(Ask::Systemctl(user, args.iter().map(|a| a.to_string()).collect()));
    }
    let mut c = Command::new("systemctl");
    if user {
        c.arg("--user");
    }
    run(c.args(args))
}

/// Opens the main window as an application of its own, so that it outlives whoever asked for it.
pub fn open_window(activation_token: Option<String>) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // What /proc says after an update replaced the file.
    let exe = exe.to_string_lossy().trim_end_matches(" (deleted)").to_string();
    let now = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_millis());
    let mut c = Command::new("systemd-run");
    c.args(["--user", "--quiet", "--collect"]).arg(format!("--unit=app-{}@{now}.service", crate::APP_ID));
    if let Some(t) = activation_token {
        c.arg(format!("--setenv=XDG_ACTIVATION_TOKEN={t}"));
    }
    c.arg("--");
    run(if host::flatpak() { c.args(["flatpak", "run", crate::APP_ID]) } else { c.arg(exe) })
}

fn cg(path: &str, file: &str) -> Option<String> {
    read(format!("/sys/fs/cgroup{path}/{file}"))
}

#[derive(Debug, Default, PartialEq, Clone, Copy, Serialize, Deserialize)]
pub struct Limits {
    /// Percent of one core.
    pub cpu: Option<u32>,
    pub mem: Option<u64>,
}

fn parse_cpu_max(s: &str) -> Option<u32> {
    let (q, p) = s.split_once(' ')?;
    Some((q.parse::<f64>().ok()? / p.trim().parse::<f64>().ok()? * 100.0).round() as u32)
}

pub fn limits(cgroup: &str) -> Limits {
    if host::sandboxed() {
        return host::ask(Ask::Limits(cgroup.into())).unwrap_or_default();
    }
    Limits {
        cpu: cg(cgroup, "cpu.max").and_then(|s| parse_cpu_max(&s)),
        mem: cg(cgroup, "memory.high").and_then(|s| s.parse().ok()),
    }
}

pub fn frozen(cgroup: &str) -> bool {
    if host::sandboxed() {
        return host::ask(Ask::Frozen(cgroup.into())).unwrap_or(false);
    }
    cg(cgroup, "cgroup.freeze").as_deref() == Some("1")
}

/// `--runtime`, so nothing survives a logout. MemoryHigh slows an app down and swaps it out
/// instead of killing it the way MemoryMax would.
pub fn set_limits(units: &[String], l: Limits) -> Result<(), String> {
    if host::sandboxed() {
        return host::try_ask(Ask::SetLimits(units.to_vec(), l));
    }
    let cpu = l.cpu.map_or("CPUQuota=".into(), |c| format!("CPUQuota={c}%"));
    let mem = l.mem.map_or("MemoryHigh=infinity".into(), |m| format!("MemoryHigh={m}"));
    for u in units {
        systemctl(true, &["set-property", "--runtime", "--", u, &cpu, &mem])?;
    }
    Ok(())
}

/// Stopping any of these takes the desktop session, or this app, down with it.
pub fn is_critical(name: &str, pid: u32) -> bool {
    const NAMES: &[&str] = &[
        "systemd", "gnome-shell", "gnome-session", "gnome-session-b", "gnome-session-binary", "dbus-daemon",
        "dbus-broker", "dbus-broker-launch", "Xwayland", "Xorg", "gdm3", "gdm", "gdm-session-worker",
        "gdm-wayland-session", "systemd-logind", "init",
    ];
    // Process numbers are different ones inside the sandbox.
    pid == 1 || (!host::sandboxed() && pid == std::process::id()) || NAMES.contains(&name)
}

/// PIDs of processes listening on a TCP port. Only our own processes reveal their sockets.
pub fn listeners(port: u16) -> Vec<u32> {
    if host::sandboxed() {
        return host::ask(Ask::Listeners(port)).unwrap_or_default();
    }
    let mut inodes = Vec::new();
    for f in ["/proc/net/tcp", "/proc/net/tcp6"] {
        inodes.extend(read(f).unwrap_or_default().lines().skip(1).filter_map(|l| {
            let (p, inode) = parse_listener(l)?;
            (p == port).then(|| format!("socket:[{inode}]"))
        }));
    }
    if inodes.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let mut fds = std::fs::read_dir(e.path().join("fd")).into_iter().flatten().flatten();
        if fds.any(|f| std::fs::read_link(f.path()).is_ok_and(|l| inodes.iter().any(|i| l.as_os_str() == i.as_str())))
        {
            out.push(pid);
        }
    }
    out
}

fn parse_listener(l: &str) -> Option<(u16, u64)> {
    let f: Vec<&str> = l.split_ascii_whitespace().collect();
    if *f.get(3)? != "0A" {
        return None;
    }
    Some((u16::from_str_radix(f[1].rsplit(':').next()?, 16).ok()?, f.get(9)?.parse().ok()?))
}

/// Open regular files and listening ports of one process.
pub fn open_files(pid: u32) -> Option<(Vec<String>, Vec<u16>)> {
    if host::sandboxed() {
        return host::ask(Ask::OpenFiles(pid)).flatten();
    }
    let ports: std::collections::HashMap<u64, u16> = ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .flat_map(|f| read(f).unwrap_or_default().lines().filter_map(parse_listener).collect::<Vec<_>>())
        .map(|(p, i)| (i, p))
        .collect();
    let (mut files, mut listen) = (Vec::new(), Vec::new());
    for f in std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?.flatten() {
        let Ok(l) = std::fs::read_link(f.path()) else { continue };
        let l = l.to_string_lossy().into_owned();
        if let Some(i) = l.strip_prefix("socket:[").and_then(|s| s.trim_end_matches(']').parse().ok()) {
            listen.extend(ports.get(&i));
        } else if l.starts_with('/') && !["/dev/", "/proc/", "/sys/", "/memfd:"].iter().any(|p| l.starts_with(p)) {
            files.push(l);
        }
    }
    files.sort();
    files.dedup();
    listen.sort();
    listen.dedup();
    Some((files, listen))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_signals_a_recycled_pid() {
        let mut c = Command::new("sleep").arg("30").spawn().unwrap();
        let start = proc::start_time(c.id()).unwrap();
        assert_eq!(signal((c.id(), start + 1), libc::SIGKILL), Outcome::Gone);
        assert!(alive((c.id(), start)));
        assert_eq!(signal((c.id(), start), libc::SIGKILL), Outcome::Done);
        c.wait().unwrap();
        assert_eq!(signal((c.id(), start), libc::SIGKILL), Outcome::Gone);
        assert!(!alive((c.id(), start)));
    }

    #[test]
    fn foreign_process_is_denied() {
        // SAFETY: getuid cannot fail.
        if unsafe { libc::getuid() } != 0 {
            assert_eq!(signal((1, proc::start_time(1).unwrap()), 0), Outcome::Denied);
        }
    }

    #[test]
    fn finds_listener() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert_eq!(listeners(port), vec![std::process::id()]);
        assert!(open_files(std::process::id()).unwrap().1.contains(&port));
    }

    #[test]
    fn lowers_priority() {
        let mut c = Command::new("sleep").arg("30").spawn().unwrap();
        let start = proc::start_time(c.id()).unwrap();
        renice(&[(c.id(), start)], 7).unwrap();
        let s = proc::parse_stat(&read(format!("/proc/{}/stat", c.id())).unwrap()).unwrap();
        c.kill().unwrap();
        c.wait().unwrap();
        assert_eq!(s.nice, 7);
    }

    #[test]
    fn cpu_max() {
        assert_eq!(parse_cpu_max("50000 100000"), Some(50));
        assert_eq!(parse_cpu_max("max 100000"), None);
    }
}
