PREFIX ?= $(HOME)/.local
ID = io.github.erenseymen.gozcu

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

# --disable-rofiles-fuse: cargo writes to files that the cache links to.
flatpak:
	flatpak/cargo-sources.py > flatpak/cargo-sources.json
	cd flatpak && flatpak-builder --system --install --force-clean --disable-rofiles-fuse build-dir $(ID).yml

test:
	cargo test

.PHONY: build flatpak install uninstall test
