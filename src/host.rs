//! Reaching the computer from inside Flatpak, where other processes cannot be seen or signalled.
//! The window stays in the sandbox and starts this same program outside of it (`data/gozcu-host`):
//! once to collect data (`--collect`) and once to carry out what it is asked to (`--serve`).
//! Both speak length-prefixed postcard over their standard input and output.
use crate::actions::{self, Limits, Target};
use crate::apps;
use crate::collect::{self, Cmd, Collector, Snapshot};
use crate::guard::{self, Rules};
use crate::service::{self, Service};
use crate::{APP_ID, daemon};
use gtk::glib;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::HashMap;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

/// Set by `gozcu-host` to the app's own folder, `~/.var/app/<id>`.
const DIR: &str = "GOZCU_DIR";

pub fn sandboxed() -> bool {
    static IN: LazyLock<bool> = LazyLock::new(|| std::path::Path::new("/.flatpak-info").exists());
    *IN
}

fn own_dir() -> Option<PathBuf> {
    std::env::var_os(DIR).filter(|d| !d.is_empty()).map(PathBuf::from)
}

/// Installed as a Flatpak, on whichever side of the sandbox we are.
pub fn flatpak() -> bool {
    sandboxed() || own_dir().is_some()
}

/// The same folder on both sides of the sandbox.
pub fn config_dir() -> PathBuf {
    own_dir().map_or_else(glib::user_config_dir, |d| d.join("config")).join("gozcu")
}

pub fn data_dir() -> PathBuf {
    own_dir().map_or_else(glib::user_data_dir, |d| d.join("data")).join("gozcu")
}

/// Where this installation is, as seen from outside.
fn app_path() -> Option<String> {
    let info = std::fs::read_to_string("/.flatpak-info").ok()?;
    info.lines().find_map(|l| l.strip_prefix("app-path=")).map(String::from)
}

fn outside(args: &[&str]) -> Command {
    let mut c = Command::new("flatpak-spawn");
    c.args(["--host", "--watch-bus", "--directory=/"]);
    c.arg(format!("{}/libexec/gozcu-host", app_path().unwrap_or_default())).args(args);
    c
}

/// `flatpak run … --guard` and the like only make sense outside.
pub fn leave_sandbox(arg: &str) -> glib::ExitCode {
    eprintln!("gozcu: {}", outside(&[arg]).exec());
    glib::ExitCode::FAILURE
}

fn send(w: &mut impl Write, v: &impl Serialize) -> Result<()> {
    let b = postcard::to_stdvec(v).map_err(Error::other)?;
    // In one piece, so that the reader wakes up only once.
    let mut all = (b.len() as u32).to_le_bytes().to_vec();
    all.extend(b);
    w.write_all(&all)?;
    w.flush()
}

fn receive<T: DeserializeOwned>(r: &mut impl Read) -> Result<T> {
    let mut n = [0; 4];
    r.read_exact(&mut n)?;
    let n = u32::from_le_bytes(n) as u64;
    let mut b = Vec::new();
    r.take(n).read_to_end(&mut b)?;
    if b.len() as u64 != n {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    postcard::from_bytes(&b).map_err(Error::other)
}

fn start(args: &[&str]) -> Result<Child> {
    outside(args).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()
}

#[derive(Serialize, Deserialize, Debug)]
pub enum Ask {
    Signal(Target, i32),
    Alive(Target),
    SignalAsAdmin(Vec<Target>, i32),
    Renice(Vec<Target>, i32),
    Systemctl(bool, Vec<String>),
    Limits(String),
    Frozen(String),
    SetLimits(Vec<String>, Limits),
    Listeners(u16),
    OpenFiles(u32),
    Service(Service, bool),
    ServiceOn(Service),
    History,
    Next(Rules),
    Closed,
    Apps,
}

fn answer(a: Ask) -> postcard::Result<Vec<u8>> {
    use postcard::to_stdvec as to;
    match a {
        Ask::Signal(t, sig) => to(&actions::signal(t, sig)),
        Ask::Alive(t) => to(&actions::alive(t)),
        Ask::SignalAsAdmin(ts, sig) => to(&actions::signal_as_admin(&ts, sig)),
        Ask::Renice(ts, n) => to(&actions::renice(&ts, n)),
        Ask::Systemctl(user, args) => to(&actions::systemctl(user, &args.iter().map(|a| a.as_str()).collect::<Vec<_>>())),
        Ask::Limits(c) => to(&actions::limits(&c)),
        Ask::Frozen(c) => to(&actions::frozen(&c)),
        Ask::SetLimits(units, l) => to(&actions::set_limits(&units, l)),
        Ask::Listeners(p) => to(&actions::listeners(p)),
        Ask::OpenFiles(p) => to(&actions::open_files(p)),
        Ask::Service(s, on) => to(&s.switch(on)),
        Ask::ServiceOn(s) => to(&s.is_on()),
        Ask::History => to(&daemon::fetch()),
        Ask::Next(r) => to(&guard::next(&r)),
        Ask::Closed => to(&guard::closed()),
        Ask::Apps => to(&apps::installed()),
    }
}

type Waiting = Arc<Mutex<Option<HashMap<u64, Sender<Vec<u8>>>>>>;

struct Server {
    input: ChildStdin,
    /// None once the other side has hung up.
    waiting: Waiting,
    last: u64,
}

impl Server {
    fn start() -> Result<Self> {
        let mut child = start(&["--serve"])?;
        let (Some(input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(ErrorKind::BrokenPipe.into());
        };
        let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
        let w = waiting.clone();
        std::thread::spawn(move || {
            while let Ok((id, bytes)) = receive::<(u64, Vec<u8>)>(&mut output) {
                let to = w.lock().unwrap().as_mut().and_then(|w| w.remove(&id));
                if let Some(to) = to {
                    let _ = to.send(bytes);
                }
            }
            // Dropping the senders wakes up whoever still waits.
            w.lock().unwrap().take();
            let _ = child.wait();
        });
        Ok(Server { input, waiting, last: 0 })
    }

    fn ask(&mut self, a: &Ask) -> Result<Receiver<Vec<u8>>> {
        let (tx, rx) = channel();
        self.last += 1;
        self.waiting.lock().unwrap().as_mut().ok_or(ErrorKind::BrokenPipe)?.insert(self.last, tx);
        send(&mut self.input, &(self.last, a))?;
        Ok(rx)
    }
}

/// None if the other side cannot be reached. Blocks for as long as the request takes.
pub fn ask<T: DeserializeOwned>(a: Ask) -> Option<T> {
    static SERVER: Mutex<Option<Server>> = Mutex::new(None);
    let sent = {
        let mut s = SERVER.lock().unwrap();
        // Once more in case it had been killed; nothing was carried out then.
        (0..2).find_map(|_| {
            if s.is_none() {
                *s = Server::start().map_err(|e| eprintln!("gozcu: cannot leave the sandbox: {e}")).ok();
            }
            let r = s.as_mut()?.ask(&a);
            if r.is_err() {
                *s = None;
            }
            r.ok()
        })
    };
    postcard::from_bytes(&sent?.recv().ok()?).ok()
}

/// The answer to requests that can fail for ordinary reasons as well.
pub fn try_ask(a: Ask) -> std::result::Result<(), String> {
    ask(a).unwrap_or_else(|| Err("no connection to the system outside Flatpak".into()))
}

pub fn serve() -> glib::ExitCode {
    std::thread::spawn(service::refresh);
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let mut input = std::io::stdin().lock();
    while let Ok((id, a)) = receive::<(u64, Ask)>(&mut input) {
        // Some of them wait for a password.
        let out = out.clone();
        std::thread::spawn(move || {
            if let Ok(b) = answer(a) {
                let _ = send(&mut *out.lock().unwrap(), &(id, b));
            }
        });
    }
    glib::ExitCode::SUCCESS
}

/// Like `collect::run`, with the collecting done outside. Ends when either side hangs up.
pub fn collect_outside(rx: Receiver<Cmd>, tx: async_channel::Sender<Box<Snapshot>>, every: Duration) {
    let mut child = match start(&["--collect"]) {
        Ok(c) => c,
        Err(e) => return eprintln!("gozcu: cannot leave the sandbox: {e}"),
    };
    let (Some(mut input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else { return };
    std::thread::spawn(move || {
        let _ = send(&mut input, &Cmd::Interval(every));
        while let Ok(c) = rx.recv() {
            if send(&mut input, &c).is_err() {
                return;
            }
        }
    });
    while let Ok(s) = receive::<Box<Snapshot>>(&mut output) {
        if let Err(async_channel::TrySendError::Closed(_)) = tx.try_send(s) {
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn collect() -> glib::ExitCode {
    let (cmd, cmd_rx) = channel();
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        while let Ok(c) = receive(&mut std::io::stdin().lock()) {
            let _ = cmd.send(c);
        }
        // The window is gone, perhaps in the middle of a pause between two samples.
        std::process::exit(0);
    });
    std::thread::spawn(move || collect::run(Collector::new(true), cmd_rx, tx, Duration::from_secs(2)));
    let mut out = std::io::stdout().lock();
    while let Ok(s) = rx.recv_blocking() {
        if send(&mut out, &s).is_err() {
            break;
        }
    }
    glib::ExitCode::SUCCESS
}

/// The kernel would otherwise show the name of the loader that `gozcu-host` starts.
pub fn set_process_name() {
    // SAFETY: the string is NUL-terminated and lives forever.
    unsafe { libc::prctl(libc::PR_SET_NAME, c"gozcu".as_ptr()) };
}

/// The process belongs to this window.
pub fn is_me(p: &collect::proc::Proc) -> bool {
    if sandboxed() { p.cgroup.contains(&format!("app-flatpak-{APP_ID}-")) } else { p.pid == std::process::id() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{actions::Outcome, apps::Installed, guard::Program};

    #[test]
    fn a_snapshot_survives_the_trip() {
        let mut c = Collector::new(false);
        c.sample();
        let s = c.sample();
        let mut b = Vec::new();
        send(&mut b, &s).unwrap();
        send(&mut b, &Cmd::Now).unwrap();
        let mut r = b.as_slice();
        let got: Snapshot = receive(&mut r).unwrap();
        assert_eq!((got.t, got.procs.len(), got.mem.total), (s.t, s.procs.len(), s.mem.total));
        assert!(got.procs.iter().zip(&s.procs).all(|(a, b)| (a.pid, &a.name, &a.cgroup) == (b.pid, &b.name, &b.cgroup)));
        assert!(matches!(receive(&mut r), Ok(Cmd::Now)));
        assert!(receive::<Cmd>(&mut r).is_err());
        assert!(receive::<Snapshot>(&mut &b[..b.len() / 2]).is_err());
    }

    #[test]
    fn answers_with_what_the_caller_expects() {
        let get = |a| answer(a).unwrap();
        assert_eq!(postcard::from_bytes(&get(Ask::Signal((std::process::id(), 1), 0))), Ok(Outcome::Gone));
        assert_eq!(postcard::from_bytes(&get(Ask::Limits("/none".into()))), Ok(Limits::default()));
        assert!(postcard::from_bytes::<Vec<Installed>>(&get(Ask::Apps)).is_ok());
        assert!(postcard::from_bytes::<Option<Program>>(&get(Ask::Next(Rules { mem: 1, swap: 1, first: vec![], never: vec![] }))).is_ok());
    }
}
