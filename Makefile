UUID = refit@mo4tal.dev
EXT_DIR = extension
BUILD_DIR = build
ZIP_FILE = $(BUILD_DIR)/$(UUID).shell-extension.zip
CARGO_FLAGS ?=

.PHONY: all build schemas locales check-ego test pack-ego verify-all install install-companion-user install-extension install-root-helper uninstall clean

all: schemas locales test check-ego

build: pack-ego
	cargo build $(CARGO_FLAGS) --release --workspace

install: build install-companion-user install-extension

install-companion-user:
	install -Dm755 target/release/refitd "$(HOME)/.local/bin/refitd"
	install -Dm755 target/release/refit-gui "$(HOME)/.local/bin/refit-gui"
	install -Dm755 target/release/refit-tui "$(HOME)/.local/bin/refit-tui"
	mkdir -p "$(HOME)/.local/share/dbus-1/services" "$(HOME)/.local/share/applications"
	printf '[D-BUS Service]\nName=dev.mo4tal.Refit\nExec=%s/.local/bin/refitd\n' "$(HOME)" > "$(HOME)/.local/share/dbus-1/services/dev.mo4tal.Refit.service"
	rm -f "$(HOME)/.local/share/applications/dev.mo4tal.Refit.desktop"
	install -Dm644 packaging/desktop/dev.mo4tal.Refit.Gui.desktop "$(HOME)/.local/share/applications/dev.mo4tal.Refit.Gui.desktop"
	install -Dm644 packaging/icons/hicolor/scalable/apps/dev.mo4tal.Refit.Gui.svg "$(HOME)/.local/share/icons/hicolor/scalable/apps/dev.mo4tal.Refit.Gui.svg"
	install -Dm644 packaging/icons/hicolor/symbolic/apps/dev.mo4tal.Refit.Gui-symbolic.svg "$(HOME)/.local/share/icons/hicolor/symbolic/apps/dev.mo4tal.Refit.Gui-symbolic.svg"
	gtk-update-icon-cache -f -t "$(HOME)/.local/share/icons/hicolor" || true
	update-desktop-database "$(HOME)/.local/share/applications" || true

install-extension: pack-ego
	gnome-extensions install --force "$(ZIP_FILE)"

install-root-helper:
	install -Dm755 target/release/refit-helper /usr/local/libexec/refit-helper
	install -Dm644 packaging/polkit/dev.mo4tal.Refit.policy /usr/share/polkit-1/actions/dev.mo4tal.Refit.policy

uninstall:
	rm -f "$(HOME)/.local/bin/refitd" "$(HOME)/.local/bin/refit-gui" "$(HOME)/.local/bin/refit-tui"
	rm -f "$(HOME)/.local/share/dbus-1/services/dev.mo4tal.Refit.service"
	rm -f "$(HOME)/.local/share/applications/dev.mo4tal.Refit.Gui.desktop"
	rm -f "$(HOME)/.local/share/icons/hicolor/scalable/apps/dev.mo4tal.Refit.Gui.svg"
	rm -f "$(HOME)/.local/share/icons/hicolor/symbolic/apps/dev.mo4tal.Refit.Gui-symbolic.svg"
	gtk-update-icon-cache -f -t "$(HOME)/.local/share/icons/hicolor" || true
	gnome-extensions uninstall "$(UUID)" || true

verify-all: all pack-ego
	cargo test $(CARGO_FLAGS) --workspace
	cargo build $(CARGO_FLAGS) --release --workspace
	./target/release/refit-helper --self-test
	./target/release/refit-tui --smoke-test
	NO_COLOR=1 ./target/release/refit-tui --smoke-test

schemas:
	glib-compile-schemas $(EXT_DIR)/schemas

locales:
	mkdir -p $(EXT_DIR)/locale/tr/LC_MESSAGES
	msgfmt -o $(EXT_DIR)/locale/tr/LC_MESSAGES/refit.mo $(EXT_DIR)/po/tr.po

test:
	gjs -m tests/test_core.js

check-ego:
	python3 tests/check_ego.py $(EXT_DIR)

pack-ego: schemas locales check-ego
	mkdir -p $(BUILD_DIR)
	rm -f $(ZIP_FILE)
	cd $(EXT_DIR) && zip -r ../$(ZIP_FILE) \
		metadata.json extension.js prefs.js stylesheet.css \
		lib/ schemas/gschemas.compiled schemas/*.xml icons/ locale/

clean:
	rm -rf $(BUILD_DIR) $(EXT_DIR)/schemas/gschemas.compiled $(EXT_DIR)/locale
