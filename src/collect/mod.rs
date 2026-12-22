//! Everything that reads the kernel. No GTK here: this runs on its own thread.
pub mod gpu;
pub mod proc;
pub mod sys;

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

#[derive(Default, Clone)]
pub struct Snapshot {
    /// Seconds since boot, sleep included: the chart time axis, and the same in every process.
    pub t: f64,
    /// Seconds awake since the previous sample.
    pub dt: f64,
    pub procs: Vec<proc::Proc>,
    pub cpu: sys::Cpu,
    pub mem: sys::Mem,
    pub psi: sys::Psi,
    pub disks: Vec<sys::Disk>,
    pub mounts: Vec<sys::Mount>,
    pub nets: Vec<sys::Net>,
    pub sensors: Vec<sys::Sensor>,
    pub batteries: Vec<sys::Battery>,
    pub gpus: Vec<gpu::Gpu>,
    pub uptime: f64,
}

pub struct Collector {
    last: Option<Instant>,
    procs: proc::ProcReader,
    sys: sys::SysReader,
    gpu: gpu::GpuReader,
}

fn since_boot() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: the pointer refers to a live local.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

impl Collector {
    /// Without `nvml`, NVIDIA cards are left out entirely.
    pub fn new(nvml: bool) -> Self {
        Self {
            last: None,
            procs: proc::ProcReader::new(),
            sys: sys::SysReader::new(),
            gpu: gpu::GpuReader::new(nvml),
        }
    }

    pub fn sample(&mut self) -> Snapshot {
        let now = Instant::now();
        let dt = self.last.map_or(0.0, |l| (now - l).as_secs_f64());
        self.last = Some(now);
        let mut s = Snapshot { t: since_boot(), dt, ..Default::default() };
        self.sys.read(dt, &mut s);
        s.procs = self.procs.read(dt, s.cpu.cores.len().max(1));
        s.gpus = self.gpu.read(dt, &mut s.procs);
        s
    }
}

pub enum Cmd {
    Interval(Duration),
    Now,
}

/// Samples until either side hangs up.
pub fn run(rx: Receiver<Cmd>, tx: async_channel::Sender<Box<Snapshot>>, mut every: Duration) {
    let mut c = Collector::new(true);
    // Rates need two readings; take the first one immediately and throw it away.
    c.sample();
    let mut wait = Duration::from_millis(250);
    loop {
        match rx.recv_timeout(wait) {
            Ok(Cmd::Interval(d)) => {
                every = d;
                wait = wait.min(d);
                continue;
            }
            Ok(Cmd::Now) => {
                wait = Duration::from_millis(150);
                continue;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let started = Instant::now();
        // If the UI is behind, drop this sample instead of queueing stale ones.
        let snap = Box::new(c.sample());
        if let Err(async_channel::TrySendError::Closed(_)) = tx.try_send(snap) {
            return;
        }
        wait = every.saturating_sub(started.elapsed()).max(Duration::from_millis(50));
    }
}

pub(crate) fn read(path: impl AsRef<std::path::Path>) -> Option<String> {
    std::fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).trim_end().to_string())
}

pub(crate) fn read_num(path: impl AsRef<std::path::Path>) -> Option<f64> {
    read(path)?.trim().parse().ok()
}
