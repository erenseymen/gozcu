//! Everything that reads the kernel. No GTK here: this runs on its own thread.
pub mod gpu;
pub mod proc;
pub mod sys;

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    /// Seconds since boot, sleep included: the chart time axis, and the same in every process.
    pub t: f64,
    /// Seconds awake since the previous sample.
    pub dt: f64,
    pub procs: Vec<proc::Proc>,
    /// The busiest programs, only from `Collector::system`.
    pub top: Vec<(String, f32)>,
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

/// How many of the busiest programs to name.
pub const TOP: usize = 3;

/// Reads processes only as far as the names of the busiest and the load of the GPUs require.
struct Light {
    procs: proc::TopReader,
    gpu: gpu::GpuReader,
    top: Vec<(String, f32)>,
    last: Option<Instant>,
}

pub struct Collector {
    last: Option<Instant>,
    /// None when only totals are wanted; reading every process is most of the work.
    procs: Option<(proc::ProcReader, gpu::GpuReader)>,
    light: Option<Light>,
    round: u64,
    sys: sys::SysReader,
}

/// The clock behind `Snapshot::t`.
pub fn since_boot() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: the pointer refers to a live local.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

/// Unix time of a process start, which the kernel gives in clock ticks since boot.
pub fn wall_clock(ticks: u64) -> f64 {
    // SAFETY: sysconf has no preconditions.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    let now = std::time::UNIX_EPOCH.elapsed().map_or(0.0, |d| d.as_secs_f64());
    now - since_boot() + ticks as f64 / hz
}

impl Collector {
    /// Without `nvml`, NVIDIA cards are left out entirely.
    pub fn new(nvml: bool) -> Self {
        Self {
            last: None,
            procs: Some((proc::ProcReader::new(), gpu::GpuReader::new(nvml))),
            light: None,
            round: 0,
            sys: sys::SysReader::new(),
        }
    }

    /// Totals, the names of the busiest programs, and GPUs in every other sample.
    pub fn system() -> Self {
        let mut gpu = gpu::GpuReader::new(true);
        gpu.idle_every = 2;
        let light = Light { procs: proc::TopReader::new(), gpu, top: vec![], last: None };
        Self { last: None, procs: None, light: Some(light), round: 0, sys: sys::SysReader::new() }
    }

    pub fn sample(&mut self) -> Snapshot {
        let now = Instant::now();
        let dt = self.last.map_or(0.0, |l| (now - l).as_secs_f64());
        self.last = Some(now);
        let mut s = Snapshot { t: since_boot(), dt, ..Default::default() };
        self.sys.read(dt, &mut s);
        if let Some((procs, gpu)) = &mut self.procs {
            s.procs = procs.read(dt, s.cpu.cores.len().max(1));
            s.gpus = gpu.read(dt, &mut s.procs);
        }
        if let Some(l) = &mut self.light {
            // Every other time: cheaper, and names that change each second cannot be read.
            if self.round < 2 || self.round % 2 == 0 {
                l.top = l.procs.read(s.cpu.cores.len(), TOP);
                let dt = l.last.replace(now).map_or(0.0, |l| (now - l).as_secs_f64());
                s.gpus = l.gpu.read(dt, &mut l.procs.programs());
            }
            s.top = l.top.clone();
        }
        self.round += 1;
        s
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub enum Cmd {
    Interval(Duration),
    Now,
}

/// Everything the window shows, from wherever it can be read.
pub fn run_for_window(rx: Receiver<Cmd>, tx: async_channel::Sender<Box<Snapshot>>, every: Duration) {
    if crate::host::sandboxed() {
        crate::host::collect_outside(rx, tx, every);
    } else {
        run(Collector::new(true), rx, tx, every);
    }
}

/// Samples until either side hangs up.
pub fn run(mut c: Collector, rx: Receiver<Cmd>, tx: async_channel::Sender<Box<Snapshot>>, mut every: Duration) {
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
