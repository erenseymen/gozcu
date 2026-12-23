# Gözcü

## Commands
- `make flatpak` - build and install the system Flatpak, the only installation wanted on this computer; do not use `make install` here, it would put a second copy in `~/.local`
- `systemctl --user try-restart gozcu-flatpak gozcu-flatpak-tray gozcu-flatpak-guard` - after `make flatpak`; running services keep the old version until then
- `cargo test` - debug profile; a cold build takes over a minute, the tests themselves under a second
- `gapplication action io.github.erenseymen.gozcu shot "'/abs/path.png'"` - screenshot the running window (debug builds only; more actions in `debug_actions`, `src/ui/mod.rs`)
- Check names and grouping as text: run `target/debug/gozcu`, then the same `gapplication action …` with `page "'list'"` and `dump "'/abs/path'"`
- `gdbus call --session -d io.github.erenseymen.gozcu.Tray -o /StatusNotifierItem/Menu -m com.canonical.dbusmenu.GetLayout 0 -- -1 '[]'` - print the tray menu

- Try `gozcu --guard` only inside `unshare -Upf -c --mount-proc --kill-child`: it closes real programs
- No visible window needed: run the app under `dbus-run-session` with `mutter --headless --wayland --no-x11 --virtual-monitor 1400x1200`, `GSK_RENDERER=cairo`

## Rules
- UI strings: write in English inside `t("…")`, `tf("… {}", …)` or `N_("…")` and add the Turkish to `po/tr.po` with the same number of `{}`; a test fails otherwise. The other `po/*.po` files may lag (missing text shows in English), but remove or rename a string there too when it changes
- No GTK in `src/collect/`: it runs on its own thread
- The window may be inside Flatpak: anything that reads or changes other processes needs a `host::sandboxed()` branch and an `Ask` (`src/host.rs`)
- Tray menu: GNOME's AppIndicator extension rebuilds (and closes) an open submenu on every layout update, so never trigger one while a submenu opens
