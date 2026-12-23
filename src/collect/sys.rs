use super::{Snapshot, read, read_num};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Cpu {
    pub model: String,
    pub usage: f32,
    pub cores: Vec<f32>,
    pub mhz: f32,
    pub max_mhz: f32,
    pub temp: Option<f32>,
    pub load: [f32; 3],
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Mem {
    pub total: u64,
    pub available: u64,
    pub free: u64,
    pub cached: u64,
    pub dirty: u64,
    pub swap_total: u64,
    pub swap_free: u64,
    pub zswap: u64,
}

impl Mem {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.available)
    }
    pub fn swap_used(&self) -> u64 {
        self.swap_total.saturating_sub(self.swap_free)
    }
}

/// Pressure stall information, 10 s averages in percent. None if the kernel lacks it.
#[derive(Default, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Psi {
    pub cpu: Option<f32>,
    pub mem: Option<f32>,
    pub io: Option<f32>,
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Disk {
    pub dev: String,
    pub model: String,
    pub size: u64,
    pub read: f64,
    pub write: f64,
    pub active: f32,
    pub temp: Option<f32>,
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Mount {
    pub source: String,
    pub path: String,
    pub fs: String,
    pub total: u64,
    pub avail: u64,
}

impl Mount {
    pub fn fraction(&self) -> f64 {
        if self.total == 0 { 0.0 } else { 1.0 - self.avail as f64 / self.total as f64 }
    }
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Net {
    pub dev: String,
    pub wireless: bool,
    pub up: bool,
    pub rx: f64,
    pub tx: f64,
    pub rx_total: u64,
    pub tx_total: u64,
    pub addrs: Vec<String>,
    pub speed: Option<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SensorKind {
    Temp,
    Fan,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Sensor {
    pub chip: String,
    pub label: String,
    pub kind: SensorKind,
    pub value: f32,
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Battery {
    pub name: String,
    pub status: String,
    pub percent: f32,
    /// Watts; positive while discharging, negative while charging.
    pub watts: f32,
    pub health: Option<f32>,
    pub cycles: Option<u32>,
    pub hours: Option<f32>,
}

struct SensorPath {
    chip: String,
    label: String,
    kind: SensorKind,
    path: PathBuf,
    disk: Option<String>,
}

#[derive(Default)]
pub struct SysReader {
    round: u64,
    model: String,
    max_mhz: f32,
    cpu: Vec<(u64, u64)>,
    disks: HashMap<String, (u64, u64, u64)>,
    disk_info: HashMap<String, (String, u64)>,
    nets: HashMap<String, (u64, u64)>,
    addrs: HashMap<String, Vec<String>>,
    mounts: Vec<Mount>,
    sensors: Vec<SensorPath>,
    batteries: Vec<Battery>,
}

/// (busy, total) jiffies from a `cpuN ...` line. Guest time is already part of user time.
fn cpu_times(line: &str) -> (u64, u64) {
    let v: Vec<u64> = line.split_ascii_whitespace().skip(1).take(8).map(|x| x.parse().unwrap_or(0)).collect();
    let total: u64 = v.iter().sum();
    let idle = v.get(3).unwrap_or(&0) + v.get(4).unwrap_or(&0);
    (total - idle, total)
}

fn parse_psi(s: &str) -> Option<f32> {
    s.lines().find_map(|l| l.strip_prefix("some avg10=")?.split(' ').next()?.parse().ok())
}

/// Mount paths escape blanks as octal.
fn unoctal(s: &str) -> String {
    s.replace("\\040", " ").replace("\\011", "\t").replace("\\012", "\n").replace("\\134", "\\")
}

fn statvfs(path: &str) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(path).ok()?;
    // SAFETY: c is NUL-terminated and st is a valid out pointer.
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut st) == 0).then(|| {
            // Same convention as df: space reserved for root counts as neither used nor available.
            let bs = st.f_frsize as u64;
            ((st.f_blocks - st.f_bfree + st.f_bavail) as u64 * bs, st.f_bavail as u64 * bs)
        })
    }
}

fn addresses() -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    // SAFETY: the list is walked only until freeifaddrs, and sockaddr casts follow sa_family.
    unsafe {
        let mut head = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut p = head;
        while !p.is_null() {
            let a = &*p;
            if !a.ifa_addr.is_null() {
                let ip = match (*a.ifa_addr).sa_family as i32 {
                    libc::AF_INET => {
                        let s = &*(a.ifa_addr as *const libc::sockaddr_in);
                        Some(std::net::Ipv4Addr::from(u32::from_be(s.sin_addr.s_addr)).to_string())
                    }
                    libc::AF_INET6 => {
                        let s = &*(a.ifa_addr as *const libc::sockaddr_in6);
                        let ip = std::net::Ipv6Addr::from(s.sin6_addr.s6_addr);
                        (!ip.is_unicast_link_local()).then(|| ip.to_string())
                    }
                    _ => None,
                };
                if let Some(ip) = ip {
                    let name = std::ffi::CStr::from_ptr(a.ifa_name).to_string_lossy().into_owned();
                    out.entry(name).or_default().push(ip);
                }
            }
            p = a.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    out
}

impl SysReader {
    pub fn new() -> Self {
        let model = read("/proc/cpuinfo")
            .and_then(|s| s.lines().find(|l| l.starts_with("model name")).map(|l| l.to_string()))
            .and_then(|l| l.split_once(':').map(|x| x.1.trim().to_string()))
            .unwrap_or_default();
        let max_mhz = read_num("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq").unwrap_or(0.0) / 1000.0;
        Self { model, max_mhz: max_mhz as f32, sensors: find_sensors(), ..Default::default() }
    }

    pub fn read(&mut self, dt: f64, s: &mut Snapshot) {
        let slow = self.round % 10 == 0;
        self.round += 1;
        self.cpu(s);
        mem(s);
        let psi = |k: &str| read(format!("/proc/pressure/{k}")).and_then(|t| parse_psi(&t));
        s.psi = Psi { cpu: psi("cpu"), mem: psi("memory"), io: psi("io") };
        s.uptime = read("/proc/uptime").and_then(|u| u.split(' ').next()?.parse().ok()).unwrap_or(0.0);
        self.disks(dt, s);
        if slow {
            self.addrs = addresses();
            self.mounts = mounts();
            // Goes through the embedded controller on many laptops and can block for 60+ ms.
            self.batteries = batteries();
        }
        s.batteries = self.batteries.clone();
        s.mounts = self.mounts.clone();
        self.nets(dt, s);
        self.sensors(s);
    }

    fn cpu(&mut self, s: &mut Snapshot) {
        let stat = read("/proc/stat").unwrap_or_default();
        let now: Vec<(u64, u64)> = stat.lines().take_while(|l| l.starts_with("cpu")).map(cpu_times).collect();
        let usage = |i: usize| -> f32 {
            let (Some(n), Some(o)) = (now.get(i), self.cpu.get(i)) else { return 0.0 };
            let total = n.1.saturating_sub(o.1);
            if total == 0 { 0.0 } else { (n.0.saturating_sub(o.0) as f32 / total as f32 * 100.0).min(100.0) }
        };
        s.cpu.model = self.model.clone();
        s.cpu.max_mhz = self.max_mhz;
        s.cpu.usage = usage(0);
        s.cpu.cores = (1..now.len()).map(usage).collect();
        let f: Vec<f64> = (0..s.cpu.cores.len())
            .filter_map(|i| read_num(format!("/sys/devices/system/cpu/cpu{i}/cpufreq/scaling_cur_freq")))
            .collect();
        if !f.is_empty() {
            s.cpu.mhz = (f.iter().sum::<f64>() / f.len() as f64 / 1000.0) as f32;
        }
        if let Some(l) = read("/proc/loadavg") {
            for (o, v) in s.cpu.load.iter_mut().zip(l.split(' ')) {
                *o = v.parse().unwrap_or(0.0);
            }
        }
        self.cpu = now;
    }

    fn disks(&mut self, dt: f64, s: &mut Snapshot) {
        for l in read("/proc/diskstats").unwrap_or_default().lines() {
            let f: Vec<&str> = l.split_ascii_whitespace().collect();
            let (Some(dev), true) = (f.get(2), f.len() > 12) else { continue };
            let sys = format!("/sys/block/{dev}");
            // Whole physical disks only: no partitions, loops, zram or device mapper.
            if !std::path::Path::new(&sys).join("device").exists() {
                continue;
            }
            let (model, size) = self.disk_info.entry(dev.to_string()).or_insert_with(|| {
                let size = read_num(format!("{sys}/size")).unwrap_or(0.0) as u64 * 512;
                (read(format!("{sys}/device/model")).unwrap_or_default().trim().to_string(), size)
            });
            if *size == 0 {
                continue;
            }
            let n = |i: usize| f[i].parse::<u64>().unwrap_or(0);
            let new = (n(5) * 512, n(9) * 512, n(12));
            let old = self.disks.insert(dev.to_string(), new).unwrap_or(new);
            let rate = |a: u64, b: u64| if dt > 0.0 { a.saturating_sub(b) as f64 / dt } else { 0.0 };
            s.disks.push(Disk {
                dev: dev.to_string(),
                model: model.clone(),
                size: *size,
                read: rate(new.0, old.0),
                write: rate(new.1, old.1),
                active: (rate(new.2, old.2) / 10.0).min(100.0) as f32,
                temp: None,
            });
        }
    }

    fn nets(&mut self, dt: f64, s: &mut Snapshot) {
        for l in read("/proc/net/dev").unwrap_or_default().lines().skip(2) {
            let Some((dev, rest)) = l.split_once(':') else { continue };
            let dev = dev.trim();
            let sys = PathBuf::from(format!("/sys/class/net/{dev}"));
            let tunnel = ["tun", "wg", "ppp", "tailscale"].iter().any(|p| dev.starts_with(p));
            // Bridges and container interfaces repeat traffic already counted elsewhere.
            if !sys.join("device").exists() && !tunnel {
                continue;
            }
            let v: Vec<u64> = rest.split_ascii_whitespace().map(|x| x.parse().unwrap_or(0)).collect();
            if v.len() < 9 {
                continue;
            }
            let new = (v[0], v[8]);
            let old = self.nets.insert(dev.to_string(), new).unwrap_or(new);
            let rate = |a: u64, b: u64| if dt > 0.0 { a.saturating_sub(b) as f64 / dt } else { 0.0 };
            let state = read(sys.join("operstate")).unwrap_or_default();
            s.nets.push(Net {
                dev: dev.to_string(),
                wireless: sys.join("wireless").exists(),
                up: state == "up" || (tunnel && state == "unknown"),
                rx: rate(new.0, old.0),
                tx: rate(new.1, old.1),
                rx_total: new.0,
                tx_total: new.1,
                addrs: self.addrs.get(dev).cloned().unwrap_or_default(),
                speed: read_num(sys.join("speed")).filter(|v| *v > 0.0),
            });
        }
        s.nets.sort_by_key(|n| !n.up);
    }

    fn sensors(&mut self, s: &mut Snapshot) {
        for p in &self.sensors {
            let Some(v) = read_num(&p.path) else { continue };
            let value = if p.kind == SensorKind::Temp { v / 1000.0 } else { v } as f32;
            if p.kind == SensorKind::Temp && !(1.0..=150.0).contains(&value) {
                continue;
            }
            if p.kind == SensorKind::Temp {
                let is_cpu = matches!(p.chip.as_str(), "coretemp" | "k10temp" | "zenpower" | "cpu_thermal");
                if is_cpu && s.cpu.temp.is_none_or(|t| value > t) {
                    s.cpu.temp = Some(value);
                }
                if let Some(d) = s.disks.iter_mut().find(|d| Some(&d.dev) == p.disk.as_ref()) {
                    d.temp.get_or_insert(value);
                }
            }
            s.sensors.push(Sensor { chip: p.chip.clone(), label: p.label.clone(), kind: p.kind, value });
        }
    }
}

fn mem(s: &mut Snapshot) {
    let t = read("/proc/meminfo").unwrap_or_default();
    let m: HashMap<&str, u64> = t
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k, v.split_ascii_whitespace().next()?.parse::<u64>().ok()? * 1024))
        })
        .collect();
    let g = |k: &str| m.get(k).copied().unwrap_or(0);
    s.mem = Mem {
        total: g("MemTotal"),
        available: g("MemAvailable"),
        free: g("MemFree"),
        cached: g("Cached") + g("Buffers") + g("SReclaimable"),
        dirty: g("Dirty") + g("Writeback"),
        swap_total: g("SwapTotal"),
        swap_free: g("SwapFree"),
        zswap: g("Zswap"),
    };
}

fn mounts() -> Vec<Mount> {
    let mut out: Vec<Mount> = Vec::new();
    for l in read("/proc/self/mounts").unwrap_or_default().lines() {
        let f: Vec<&str> = l.split(' ').collect();
        let [src, path, fs, ..] = f[..] else { continue };
        // Network and FUSE mounts are skipped on purpose: statvfs on a dead server blocks.
        if !src.starts_with("/dev/") || fs == "squashfs" || src.starts_with("/dev/loop") || fs.starts_with("fuse") {
            continue;
        }
        let path = unoctal(path);
        // Bind mounts and btrfs subvolumes show the same device again; keep the shortest path.
        if let Some(m) = out.iter_mut().find(|m| m.source == src) {
            if path.len() < m.path.len() {
                m.path = path;
            }
            continue;
        }
        if let Some((total, avail)) = statvfs(&path) {
            if total > 0 {
                out.push(Mount { source: src.into(), path, fs: fs.into(), total, avail });
            }
        }
    }
    out
}

fn find_sensors() -> Vec<SensorPath> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/sys/class/hwmon") else { return out };
    for d in dir.flatten() {
        let d = d.path();
        let chip = read(d.join("name")).unwrap_or_default();
        // hwmonN/device is the nvme controller or scsi disk; find the block device below it.
        let disk = std::fs::read_dir("/sys/block").ok().and_then(|bs| {
            let dev = d.join("device").canonicalize().ok()?;
            bs.flatten().find_map(|b| {
                let bd = b.path().join("device").canonicalize().ok()?;
                (bd == dev).then(|| b.file_name().to_string_lossy().into_owned())
            })
        });
        let Ok(files) = std::fs::read_dir(&d) else { continue };
        let mut names: Vec<String> = files.flatten().map(|f| f.file_name().to_string_lossy().into()).collect();
        names.sort_by_key(|n| (n.len(), n.clone()));
        for n in names {
            let Some(stem) = n.strip_suffix("_input") else { continue };
            let kind = if stem.starts_with("temp") {
                SensorKind::Temp
            } else if stem.starts_with("fan") {
                SensorKind::Fan
            } else {
                continue;
            };
            out.push(SensorPath {
                chip: chip.clone(),
                label: read(d.join(format!("{stem}_label"))).unwrap_or_else(|| stem.to_string()),
                kind,
                path: d.join(&n),
                disk: disk.clone(),
            });
        }
    }
    out
}

fn batteries() -> Vec<Battery> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/sys/class/power_supply") else { return out };
    for d in dir.flatten() {
        let d = d.path();
        // scope=Device marks mice, headsets and the like.
        if read(d.join("type")).as_deref() != Some("Battery") || read(d.join("scope")).as_deref() == Some("Device") {
            continue;
        }
        let g = |k: &str| read_num(d.join(k));
        let volts = g("voltage_now").unwrap_or(0.0) / 1e6;
        // Firmware reports either energy (µWh) or charge (µAh).
        let wh = |e: &str, c: &str| g(e).map(|v| v / 1e6).or_else(|| g(c).map(|v| v / 1e6 * volts));
        let (now, full) = (wh("energy_now", "charge_now"), wh("energy_full", "charge_full"));
        let design = wh("energy_full_design", "charge_full_design");
        let watts = g("power_now").map(|v| v / 1e6).or_else(|| g("current_now").map(|v| v / 1e6 * volts));
        let watts = watts.unwrap_or(0.0).abs();
        let status = read(d.join("status")).unwrap_or_default();
        let hours = match (status.as_str(), now, full) {
            ("Discharging", Some(n), _) if watts > 0.1 => Some(n / watts),
            ("Charging", Some(n), Some(f)) if watts > 0.1 => Some((f - n).max(0.0) / watts),
            _ => None,
        };
        out.push(Battery {
            name: d.file_name().unwrap_or_default().to_string_lossy().into(),
            percent: g("capacity").unwrap_or(0.0) as f32,
            watts: if status == "Charging" { -watts } else { watts } as f32,
            status,
            health: match (full, design) {
                (Some(f), Some(d)) if d > 0.0 => Some((f / d * 100.0).min(100.0) as f32),
                _ => None,
            },
            cycles: g("cycle_count").filter(|c| *c > 0.0).map(|c| c as u32),
            hours: hours.map(|h| h as f32),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsers() {
        // guest (last two) must not be counted twice
        assert_eq!(cpu_times("cpu0 10 0 10 70 10 0 0 0 5 5"), (20, 100));
        assert_eq!(parse_psi("some avg10=12.50 avg60=0.00 avg300=0 total=1\nfull avg10=1.00 x"), Some(12.5));
        assert_eq!(unoctal("/media/My\\040Disk"), "/media/My Disk");
    }

    #[test]
    fn df_fraction() {
        let m = Mount { total: 200, avail: 50, ..Default::default() };
        assert!((m.fraction() - 0.75).abs() < 1e-9);
        assert_eq!(Mount::default().fraction(), 0.0);
    }
}
