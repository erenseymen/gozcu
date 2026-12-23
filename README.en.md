[Türkçe](README.md) | **English**

# Gözcü

A process manager and system monitor for GNOME, written in Rust with GTK 4 and libadwaita. The interface is available in English, Turkish, German, French, Spanish, Brazilian Portuguese and Russian. *Gözcü* is Turkish for "lookout".

![Overview, looking back two and a half minutes](data/screenshots/overview.png)

## Installation

Gözcü is on [FlatPark](https://flatpark.org/apps/io.github.erenseymen.gozcu/) (x86_64):

```sh
flatpak install https://dl.flatpark.org/io.github.erenseymen.gozcu.flatpakref
```

This also adds the FlatPark remote; updates arrive with `flatpak update`.

## What makes it different?

- **It goes back in time.** Click a chart in the Overview to see which apps were using the most CPU and memory at that moment, and the integrated and dedicated GPU separately. This is where you find out why the fan spun up a minute ago. Charts cover the last 10 minutes.
- **It can record while closed (optional).** Turn on "Keep Recording in the Background" in the menu: the last 10 minutes are kept in memory even when the window is closed, ready when you open Gözcü. Nothing is written to disk.
- **It can stay in sight (optional).** Turn on "Tray Icon and Graph on the Screen" in the menu: CPU, every GPU, memory, disk and network appear in a transparent graph on top of all windows, along with the names of the three programs using the most CPU. Drag it wherever you like, double-click to close it (the tray menu brings it back), or use the tray menu to let clicks pass through to the window below.
- **It tells you what is wrong.** High usage alone is not treated as a problem. Gözcü reads the kernel's pressure data (PSI), warns you when programs are actually waiting, and takes you to the app responsible.
- **It keeps low memory from freezing the computer (optional).** Turn on "Memory Guard" in the menu: when free memory and swap fall below your limits, it closes the program that frees the most memory (in a browser, just one tab) and tells you. You choose what goes first and what is never touched. It replaces earlyoom.
- **It reins in an app without closing it.** Set CPU and memory limits on an app (cgroups), or pause it entirely.
- **It thinks in apps.** Processes are grouped by systemd unit, so a browser's 40 processes are a single row. Services and containers have their own views.
- **It filters as you type.** On "Apps & Processes", just start typing. Type `:8080` in the search to find the process listening on that port. `system-monitor|gozcu` shows what matches either, `python & eren` what matches both; `&` binds tighter.
- **It acts on many at once.** Select several rows with Ctrl or Shift, then pause them, end them or change their priority together.
- **Rows don't move as you click.** The order stays fixed while the pointer is moving over the list.
- **It can hold still.** `Ctrl+P` freezes everything on screen; press it again to return to live. Recording continues behind the scenes, so the charts have no gaps.
- **Its shortcuts are yours.** Click a row under "Keyboard Shortcuts" in the menu and press the new key. Reset them one by one or all at once.
- **It is easy on laptops.** It does not wake a sleeping NVIDIA GPU, and it samples less often while the window is hidden.
- **It doesn't kill the wrong process.** Signals are sent through a pidfd after checking the process start time.

## Installing from source

```sh
sudo apt install cargo libgtk-4-dev libadwaita-1-dev
make build
make install      # into ~/.local; to remove: make uninstall
```

If background recording, tray mode or Memory Guard is on, run this after updating: `systemctl --user daemon-reload && systemctl --user try-restart gozcu.service gozcu-tray.service gozcu-guard.service`

As a Flatpak: `make flatpak` (needs `flatpak-builder`, the GNOME 51 SDK and the `rust-stable//26.08` extension), then `flatpak run io.github.erenseymen.gozcu`. Run `flatpak/cargo-sources.py` again when dependencies change.

Outside Flatpak, requires GTK 4.16+, libadwaita 1.7+, Rust 1.92+ and systemd.

## Limitations

- Network usage per process is not shown: the kernel does not provide it without root.
- Disk, GPU and port information is not available for other users' processes (shown as `?`).
- Intel GPU usage is only the total of your own programs.
- The memory column excludes shared pages (RSS − shared).
- Sizes are in powers of 1000 (1 GB = 1,000,000,000 bytes), like in the rest of GNOME.
- In the tree, each row includes all the processes below it.
- CPU percentages are relative to the whole machine: on a processor with 12 threads, a process that fills one of them shows as 8%.
- Background recording samples every 10 seconds and leaves out the NVIDIA GPU, because monitoring it could keep it from sleeping.
- Memory Guard can only close your own programs and only runs while you are logged in; it cannot touch processes of root or of containers.
- On GNOME, the tray icon needs the AppIndicator extension (preinstalled on Ubuntu). The on-screen graph uses XWayland, because Wayland does not let windows keep themselves on top.
- The Flatpak package needs permission to leave the sandbox (`org.freedesktop.Flatpak`), because other processes cannot be seen from inside. The window stays in the sandbox; collecting data and closing processes happens outside.

## Development

`cargo test` runs the tests; they fail if any interface text is missing its Turkish translation (`po/tr.po`).

The German, French, Spanish, Portuguese and Russian translations were written by AI and have not been reviewed by native speakers. Corrections are welcome: edit the file in `po/`. Text missing there is shown in English. To add a language, add its `.po` file to `LANGS` in `src/i18n.rs`.

| Location | Purpose |
|---|---|
| `src/collect/` | Reads data from the kernel; no GTK, runs on its own thread |
| `src/model.rs` | App matching, history, findings |
| `src/actions.rs` | Signals, priority, limits, port search |
| `src/daemon.rs` | Windowless recording (`gozcu --daemon`), serves history over a socket |
| `src/guard.rs` | Closes a program when memory runs out (`gozcu --guard`) |
| `src/host.rs` | Reaches the system from inside Flatpak (`--serve`, `--collect`) |
| `src/service.rs` | Turns the windowless services on and off |
| `src/tray/` | Tray icon and on-screen graph (`gozcu --tray`) |
| `src/ui/` | User interface |

Debug builds expose D-Bus actions for testing (`debug_actions` in `src/ui/mod.rs`), for example
`gapplication action io.github.erenseymen.gozcu shot "'/tmp/a.png'"`.

License: GPL-3.0-or-later
