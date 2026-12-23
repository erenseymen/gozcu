//! NVIDIA through NVML (loaded at run time), AMD through sysfs, and per-process
//! numbers for every open driver through the standard DRM fdinfo files.
use super::{proc::Proc, read, read_num};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::path::PathBuf;

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Gpu {
    pub pci: String,
    pub name: String,
    pub vendor: String,
    /// Part of the processor rather than a card of its own.
    pub integrated: bool,
    /// Powered down by runtime PM. Reading it would wake it up, so we do not.
    pub asleep: bool,
    pub usage: f32,
    pub video: Option<f32>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    pub temp: Option<f32>,
    pub watts: Option<f32>,
    pub mhz: Option<f32>,
}

struct Card {
    pci: String,
    vendor: &'static str,
    name: String,
    integrated: bool,
    dev: PathBuf,
    drm: PathBuf,
    hwmon: Option<PathBuf>,
}

#[derive(Default)]
struct Client {
    pdev: String,
    id: String,
    /// Busy nanoseconds per engine, already divided by the engine count.
    engines: HashMap<String, u64>,
    mem: u64,
}

fn parse_fdinfo(s: &str) -> Option<Client> {
    let mut c = Client::default();
    let mut caps: HashMap<String, u64> = HashMap::new();
    let (mut resident, mut total) = (0, 0);
    for l in s.lines() {
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        let num = || v.split(' ').next().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
        let bytes = || num() * if v.ends_with("KiB") { 1024 } else if v.ends_with("MiB") { 1 << 20 } else { 1 };
        if k == "drm-pdev" {
            c.pdev = v.to_string();
        } else if k == "drm-client-id" {
            c.id = v.to_string();
        } else if let Some(e) = k.strip_prefix("drm-engine-capacity-") {
            caps.insert(e.to_string(), num());
        } else if let Some(e) = k.strip_prefix("drm-engine-") {
            c.engines.insert(e.to_string(), num());
        } else if k.starts_with("drm-resident-") {
            resident += bytes();
        } else if k.starts_with("drm-memory-") {
            total += bytes();
        }
    }
    for (e, n) in caps {
        if let (Some(v), true) = (c.engines.get_mut(&e), n > 1) {
            *v /= n;
        }
    }
    c.mem = if resident > 0 { resident } else { total };
    (!c.id.is_empty()).then_some(c)
}

pub struct GpuReader {
    cards: Vec<Card>,
    nvml: Option<Nvml>,
    nvml_failed: bool,
    nv_last: HashMap<String, (Gpu, Vec<(u32, f32, u64)>)>,
    nv_idle: u32,
    /// An idle NVIDIA GPU that programs hold open is read once in this many rounds.
    pub idle_every: u64,
    round: u64,
    /// fdinfo files known to belong to a DRM device, per (pid, start).
    fds: HashMap<(u32, u64), Vec<String>>,
    busy: HashMap<(String, String, String), u64>,
}

fn pci_name(vendor: &str, device: &str) -> Option<String> {
    let ids = ["/usr/share/misc/pci.ids", "/usr/share/hwdata/pci.ids"].iter().find_map(read)?;
    let mut lines = ids.lines().skip_while(|l| !l.starts_with(vendor)).skip(1);
    let l = lines.by_ref().take_while(|l| l.starts_with('\t') || l.starts_with('#')).find(|l| {
        l.strip_prefix('\t').is_some_and(|l| l.starts_with(device))
    })?;
    let n = l.trim().split_once("  ")?.1;
    // "TU106M [GeForce RTX 2060 Mobile]" -> the marketing name
    Some(match (n.find('['), n.rfind(']')) {
        (Some(a), Some(b)) if a < b => n[a + 1..b].to_string(),
        _ => n.to_string(),
    })
}

/// Processors have their GPU on bus 0, except for newer AMD ones. Those are told apart by the load of
/// dedicated video memory, which amdgpu reports only for cards that have it.
fn is_integrated(vendor: &str, pci: &str, has: impl Fn(&str) -> bool) -> bool {
    match vendor {
        "NVIDIA" => false,
        "AMD" if has("gpu_busy_percent") => !has("mem_busy_percent"),
        _ => pci.split(':').nth(1) == Some("00"),
    }
}

/// An NVIDIA card's share of each process: PID, percent, bytes.
fn credit(card: usize, per: &[(u32, f32, u64)], procs: &mut [Proc]) {
    let idx: HashMap<u32, usize> = procs.iter().enumerate().map(|(i, p)| (p.pid, i)).collect();
    for (pid, util, mem) in per {
        if let Some(p) = idx.get(pid).map(|i| &mut procs[*i]) {
            p.gpu = p.gpu.max(*util);
            p.vram += mem;
            p.gpus.retain(|g| g.0 != card);
            p.gpus.push((card, *util, *mem));
        }
    }
}

fn find_cards() -> Vec<Card> {
    let mut out = Vec::new();
    for e in std::fs::read_dir("/sys/class/drm").into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if !n.strip_prefix("card").is_some_and(|r| r.chars().all(|c| c.is_ascii_digit())) {
            continue;
        }
        let Ok(dev) = e.path().join("device").canonicalize() else { continue };
        let id = |k: &str| read(dev.join(k)).unwrap_or_default().trim_start_matches("0x").to_string();
        let (v, d) = (id("vendor"), id("device"));
        let vendor = match v.as_str() {
            "8086" => "Intel",
            "1002" => "AMD",
            "10de" => "NVIDIA",
            _ => continue,
        };
        let pci = dev.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        out.push(Card {
            integrated: is_integrated(vendor, &pci, |f| dev.join(f).exists()),
            pci,
            vendor,
            name: format!("{vendor} {}", pci_name(&v, &d).unwrap_or_else(|| "GPU".into())),
            hwmon: std::fs::read_dir(dev.join("hwmon")).ok().and_then(|mut h| Some(h.next()?.ok()?.path())),
            dev,
            drm: e.path(),
        });
    }
    // The boot display (usually the integrated GPU) first; keep the order stable between runs.
    out.sort_by(|a, b| a.pci.cmp(&b.pci));
    out
}

impl GpuReader {
    pub fn new(nvml: bool) -> Self {
        let mut cards = find_cards();
        cards.retain(|c| nvml || c.vendor != "NVIDIA");
        Self {
            cards,
            nvml: None,
            nvml_failed: false,
            nv_last: HashMap::new(),
            nv_idle: 0,
            idle_every: 5,
            round: 0,
            fds: HashMap::new(),
            busy: HashMap::new(),
        }
    }

    pub fn read(&mut self, dt: f64, procs: &mut [Proc]) -> Vec<Gpu> {
        if self.cards.is_empty() {
            return Vec::new();
        }
        let by_card = self.fdinfo(dt, procs);
        let round = self.round;
        self.round += 1;
        let mut out = Vec::new();
        for i in 0..self.cards.len() {
            let c = &self.cards[i];
            let mut g = Gpu {
                pci: c.pci.clone(),
                name: c.name.clone(),
                vendor: c.vendor.into(),
                integrated: c.integrated,
                ..Default::default()
            };
            g.asleep = read(c.dev.join("power/runtime_status")).as_deref() == Some("suspended");
            if g.asleep {
                out.push(g);
                continue;
            }
            if c.vendor == "NVIDIA" {
                // An idle laptop GPU can only power down if nobody keeps asking how it is doing.
                if self.nv_idle > 15 {
                    let last = self.nv_last.get(&c.pci);
                    // With a client attached it stays powered anyway; just save our own time.
                    let every = if last.is_some_and(|l| l.1.is_empty()) { 30 } else { self.idle_every };
                    if let (Some((last, per)), true) = (last, round % every != 0) {
                        credit(i, per, procs);
                        out.push(last.clone());
                        continue;
                    }
                }
                if self.nvml.is_none() && !self.nvml_failed {
                    self.nvml = Nvml::open();
                    self.nvml_failed = self.nvml.is_none();
                }
                let pci = c.pci.clone();
                if let Some((n, per)) = self.nvml.as_mut().and_then(|n| n.read(&pci, &g)) {
                    self.nv_idle = if n.usage < 1.0 && per.iter().all(|p| p.1 == 0.0) { self.nv_idle + 1 } else { 0 };
                    credit(i, &per, procs);
                    g = n.clone();
                    if self.nv_idle > 15 && per.is_empty() {
                        // We are the only one left; an open handle would keep it powered.
                        self.nvml = None;
                    }
                    self.nv_last.insert(pci, (n, per));
                }
            } else {
                let eng = by_card.get(&c.pci);
                let max = |f: &dyn Fn(&str) -> bool| {
                    eng.map_or(0.0, |e| e.iter().filter(|(k, _)| f(k)).map(|(_, v)| *v).fold(0.0, f32::max))
                };
                let is_video = |k: &str| ["video", "dec", "enc", "vcn", "jpeg"].iter().any(|v| k.starts_with(v));
                g.usage = read_num(c.dev.join("gpu_busy_percent"))
                    .map(|v| v as f32)
                    .unwrap_or_else(|| max(&|k| !is_video(k)))
                    .min(100.0);
                g.video = Some(max(&is_video).min(100.0));
                g.vram_used = read_num(c.dev.join("mem_info_vram_used")).map(|v| v as u64);
                g.vram_total = read_num(c.dev.join("mem_info_vram_total")).map(|v| v as u64);
                g.mhz = read_num(c.drm.join("gt_act_freq_mhz")).map(|v| v as f32);
                if let Some(h) = &c.hwmon {
                    g.temp = read_num(h.join("temp1_input")).map(|v| v as f32 / 1000.0);
                    g.watts = read_num(h.join("power1_average"))
                        .or_else(|| read_num(h.join("power1_input")))
                        .map(|v| v as f32 / 1e6);
                    g.mhz = g.mhz.or_else(|| read_num(h.join("freq1_input")).map(|v| v as f32 / 1e6));
                }
            }
            out.push(g);
        }
        out
    }

    /// Fills per-process usage and returns the summed engine load per card.
    fn fdinfo(&mut self, dt: f64, procs: &mut [Proc]) -> HashMap<String, HashMap<String, f32>> {
        let mut cards: HashMap<String, HashMap<String, f32>> = HashMap::new();
        // Walking every descriptor is the expensive part, so rediscover in slices of one fifth.
        for p in procs.iter().filter(|p| !p.kernel) {
            let key = (p.pid, p.start);
            if self.fds.contains_key(&key) && (self.round + p.pid as u64) % 5 != 0 {
                continue;
            }
            let mut found = Vec::new();
            for e in std::fs::read_dir(format!("/proc/{}/fd", p.pid)).into_iter().flatten().flatten() {
                if std::fs::read_link(e.path()).is_ok_and(|l| l.starts_with("/dev/dri/")) {
                    found.push(format!("/proc/{}/fdinfo/{}", p.pid, e.file_name().to_string_lossy()));
                }
            }
            self.fds.insert(key, found);
        }
        let alive: HashSet<(u32, u64)> = procs.iter().map(|p| (p.pid, p.start)).collect();
        self.fds.retain(|k, _| alive.contains(k));

        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut busy = HashMap::new();
        for p in procs.iter_mut() {
            let Some(files) = self.fds.get(&(p.pid, p.start)) else { continue };
            let mut engines: HashMap<(String, String), f32> = HashMap::new();
            for f in files {
                let Some(c) = read(f).and_then(|s| parse_fdinfo(&s)) else { continue };
                // Duplicated and inherited descriptors share one client: count it once.
                if !seen.insert((c.pdev.clone(), c.id.clone())) {
                    continue;
                }
                p.vram += c.mem;
                let card = self.cards.iter().position(|x| x.pci == c.pdev);
                if let Some(i) = card {
                    match p.gpus.iter_mut().find(|g| g.0 == i) {
                        Some(g) => g.2 += c.mem,
                        None => p.gpus.push((i, 0.0, c.mem)),
                    }
                }
                for (e, ns) in c.engines {
                    let k = (c.pdev.clone(), c.id.clone(), e);
                    let old = self.busy.get(&k).copied().unwrap_or(ns);
                    if dt > 0.0 {
                        let pct = (ns.saturating_sub(old) as f64 / 1e9 / dt * 100.0) as f32;
                        *engines.entry((k.0.clone(), k.2.clone())).or_default() += pct;
                        *cards.entry(k.0.clone()).or_default().entry(k.2.clone()).or_default() += pct;
                    }
                    busy.insert(k, ns);
                }
            }
            p.gpu = engines.values().copied().fold(0.0, f32::max).min(100.0);
            for g in &mut p.gpus {
                let pci = &self.cards[g.0].pci;
                g.1 = engines.iter().filter(|(k, _)| k.0 == *pci).map(|(_, v)| *v).fold(0.0, f32::max).min(100.0);
            }
        }
        self.busy = busy;
        cards
    }
}

type Dev = *mut c_void;

#[repr(C)]
struct PciInfo {
    legacy: [c_char; 16],
    nums: [c_uint; 5],
    bus_id: [c_char; 32],
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcInfo {
    pid: c_uint,
    mem: u64,
    gi: c_uint,
    ci: c_uint,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UtilSample {
    pid: c_uint,
    ts: u64,
    sm: c_uint,
    mem: c_uint,
    enc: c_uint,
    dec: c_uint,
}

struct Nvml {
    lib: libloading::Library,
    devs: HashMap<String, (Dev, u64)>,
}
// SAFETY: NVML is documented as thread-safe and the handles are only used from one thread at a time.
unsafe impl Send for Nvml {}

impl Drop for Nvml {
    fn drop(&mut self) {
        if let Some(f) = self.sym::<unsafe extern "C" fn() -> c_int>("nvmlShutdown") {
            // SAFETY: matches nvml.h; the device handles go away together with self.
            unsafe { f() };
        }
    }
}

impl Nvml {
    fn sym<T: Copy>(&self, name: &str) -> Option<T> {
        // SAFETY: each caller names the function type declared in nvml.h for that symbol.
        unsafe { self.lib.get::<T>(name.as_bytes()).ok().map(|s| *s) }
    }

    fn open() -> Option<Self> {
        // SAFETY: loading the vendor library runs its initialisers, which is what we want.
        let lib = unsafe { libloading::Library::new("libnvidia-ml.so.1") }.ok()?;
        let mut n = Nvml { lib, devs: HashMap::new() };
        let init: unsafe extern "C" fn() -> c_int = n.sym("nvmlInit_v2")?;
        let count: unsafe extern "C" fn(*mut c_uint) -> c_int = n.sym("nvmlDeviceGetCount_v2")?;
        let handle: unsafe extern "C" fn(c_uint, *mut Dev) -> c_int = n.sym("nvmlDeviceGetHandleByIndex_v2")?;
        let pci: unsafe extern "C" fn(Dev, *mut PciInfo) -> c_int = n.sym("nvmlDeviceGetPciInfo_v3")?;
        // SAFETY: signatures match nvml.h; every out pointer is a live local.
        unsafe {
            let mut c = 0;
            if init() != 0 || count(&mut c) != 0 {
                return None;
            }
            for i in 0..c {
                let mut d = std::ptr::null_mut();
                let mut p: PciInfo = std::mem::zeroed();
                if handle(i, &mut d) == 0 && pci(d, &mut p) == 0 {
                    let id = CStr::from_ptr(p.bus_id.as_ptr()).to_string_lossy().to_lowercase();
                    // NVML writes an 8-digit domain, sysfs a 4-digit one.
                    n.devs.insert(id.get(4..).unwrap_or(&id).to_string(), (d, 0));
                }
            }
        }
        Some(n)
    }

    fn read(&mut self, pci: &str, base: &Gpu) -> Option<(Gpu, Vec<(u32, f32, u64)>)> {
        type U1 = unsafe extern "C" fn(Dev, *mut c_uint) -> c_int;
        type U2 = unsafe extern "C" fn(Dev, *mut [c_uint; 2]) -> c_int;
        type Mem = unsafe extern "C" fn(Dev, *mut [u64; 3]) -> c_int;
        type Typed = unsafe extern "C" fn(Dev, c_uint, *mut c_uint) -> c_int;
        type Two = unsafe extern "C" fn(Dev, *mut c_uint, *mut c_uint) -> c_int;
        type Procs = unsafe extern "C" fn(Dev, *mut c_uint, *mut ProcInfo) -> c_int;
        type Samples = unsafe extern "C" fn(Dev, *mut UtilSample, *mut c_uint, u64) -> c_int;

        let (dev, last_ts) = *self.devs.get(pci)?;
        let mut g = base.clone();
        let mut newest = last_ts;
        let mut per: HashMap<u32, (f32, u64)> = HashMap::new();
        // SAFETY: signatures match nvml.h, buffers are sized as announced in the count argument.
        unsafe {
            let mut u = [0; 2];
            if self.sym::<U2>("nvmlDeviceGetUtilizationRates")?(dev, &mut u) != 0 {
                return None;
            }
            g.usage = u[0] as f32;
            let mut m = [0u64; 3];
            if self.sym::<Mem>("nvmlDeviceGetMemoryInfo")?(dev, &mut m) == 0 {
                (g.vram_total, g.vram_used) = (Some(m[0]), Some(m[2]));
            }
            let mut v = 0;
            let mut w = 0;
            if self.sym::<Typed>("nvmlDeviceGetTemperature").is_some_and(|f| f(dev, 0, &mut v) == 0) {
                g.temp = Some(v as f32);
            }
            if self.sym::<U1>("nvmlDeviceGetPowerUsage").is_some_and(|f| f(dev, &mut v) == 0) {
                g.watts = Some(v as f32 / 1000.0);
            }
            if self.sym::<Typed>("nvmlDeviceGetClockInfo").is_some_and(|f| f(dev, 0, &mut v) == 0) {
                g.mhz = Some(v as f32);
            }
            for s in ["nvmlDeviceGetEncoderUtilization", "nvmlDeviceGetDecoderUtilization"] {
                if self.sym::<Two>(s).is_some_and(|f| f(dev, &mut v, &mut w) == 0) {
                    g.video = Some(g.video.unwrap_or(0.0).max(v as f32));
                }
            }
            for s in ["nvmlDeviceGetGraphicsRunningProcesses_v3", "nvmlDeviceGetComputeRunningProcesses_v3"] {
                let mut buf = [ProcInfo::default(); 128];
                let mut n = buf.len() as c_uint;
                if self.sym::<Procs>(s).is_some_and(|f| f(dev, &mut n, buf.as_mut_ptr()) == 0) {
                    for p in &buf[..(n as usize).min(128)] {
                        let mem = if p.mem == u64::MAX { 0 } else { p.mem };
                        let e = per.entry(p.pid).or_default();
                        e.1 = e.1.max(mem);
                    }
                }
            }
            let mut buf = [UtilSample::default(); 256];
            let mut n = buf.len() as c_uint;
            let f = self.sym::<Samples>("nvmlDeviceGetProcessUtilization");
            if f.is_some_and(|f| f(dev, buf.as_mut_ptr(), &mut n, last_ts) == 0) {
                for s in &buf[..(n as usize).min(256)] {
                    newest = newest.max(s.ts);
                    // The first call returns samples from long ago.
                    if last_ts > 0 && s.sm <= 100 {
                        let e = per.entry(s.pid).or_default();
                        e.0 = e.0.max(s.sm as f32);
                    }
                }
            }
        }
        self.devs.insert(pci.to_string(), (dev, newest.max(1)));
        Some((g, per.into_iter().map(|(p, (u, m))| (p, u, m)).collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fdinfo_fields() {
        let c = parse_fdinfo(
            "pos:\t0\ndrm-driver:\ti915\ndrm-client-id:\t18\ndrm-pdev:\t0000:00:02.0\n\
             drm-resident-system0:\t2 MiB\ndrm-resident-stolen-system0:\t4 KiB\ndrm-total-system0:\t9 MiB\n\
             drm-engine-render:\t5000 ns\ndrm-engine-video:\t800 ns\ndrm-engine-capacity-video:\t2",
        )
        .unwrap();
        assert_eq!((c.pdev.as_str(), c.id.as_str()), ("0000:00:02.0", "18"));
        assert_eq!(c.mem, (2 << 20) + 4096);
        assert_eq!((c.engines["render"], c.engines["video"]), (5000, 400));
        assert!(parse_fdinfo("pos: 0\nflags: 1").is_none());
    }

    #[test]
    fn integrated_or_dedicated() {
        let amd = |files: &'static [&str]| move |f: &str| files.contains(&f);
        assert!(is_integrated("Intel", "0000:00:02.0", |_| false));
        assert!(!is_integrated("Intel", "0000:03:00.0", |_| false));
        assert!(!is_integrated("NVIDIA", "0000:01:00.0", |_| false));
        assert!(is_integrated("AMD", "0000:06:00.0", amd(&["gpu_busy_percent"])));
        assert!(!is_integrated("AMD", "0000:03:00.0", amd(&["gpu_busy_percent", "mem_busy_percent"])));
    }

    #[test]
    fn credits_each_card_separately() {
        let mut p = [Proc { pid: 7, gpu: 20.0, vram: 5, gpus: vec![(0, 20.0, 5)], ..Default::default() }];
        credit(1, &[(7, 60.0, 100), (8, 1.0, 1)], &mut p);
        assert_eq!((p[0].gpu, p[0].vram), (60.0, 105));
        assert_eq!(p[0].gpus, [(0, 20.0, 5), (1, 60.0, 100)]);
    }

    /// Passes trivially on machines without an NVIDIA GPU.
    #[test]
    fn nvml_lets_go_of_the_device_and_can_be_opened_again() {
        let handles = || {
            let fds = std::fs::read_dir("/proc/self/fd").unwrap().flatten();
            fds.filter(|e| std::fs::read_link(e.path()).is_ok_and(|l| l.starts_with("/dev/nvidia0"))).count()
        };
        for _ in 0..2 {
            let Some(n) = Nvml::open() else { return };
            assert!(handles() > 0);
            drop(n);
            assert_eq!(handles(), 0);
        }
    }
}
