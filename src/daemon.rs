//! `gozcu --daemon`: records without a window, so that the past is there when one opens.
//! Whoever connects to the socket is sent the whole history once; there is no live protocol.
use crate::collect::Collector;
use crate::host;
use crate::model::{self, History, Resolver};
use gtk::{gio, glib};
use std::cell::Cell;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(10);

fn socket() -> PathBuf {
    glib::user_runtime_dir().join(if host::flatpak() { "gozcu-flatpak.sock" } else { "gozcu.sock" })
}

/// What the daemon has recorded, if one is running. Blocks: call from a worker thread.
pub fn fetch() -> Option<Vec<u8>> {
    if host::sandboxed() {
        return host::ask(host::Ask::History).flatten();
    }
    fetch_from(&socket())
}

fn fetch_from(path: &Path) -> Option<Vec<u8>> {
    let mut s = UnixStream::connect(path).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    let mut b = Vec::new();
    s.read_to_end(&mut b).ok()?;
    Some(b)
}

fn bind(path: &Path) -> std::io::Result<UnixListener> {
    if UnixStream::connect(path).is_ok() {
        return Err(std::io::Error::new(ErrorKind::AddrInUse, "already running"));
    }
    // Left behind by a daemon that was killed.
    let _ = std::fs::remove_file(path);
    let l = UnixListener::bind(path)?;
    l.set_nonblocking(true)?;
    Ok(l)
}

fn serve(l: &UnixListener, h: &History) {
    while let Ok((mut c, _)) = l.accept() {
        // A client that does not read must not stop the recording.
        let _ = c.set_write_timeout(Some(Duration::from_secs(1)));
        let _ = c.write_all(&h.to_bytes());
    }
}

/// Sleeps until `until` or until somebody connects.
fn wait(l: &UnixListener, until: Instant) {
    let ms = until.saturating_duration_since(Instant::now()).as_millis() as i32 + 1;
    let mut p = libc::pollfd { fd: l.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one live pollfd, and the count says so.
    unsafe { libc::poll(&mut p, 1, ms) };
}

pub fn run() -> glib::ExitCode {
    let path = socket();
    let l = match bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("gozcu: cannot listen on {}: {e}", path.display());
            return glib::ExitCode::FAILURE;
        }
    };
    let mut resolver = Resolver::new();
    let stale = Rc::new(Cell::new(false));
    let monitor = gio::AppInfoMonitor::get();
    let s = stale.clone();
    monitor.connect_changed(move |_| s.set(true));

    // An open NVML handle can keep a laptop GPU powered around the clock, so go without.
    let mut c = Collector::new(false);
    let mut hist = History::default();
    // Rates need two readings.
    c.sample();
    let mut next = Instant::now() + EVERY;
    loop {
        wait(&l, next);
        serve(&l, &hist);
        if Instant::now() < next {
            continue;
        }
        next = Instant::now() + EVERY;
        // Delivers the monitor's signal; nothing else uses the main context.
        while glib::MainContext::default().iteration(false) {}
        if stale.take() {
            resolver = Resolver::new();
        }
        let s = c.sample();
        hist.record(&s, &model::groups(&s, &resolver));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hands_over_the_history_and_replaces_a_dead_socket() {
        let path = std::env::temp_dir().join(format!("gozcu-test-{}.sock", std::process::id()));
        assert!(fetch_from(&path).is_none());
        drop(bind(&path).unwrap());
        assert!(fetch_from(&path).is_none());
        let l = bind(&path).unwrap();

        let mut c = Collector::new(false);
        c.sample();
        let mut h = History::default();
        let s = c.sample();
        h.record(&s, &model::groups(&s, &Resolver::new()));
        let p = path.clone();
        let client = std::thread::spawn(move || fetch_from(&p));
        wait(&l, Instant::now() + Duration::from_secs(5));
        serve(&l, &h);
        let got = History::from_bytes(client.join().unwrap().unwrap()).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(got.now, s.t);
        assert_eq!(got.series("cpu"), h.series("cpu"));
        assert_eq!(got.moments[0].mem, h.moments[0].mem);
    }
}
