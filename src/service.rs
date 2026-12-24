//! The parts that run without the window, each a systemd service of the user.
use crate::actions::systemctl;
use crate::host::{self, Ask};
use crate::APP_ID;
use gtk::glib;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub enum Service {
    Recorder,
    Tray,
    Guard,
}

impl Service {
    const ALL: [Service; 3] = [Service::Recorder, Service::Tray, Service::Guard];

    /// The file `make install` puts in place.
    fn file(self) -> &'static str {
        match self {
            Service::Recorder => include_str!("../data/gozcu.service"),
            Service::Tray => include_str!("../data/gozcu-tray.service"),
            Service::Guard => include_str!("../data/gozcu-guard.service"),
        }
    }

    /// Other names in Flatpak, so that both kinds of installation can exist side by side.
    fn unit(self) -> &'static str {
        match (self, host::flatpak()) {
            (Service::Recorder, false) => "gozcu.service",
            (Service::Tray, false) => "gozcu-tray.service",
            (Service::Guard, false) => "gozcu-guard.service",
            (Service::Recorder, true) => "gozcu-flatpak.service",
            (Service::Tray, true) => "gozcu-flatpak-tray.service",
            (Service::Guard, true) => "gozcu-flatpak-guard.service",
        }
    }

    /// Flatpak cannot install services, so we write the file when one is turned on.
    fn path(self) -> PathBuf {
        glib::user_config_dir().join("systemd/user").join(self.unit())
    }

    /// Finds the app anew at every start: an update moves it. Does nothing once it is uninstalled.
    fn for_flatpak(self) -> String {
        let find = format!("flatpak info --show-location {APP_ID}");
        self.file().replace("ExecStart=gozcu ", &format!("ExecCondition={find}\nExecStart=/bin/sh -c 'exec \"$$({find})/files/libexec/gozcu-host\" \"$$@\"' gozcu "))
    }

    /// Now and at every login from now on.
    pub fn switch(self, on: bool) -> Result<(), String> {
        if host::sandboxed() {
            return host::try_ask(Ask::Service(self, on));
        }
        if on && host::flatpak() {
            let path = self.path();
            std::fs::create_dir_all(path.parent().unwrap_or(&path))
                .and_then(|_| std::fs::write(&path, self.for_flatpak()))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            systemctl(true, &["daemon-reload"])?;
        }
        systemctl(true, &[if on { "enable" } else { "disable" }, "--now", self.unit()])?;
        if !on { self.forget() } else { Ok(()) }
    }

    /// Only from the next login on: for a service that turns itself off.
    pub fn disable(self) -> Result<(), String> {
        systemctl(true, &["disable", self.unit()])?;
        self.forget()
    }

    fn forget(self) -> Result<(), String> {
        if host::flatpak() {
            let _ = std::fs::remove_file(self.path());
            systemctl(true, &["daemon-reload"])?;
        }
        Ok(())
    }

    pub fn is_on(self) -> bool {
        if host::sandboxed() {
            return host::ask(Ask::ServiceOn(self)).unwrap_or(false);
        }
        systemctl(true, &["is-enabled", self.unit()]).is_ok()
    }
}

/// Whether the process is `program`, started by the loader `exe`.
fn runs(pid: u32, exe: &Path, program: &[u8]) -> bool {
    let args = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    // Not the first argument: the loader is started through a link, which `exe` does not show.
    std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|e| e == exe) && args.split(|b| *b == 0).any(|a| a == program)
}

/// After an update, services keep running the version they were started from.
pub fn refresh() {
    let Ok(me) = std::env::current_exe() else { return };
    // The loader is the executable; the program is its argument.
    let args = std::fs::read("/proc/self/cmdline").unwrap_or_default();
    let Some(program) = args.split(|b| *b == 0).find(|a| a.ends_with(b"/bin/gozcu")) else { return };
    for s in Service::ALL {
        if !s.path().exists() {
            continue;
        }
        let o = std::process::Command::new("systemctl").args(["--user", "show", "-PMainPID", s.unit()]).output();
        let pid = o.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        if pid.parse::<u32>().is_ok_and(|p| p > 0 && !runs(p, &me, program)) {
            if let Err(e) = systemctl(true, &["try-restart", s.unit()]) {
                eprintln!("gozcu: cannot restart {}: {e}", s.unit());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_a_program_whose_loader_is_a_link() {
        let link = std::env::temp_dir().join(format!("gozcu-test-{}-sh", std::process::id()));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink("/bin/sh", &link).unwrap();
        // Says when it runs, then waits for the end of its input.
        let mut c = std::process::Command::new(&link)
            .args(["-c", "echo; read x", "/new/bin/gozcu"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Read::read_exact(c.stdout.as_mut().unwrap(), &mut [0]).unwrap();
        let sh = std::fs::canonicalize("/bin/sh").unwrap();
        let got = [(&*sh, "/new/bin/gozcu"), (&*sh, "/old/bin/gozcu"), (Path::new("/old/ld.so"), "/new/bin/gozcu")]
            .map(|(exe, program)| runs(c.id(), exe, program.as_bytes()));
        drop(c.stdin.take());
        let _ = c.wait();
        let _ = std::fs::remove_file(&link);
        assert_eq!(got, [true, false, false]);
    }

    #[test]
    fn flatpak_services_find_the_app_themselves() {
        for (s, arg) in Service::ALL.into_iter().zip(["--daemon", "--tray", "--guard"]) {
            let f = s.for_flatpak();
            assert!(f.contains(&format!("\nExecStart=/bin/sh -c 'exec \"$$(flatpak info --show-location {APP_ID})/files/libexec/gozcu-host\" \"$$@\"' gozcu {arg}\n")), "{f}");
            assert!(f.contains("\nExecCondition=flatpak info "));
        }
    }
}
