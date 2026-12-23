PREFIX ?= $(HOME)/.local
ID = io.github.erenseymen.gozcu
ICONS = $(DESTDIR)$(PREFIX)/share/icons/hicolor
# An outdated cache hides new icons, and names removed ones instead of those of a Flatpak.
refresh_icons = if [ -f $(ICONS)/icon-theme.cache ]; then gtk-update-icon-cache -qft $(ICONS) || true; fi

build:
	cargo build --release

# Copies an existing build, so that "sudo make install" never compiles as root.
install:
	install -Dm755 target/release/gozcu $(DESTDIR)$(PREFIX)/bin/gozcu
	install -Dm644 data/$(ID).desktop $(DESTDIR)$(PREFIX)/share/applications/$(ID).desktop
	sed -i 's|^Exec=.*|Exec=$(PREFIX)/bin/gozcu|' $(DESTDIR)$(PREFIX)/share/applications/$(ID).desktop
	install -Dm644 -t $(DESTDIR)$(PREFIX)/share/systemd/user data/gozcu.service data/gozcu-tray.service data/gozcu-guard.service
	sed -i 's|^ExecStart=gozcu|ExecStart=$(PREFIX)/bin/gozcu|' $(DESTDIR)$(PREFIX)/share/systemd/user/gozcu.service \
	  $(DESTDIR)$(PREFIX)/share/systemd/user/gozcu-tray.service $(DESTDIR)$(PREFIX)/share/systemd/user/gozcu-guard.service
	install -Dm644 data/$(ID).svg $(DESTDIR)$(PREFIX)/share/icons/hicolor/scalable/apps/$(ID).svg
	install -Dm644 data/$(ID)-symbolic.svg $(DESTDIR)$(PREFIX)/share/icons/hicolor/symbolic/apps/$(ID)-symbolic.svg
	install -Dm644 data/$(ID).metainfo.xml $(DESTDIR)$(PREFIX)/share/metainfo/$(ID).metainfo.xml
	@$(refresh_icons)

uninstall:
	-systemctl --user disable --now gozcu.service gozcu-tray.service gozcu-guard.service
	rm -f $(DESTDIR)$(PREFIX)/bin/gozcu \
	  $(DESTDIR)$(PREFIX)/share/systemd/user/gozcu.service \
	  $(DESTDIR)$(PREFIX)/share/systemd/user/gozcu-tray.service \
	  $(DESTDIR)$(PREFIX)/share/systemd/user/gozcu-guard.service \
	  $(DESTDIR)$(PREFIX)/share/applications/$(ID).desktop \
	  $(DESTDIR)$(PREFIX)/share/icons/hicolor/scalable/apps/$(ID).svg \
	  $(DESTDIR)$(PREFIX)/share/icons/hicolor/symbolic/apps/$(ID)-symbolic.svg \
	  $(DESTDIR)$(PREFIX)/share/metainfo/$(ID).metainfo.xml
	@$(refresh_icons)

# --disable-rofiles-fuse: cargo writes to files that the cache links to.
flatpak:
	flatpak/cargo-sources.py > flatpak/cargo-sources.json
	cd flatpak && flatpak-builder --system --install --force-clean --disable-rofiles-fuse build-dir $(ID).yml

# The tarball for a GitHub release, made of what "make flatpak" has built: that binary fits the GNOME runtime.
VERSION = $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
DIST = gozcu-$(VERSION)-linux-$(shell uname -m)
dist:
	rm -rf target/$(DIST)
	mkdir -p target/$(DIST)
	cd flatpak/build-dir/files && cp -a --parents bin/gozcu libexec/gozcu-host share/applications share/metainfo \
	  share/icons/hicolor/*/apps/$(ID)*.svg $(CURDIR)/target/$(DIST)
	cp LICENSE target/$(DIST)
	tar -C target --owner=0 --group=0 --numeric-owner --sort=name -czf target/$(DIST).tar.gz $(DIST)

test:
	cargo test

.PHONY: build flatpak dist install uninstall test
