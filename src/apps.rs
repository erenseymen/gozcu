//! The applications installed on the computer, as plain data that can cross the Flatpak boundary.
use crate::host::{self, Ask};
use gtk::{gio, glib, prelude::*};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Installed {
    /// Without `.desktop`.
    pub id: String,
    pub name: String,
    /// A web page or web app inside another application.
    pub shortcut: bool,
    /// The launcher as written, unless the entry is hidden from menus.
    pub launcher: Option<String>,
    /// The same with symbolic links followed.
    pub exe: Option<String>,
    pub args: usize,
    pub wm_class: Option<String>,
    /// The snap it comes from, which names the control group.
    pub snap: Option<String>,
    pub icon: Option<String>,
    /// The picture itself where the sandbox may not be able to find it.
    pub image: Option<Vec<u8>>,
}

pub fn installed() -> Vec<Installed> {
    if host::sandboxed() {
        return host::ask(Ask::Apps).unwrap_or_default();
    }
    gio::AppInfo::all().iter().filter_map(one).collect()
}

fn one(a: &gio::AppInfo) -> Option<Installed> {
    let d = a.downcast_ref::<gio_unix::DesktopAppInfo>()?;
    let line = a.commandline().map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
    let program = AppInfoExt::executable(a);
    let icon = a.icon();
    Some(Installed {
        id: a.id()?.trim_end_matches(".desktop").to_string(),
        name: a.display_name().to_string(),
        shortcut: line.contains("--app-id=") || line.contains("--app=") || line.contains("://"),
        launcher: program.as_ref().filter(|_| !d.is_nodisplay()).map(|p| p.to_string_lossy().into_owned()),
        exe: program
            .and_then(glib::find_program_in_path)
            .and_then(follow)
            .map(|p| p.to_string_lossy().into_owned()),
        args: line.split_whitespace().skip(1).filter(|w| !w.starts_with('%')).count(),
        wm_class: d.startup_wm_class().map(|w| w.to_string()),
        snap: d.string("X-SnapInstanceName").map(|s| s.to_string()),
        image: icon.as_ref().filter(|_| host::flatpak()).and_then(picture),
        icon: icon.and_then(|i| i.to_string()).map(|i| i.to_string()),
    })
}

/// Every command of every snap is a link to the same program, so those stay as they are.
fn follow(p: PathBuf) -> Option<PathBuf> {
    if p.parent()?.ends_with("snap/bin") { Some(p) } else { p.canonicalize().ok() }
}

/// Flatpak shows the sandbox the icon themes of the system and the user, but not other places.
fn picture(icon: &gio::Icon) -> Option<Vec<u8>> {
    let path = if let Some(f) = icon.downcast_ref::<gio::FileIcon>() {
        f.file().path()?
    } else {
        let name = icon.downcast_ref::<gio::ThemedIcon>()?.names().first()?.to_string();
        let sizes = ["scalable", "64x64", "48x48", "128x128", "256x256", "512x512", "32x32"];
        let themed = glib::system_data_dirs().into_iter().filter(|d| d.as_os_str() != "/usr/share").flat_map(|d| {
            sizes.map(|s| d.join("icons/hicolor").join(s).join("apps").join(&name))
        });
        themed
            .chain([PathBuf::from("/usr/share/pixmaps").join(&name)])
            .flat_map(|p| ["svg", "png"].map(|e| PathBuf::from(format!("{}.{e}", p.display()))))
            .find(|p| p.is_file())?
    };
    (path.metadata().ok()?.len() < 1 << 20).then(|| std::fs::read(path).ok())?
}

impl Installed {
    /// `known` tells whether the icon theme has a name.
    pub fn icon(&self, known: impl Fn(&str) -> bool) -> gio::Icon {
        let icon = self.icon.as_ref().and_then(|i| gio::Icon::for_string(i).ok());
        let themed = icon.as_ref().and_then(|i| i.downcast_ref::<gio::ThemedIcon>());
        match (&self.image, icon.clone()) {
            (Some(b), _) if !themed.is_some_and(|i| i.names().iter().any(|n| known(n))) => {
                gio::BytesIcon::new(&glib::Bytes::from(b)).upcast()
            }
            (_, Some(i)) => i,
            _ => gio::ThemedIcon::new("application-x-executable").upcast(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_commands_are_not_followed() {
        for p in ["/snap/bin/firefox", "/var/lib/snapd/snap/bin/firefox"] {
            assert_eq!(follow(p.into()), Some(p.into()));
        }
        assert_eq!(follow("/proc/self/../self/../version".into()), Some("/proc/version".into()));
    }
}
