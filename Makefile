PREFIX ?= $(HOME)/.local
ID = io.github.erenseymen.gozcu

build:
	cargo build --release

# Copies an existing build, so that "sudo make install" never compiles as root.
install:
	install -Dm755 target/release/gozcu $(DESTDIR)$(PREFIX)/bin/gozcu
	install -Dm644 data/$(ID).desktop $(DESTDIR)$(PREFIX)/share/applications/$(ID).desktop
	sed -i 's|^Exec=.*|Exec=$(PREFIX)/bin/gozcu|' $(DESTDIR)$(PREFIX)/share/applications/$(ID).desktop
	install -Dm644 data/gozcu.service $(DESTDIR)$(PREFIX)/share/systemd/user/gozcu.service
	sed -i 's|^ExecStart=gozcu|ExecStart=$(PREFIX)/bin/gozcu|' $(DESTDIR)$(PREFIX)/share/systemd/user/gozcu.service
	install -Dm644 data/$(ID).svg $(DESTDIR)$(PREFIX)/share/icons/hicolor/scalable/apps/$(ID).svg
	install -Dm644 data/$(ID)-symbolic.svg $(DESTDIR)$(PREFIX)/share/icons/hicolor/symbolic/apps/$(ID)-symbolic.svg
	install -Dm644 data/$(ID).metainfo.xml $(DESTDIR)$(PREFIX)/share/metainfo/$(ID).metainfo.xml

uninstall:
	-systemctl --user disable --now gozcu.service
	rm -f $(DESTDIR)$(PREFIX)/bin/gozcu \
	  $(DESTDIR)$(PREFIX)/share/systemd/user/gozcu.service \
	  $(DESTDIR)$(PREFIX)/share/applications/$(ID).desktop \
	  $(DESTDIR)$(PREFIX)/share/icons/hicolor/scalable/apps/$(ID).svg \
	  $(DESTDIR)$(PREFIX)/share/icons/hicolor/symbolic/apps/$(ID)-symbolic.svg \
	  $(DESTDIR)$(PREFIX)/share/metainfo/$(ID).metainfo.xml

test:
	cargo test

.PHONY: build install uninstall test
