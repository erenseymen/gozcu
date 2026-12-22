# Gözcü

## Commands
- `make build && make install` - release build, then copy to `~/.local`; `install` never compiles, so build first
- `cargo test` - debug profile; a cold build takes over a minute, the 18 tests themselves under a second
- `gapplication action io.github.erenseymen.gozcu shot "'/abs/path.png'"` - screenshot the running window (debug builds only; more actions in `debug_actions`, `src/ui/mod.rs`)

## Rules
- UI strings: write in English inside `t("…")`, `tf("… {}", …)` or `N_("…")` and add the Turkish to `po/tr.po` with the same number of `{}`; a test fails otherwise
- No GTK in `src/collect/`: it runs on its own thread
