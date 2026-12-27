# recast — build / install / deploy
#
# The binary is self-contained: dictionaries are embedded at compile time
# (prepared by build.rs, embedded in src/embedded.rs) so it can be invoked
# from any directory without a wrapper or environment variable.
#
# Common targets:
#   make              build (release)
#   make test         run unit and integration tests in parallel
#   make install      build + copy bin to $(BINDIR)
#   make deploy       clean + build + install
#   make service      install + register an OS autostart unit
#
# Branches on `uname -s`:
#   Linux  → systemd --user service
#   Darwin → launchd LaunchAgent plist
# For Windows, use deploy.ps1 next to this Makefile.

UNAME_S := $(shell uname -s)

ifeq ($(UNAME_S),Linux)
    OS_NAME := Linux
    SERVICE_TARGET := service-linux
    SERVICE_UNINSTALL_TARGET := service-uninstall-linux
    PERM_HINT_1 := Linux evdev access requires the 'input' group:
    PERM_HINT_2 := sudo usermod -aG input $$USER   # log out + back in
else ifeq ($(UNAME_S),Darwin)
    OS_NAME := macOS
    SERVICE_TARGET := service-macos
    SERVICE_UNINSTALL_TARGET := service-uninstall-macos
    PERM_HINT_1 := macOS needs the binary to be granted permissions:
    PERM_HINT_2 := "  System Settings → Privacy & Security → Accessibility"
else
    OS_NAME := $(UNAME_S)
    SERVICE_TARGET := service-unsupported
    SERVICE_UNINSTALL_TARGET := service-unsupported
    PERM_HINT_1 := Unsupported OS for the service target: $(UNAME_S)
    PERM_HINT_2 := "  (Windows users: run deploy.ps1 from PowerShell instead)"
endif

PREFIX ?= $(HOME)/.local
BINDIR := $(PREFIX)/bin

# XDG requires an absolute path. The dot keeps leading whitespace from turning
# a relative path into a match when checking the first word.
SYSTEMD_DIR  := $(if $(filter ./%,$(firstword .$(XDG_CONFIG_HOME))),$(XDG_CONFIG_HOME),$(HOME)/.config)/systemd/user
SYSTEMD_UNIT := $(SYSTEMD_DIR)/recast.service

# macOS service path
LAUNCHD_DIR   := $(HOME)/Library/LaunchAgents
LAUNCHD_LABEL := org.recast
LAUNCHD_PLIST := $(LAUNCHD_DIR)/$(LAUNCHD_LABEL).plist
LAUNCHD_LOG_DIR := $(HOME)/Library/Logs/ReCast

CARGO   ?= cargo
INSTALL ?= install

# Cargo.toml is the single source of the version. Everything that has to state
# it either reads CARGO_PKG_VERSION at compile time (all of src/) or is
# generated from this — nothing is typed twice, because the copy that is typed
# twice is the one that goes stale (the .app bundle said 1.0 for four
# releases). Anchored at the line start so the dependency versions below the
# [package] table can't match.
VERSION := $(shell sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)

# macOS .app bundle: generated build output; its Info.plist is generated so
# the version in it tracks the crate.
APP_BUNDLE := target/bundle/ReCast.app
APP_PLIST  := $(APP_BUNDLE)/Contents/Info.plist
APP_ZIP    := target/bundle/ReCast.app.zip
CODESIGN_ID ?= -
NOTARY_PROFILE ?= recast-notary

BIN_NAME := recast
BIN_SRC  := target/release/$(BIN_NAME)
BIN_DST  := $(BINDIR)/$(BIN_NAME)
export BINDIR BIN_DST SYSTEMD_DIR SYSTEMD_UNIT LAUNCHD_DIR LAUNCHD_PLIST LAUNCHD_LOG_DIR

# Cargo tracks source deletions, compiler flags, and build settings even when
# the existing binary is newer than all remaining source files.
SRC := force-cargo-build

# Normal builds use the checked-in tray icon, regardless of checkout timestamps.
tray-icon:
	@echo "Regenerating 32x32 transparent tray-icon.rgba..."
	@set -e; \
	  if ! command -v magick >/dev/null; then \
	    echo "ERROR: ImageMagick (magick) is required to regenerate the tray icon." >&2; exit 1; \
	  fi; \
	  staged=$$(mktemp assets/.recast-tray-icon.XXXXXXXX); \
	  trap 'rm -f "$$staged"' EXIT; \
	  trap 'exit 1' HUP INT TERM; \
	  magick -background none assets/banner-logo.svg -resize 32x32 -depth 8 "RGBA:$$staged"; \
	  if [ "$$(wc -c < "$$staged" | tr -d '[:space:]')" != 4096 ]; then \
	    echo "ERROR: Expected 4096 bytes of tray icon RGBA data." >&2; exit 1; \
	  fi; \
	  chmod 644 "$$staged"; \
	  mv -f "$$staged" assets/tray-icon.rgba

.PHONY: all build force-cargo-build clean rebuild install uninstall deploy run bench help \
	tray-icon version bundle bundle-plist sign dist notarize app \
	service service-uninstall \
	service-linux service-uninstall-linux \
	service-macos service-uninstall-macos \
	service-unsupported setup-input-group
.DEFAULT_GOAL := build

all: build

build: $(BIN_SRC)

$(BIN_SRC): $(SRC)
	$(CARGO) build --locked --release --target-dir target

clean:
	$(CARGO) clean --release --target-dir target

rebuild: clean
	$(MAKE) build

# Install the binary directly to $(BINDIR). No data dir, no wrapper:
# dictionaries are baked into the binary, so it runs identically no matter
# what cwd it is launched from.
install: $(BIN_SRC)
	@mkdir -p "$$BINDIR"
	@set -e; \
	  if [ -d "$$BIN_DST" ]; then \
	    echo "Cannot replace directory $$BIN_DST with the executable." >&2; exit 1; \
	  fi; \
	  staged=$$(mktemp "$$BINDIR/.recast-install.XXXXXXXX"); \
	  trap 'rm -f "$$staged"' EXIT; \
	  trap 'exit 1' HUP INT TERM; \
	  $(INSTALL) -m 755 "$(BIN_SRC)" "$$staged"; \
	  mv -f "$$staged" "$$BIN_DST"
	@echo
	@echo "Installed for $(OS_NAME):"
	@echo "  $$BIN_DST"
	@echo
	@echo "Make sure $$BINDIR is on your PATH, then run: $(BIN_NAME)"
	@echo "$(PERM_HINT_1)"
	@echo $(PERM_HINT_2)

uninstall:
	@rm -f "$$BIN_DST"
	@echo "Removed $$BIN_DST"

deploy: clean
	$(MAKE) install

run:
	$(CARGO) run --locked --release --target-dir target -- $(ARGS)

# Compile once with Cargo's normal job limit, then overlap the two suites.
# Keep Cargo in charge of executable paths and the test environment.
.PHONY: test test-unit test-integration
test:
	$(CARGO) test --locked --no-run
	$(MAKE) -j2 test-unit test-integration

test-unit:
	$(CARGO) test --locked --quiet --bin recast

test-integration:
	$(CARGO) test --locked --quiet --test '*'

# Stable, opt-in microbenchmarks. They print latency/throughput without making
# timing-sensitive assertions that would be unreliable on shared CI runners.
bench:
	$(CARGO) test benchmark_ --locked --release -- --ignored --nocapture --test-threads=1

# ─── service: dispatch to the OS-specific target ───────────────────────────
service: $(SERVICE_TARGET)
service-uninstall: $(SERVICE_UNINSTALL_TARGET)

# ─── Linux: systemd --user ────────────────────────────────────────────────
# graphical-session.target already orders its enabled services before itself.
service-linux: install
	$(MAKE) setup-input-group
	@mkdir -p "$$SYSTEMD_DIR"
	@set -e; \
	  if [ -d "$$SYSTEMD_UNIT" ]; then \
	    echo "Cannot replace directory $$SYSTEMD_UNIT with the service unit." >&2; exit 1; \
	  fi; \
	  staged=$$(mktemp "$$SYSTEMD_DIR/.recast-unit.XXXXXXXX"); \
	  trap 'rm -f "$$staged"' EXIT; \
	  trap 'exit 1' HUP INT TERM; \
	  case "$$BIN_DST" in /*) bin_path="$$BIN_DST";; *) bin_path="$$PWD/$$BIN_DST";; esac; \
	  unit_bin=$$(printf '%s' "$$bin_path" | sed 's/\\/\\\\/g; s/"/\\"/g; s/%/%%/g'); \
	  printf '%s\n' \
	  '[Unit]' \
	  'Description=recast keyboard layout corrector' \
	  'After=graphical-session-pre.target' \
	  'PartOf=graphical-session.target' \
	  '' \
	  '[Service]' \
	  'Type=simple' \
	  "ExecStart=\"$$unit_bin\"" \
	  'Restart=on-failure' \
	  'RestartSec=2' \
	  '' \
	  '[Install]' \
	  'WantedBy=graphical-session.target' \
	  > "$$staged"; \
	  chmod 644 "$$staged"; \
	  mv -f "$$staged" "$$SYSTEMD_UNIT"
	systemctl --user daemon-reload
	systemctl --user enable recast.service
	systemctl --user restart recast.service
	@echo
	@echo "systemd --user service installed and started."
	@echo "  status: systemctl --user status recast"
	@echo "  logs:   journalctl --user -u recast -f"

setup-input-group:
	@echo "Checking for 'input' group membership..."
	@set -e; \
	  account=$$(id -un); \
	  groups=$$(id -nG "$$account"); \
	  case " $$groups " in \
	    *" input "*) echo "User $$account is already in the 'input' group." ;; \
	    *) echo "Adding $$account to the 'input' group (requires sudo)..."; \
	       sudo usermod -aG input -- "$$account"; \
	       echo "Added $$account to 'input' group. Please log out and back in for changes to take effect." ;; \
	  esac

service-uninstall-linux:
	@set -e; \
	  if [ ! -e "$$SYSTEMD_UNIT" ] && [ ! -L "$$SYSTEMD_UNIT" ]; then \
	    echo "No ReCast service unit found at $$SYSTEMD_UNIT."; exit 0; \
	  fi; \
	  systemctl --user stop recast.service; \
	  systemctl --user disable recast.service; \
	  rm -f "$$SYSTEMD_UNIT"; \
	  systemctl --user daemon-reload; \
	  echo "systemd --user service stopped and removed"

# ─── macOS: launchd LaunchAgent ───────────────────────────────────────────
# An absent job (113) allows a first install. The GUI domain must exist.
service-macos: install
	@mkdir -p "$$LAUNCHD_DIR" "$$LAUNCHD_LOG_DIR"
	@set -e; \
	  if [ -d "$$LAUNCHD_PLIST" ]; then \
	    echo "Cannot replace directory $$LAUNCHD_PLIST with the LaunchAgent." >&2; exit 1; \
	  fi; \
	  staged=$$(mktemp -d "$$LAUNCHD_DIR/.recast-agent.XXXXXXXX"); \
	  previous="$$staged/previous.plist"; \
	  restore=0; stopped=0; \
	  cleanup() { \
	    if [ "$$restore" -eq 1 ]; then \
	      if [ -e "$$previous" ] || [ -L "$$previous" ]; then \
	        if [ -d "$$LAUNCHD_PLIST" ] || ! mv -f "$$previous" "$$LAUNCHD_PLIST"; then \
	          echo "Could not restore the previous LaunchAgent plist from $$previous." >&2; return; \
	        fi; \
	        if [ "$$stopped" -eq 1 ] && ! launchctl bootstrap "$$domain" "$$LAUNCHD_PLIST"; then \
	          echo "Could not restart the previous LaunchAgent $$service." >&2; \
	        fi; \
	      elif ! rm -f "$$LAUNCHD_PLIST"; then \
	        echo "Could not remove the failed LaunchAgent plist at $$LAUNCHD_PLIST." >&2; \
	      elif [ "$$stopped" -eq 1 ]; then \
	        echo "Could not restart the previous LaunchAgent $$service without its plist." >&2; \
	      fi; \
	    fi; \
	    rm -rf "$$staged"; \
	  }; \
	  trap cleanup EXIT; \
	  trap 'exit 1' HUP INT TERM; \
	  case "$$BIN_DST" in /*) bin_path="$$BIN_DST";; *) bin_path="$$PWD/$$BIN_DST";; esac; \
	  xml_bin=$$(printf '%s' "$$bin_path" | sed 's/&/\&amp;/g; s/</\&lt;/g; s/>/\&gt;/g'); \
	  xml_logs=$$(printf '%s' "$$LAUNCHD_LOG_DIR" | sed 's/&/\&amp;/g; s/</\&lt;/g; s/>/\&gt;/g'); \
	  printf '%s\n' \
	  '<?xml version="1.0" encoding="UTF-8"?>' \
	  '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">' \
	  '<plist version="1.0">' \
	  '<dict>' \
	  '    <key>Label</key><string>$(LAUNCHD_LABEL)</string>' \
	  '    <key>ProgramArguments</key>' \
	  '    <array>' \
	  "        <string>$$xml_bin</string>" \
	  '    </array>' \
	  '    <key>RunAtLoad</key><true/>' \
	  '    <key>KeepAlive</key><true/>' \
	  "    <key>StandardOutPath</key><string>$$xml_logs/recast.out.log</string>" \
	  "    <key>StandardErrorPath</key><string>$$xml_logs/recast.err.log</string>" \
	  '</dict>' \
	  '</plist>' \
	  > "$$staged/recast.plist"; \
	  chmod 644 "$$staged/recast.plist"; \
	  if [ -f "$$LAUNCHD_PLIST" ] || [ -L "$$LAUNCHD_PLIST" ]; then \
	    cp -pP "$$LAUNCHD_PLIST" "$$previous"; \
	  elif [ -e "$$LAUNCHD_PLIST" ]; then \
	    echo "Cannot back up non-file LaunchAgent plist $$LAUNCHD_PLIST." >&2; exit 1; \
	  fi; \
	  domain="gui/$$(id -u)"; \
	  service="$$domain/$(LAUNCHD_LABEL)"; \
	  status=0; \
	  launchctl print "$$service" >/dev/null 2>&1 || status=$$?; \
	  case "$$status" in \
	    0) launchctl bootout "$$service"; stopped=1 ;; \
	    113) ;; \
	    *) echo "Could not inspect LaunchAgent $$service (launchctl exited $$status)." >&2; exit "$$status" ;; \
	  esac; \
	  restore=1; \
	  mv -f "$$staged/recast.plist" "$$LAUNCHD_PLIST"; \
	  launchctl enable "$$service"; \
	  launchctl bootstrap "$$domain" "$$LAUNCHD_PLIST"; \
	  restore=0
	@echo
	@echo "launchd LaunchAgent installed."
	@echo "  plist:  $$LAUNCHD_PLIST"
	@echo "  status: launchctl list | grep $(LAUNCHD_LABEL)"
	@echo "  logs:   tail -f \"$$LAUNCHD_LOG_DIR/recast.err.log\""

# `launchctl print` returns 112 for a missing domain and 113 for a missing job.
service-uninstall-macos:
	@set -e; \
	  service="gui/$$(id -u)/$(LAUNCHD_LABEL)"; \
	  status=0; \
	  launchctl print "$$service" >/dev/null 2>&1 || status=$$?; \
	  case "$$status" in \
	    0) launchctl bootout "$$service" ;; \
	    112|113) ;; \
	    *) echo "Could not inspect LaunchAgent $$service (launchctl exited $$status)." >&2; exit "$$status" ;; \
	  esac; \
	  rm -f "$$LAUNCHD_PLIST"; \
	  echo "launchd LaunchAgent stopped and removed"

service-unsupported:
	@echo "Service target is not supported on $(OS_NAME)." >&2
	@echo "Windows users: run deploy.ps1 -Target service from PowerShell." >&2
	@exit 1

version:
	@echo $(VERSION)

# Assemble a fresh .app from source. `CODESIGN_ID=-` is an ad-hoc local
# signature; release automation supplies a Developer ID identity instead.
bundle: build bundle-plist
	@mkdir -p $(APP_BUNDLE)/Contents/MacOS $(APP_BUNDLE)/Contents/Resources
	$(INSTALL) -m 755 $(BIN_SRC) $(APP_BUNDLE)/Contents/MacOS/recast
	$(INSTALL) -m 644 assets/recast.icns $(APP_BUNDLE)/Contents/Resources/AppIcon.icns
	cat LICENSE licenses/*.txt licenses/*.tsv > $(APP_BUNDLE)/Contents/Resources/LICENSES.txt
	$(MAKE) sign

sign:
	codesign --force --deep --sign "$(CODESIGN_ID)" \
		$(if $(filter -,$(CODESIGN_ID)),--timestamp=none,--options runtime --timestamp) \
		$(APP_BUNDLE)
	codesign --verify --deep --strict $(APP_BUNDLE)

# `ditto` preserves the signature, executable bit, and macOS metadata.
dist: bundle
	@set -e; \
	  if [ -d "$(APP_ZIP)" ]; then \
	    echo "Cannot replace directory $(APP_ZIP) with the archive." >&2; exit 1; \
	  fi; \
	  staged=$$(mktemp -d "$$(dirname "$(APP_ZIP)")/.recast-dist.XXXXXXXX"); \
	  trap 'rm -rf "$$staged"' EXIT; \
	  trap 'exit 1' HUP INT TERM; \
	  ditto -c -k --sequesterRsrc --keepParent "$(APP_BUNDLE)" "$$staged/ReCast.app.zip"; \
	  mv -f "$$staged/ReCast.app.zip" "$(APP_ZIP)"

# Store credentials first with:
# xcrun notarytool store-credentials $(NOTARY_PROFILE) ...
notarize:
	@if [ -z "$(CODESIGN_ID)" ] || [ "$(CODESIGN_ID)" = "-" ]; then \
		echo "CODESIGN_ID must be a Developer ID Application identity" >&2; exit 1; \
	fi
	@if [ -d "$(APP_ZIP)" ]; then \
		echo "Cannot replace directory $(APP_ZIP) with the archive." >&2; exit 1; \
	fi
	$(MAKE) bundle
	@set -e; \
	  staged=$$(mktemp -d "$$(dirname "$(APP_ZIP)")/.recast-notary.XXXXXXXX"); \
	  trap 'rm -rf "$$staged"' EXIT; \
	  trap 'exit 1' HUP INT TERM; \
	  ditto -c -k --sequesterRsrc --keepParent "$(APP_BUNDLE)" "$$staged/submission.zip"; \
	  xcrun notarytool submit "$$staged/submission.zip" --keychain-profile "$(NOTARY_PROFILE)" --wait; \
	  xcrun stapler staple "$(APP_BUNDLE)"; \
	  xcrun stapler validate "$(APP_BUNDLE)"; \
	  ditto -c -k --sequesterRsrc --keepParent "$(APP_BUNDLE)" "$$staged/ReCast.app.zip"; \
	  mv -f "$$staged/ReCast.app.zip" "$(APP_ZIP)"

# macOS .app: build, restage the bundle in target/bundle/, install it to /Applications
# and reset the TCC grants (macOS keys Input Monitoring and Accessibility to a
# bundle's signature, so a replaced executable keeps a ticked box and receives
# nothing). The script refuses to run anywhere but Darwin.
app:
	@src/platform/deploy-macos.sh

# Rewrite the .app bundle's Info.plist from Cargo.toml. Run it after a version
# bump — or before assembling the macOS artifact — so the bundle
# reports the version the binary inside it was built from.
bundle-plist:
	@mkdir -p $(dir $(APP_PLIST))
	@printf '%s\n' \
	  '<?xml version="1.0" encoding="UTF-8"?>' \
	  '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">' \
	  '<plist version="1.0">' \
	  '<dict>' \
	  '    <key>CFBundleName</key><string>ReCast</string>' \
	  '    <key>CFBundleDisplayName</key><string>ReCast</string>' \
	  '    <key>CFBundleIdentifier</key><string>com.recast.app</string>' \
	  '    <key>CFBundleExecutable</key><string>recast</string>' \
	  '    <key>CFBundleIconFile</key><string>AppIcon</string>' \
	  '    <key>CFBundlePackageType</key><string>APPL</string>' \
	  '    <key>CFBundleVersion</key><string>$(VERSION)</string>' \
	  '    <key>CFBundleShortVersionString</key><string>$(VERSION)</string>' \
	  '    <key>LSMinimumSystemVersion</key><string>11.0</string>' \
	  '    <key>LSUIElement</key><true/>' \
	  '    <key>NSHighResolutionCapable</key><true/>' \
	  '</dict>' \
	  '</plist>' \
	  > $(APP_PLIST)
	@echo "$(APP_PLIST) → $(VERSION)"

help:
	@echo "recast Makefile (host OS detected as: $(OS_NAME))"
	@echo
	@echo "Targets:"
	@echo "  build              cargo build --locked --release (default)"
	@echo "  clean              remove Cargo release build output"
	@echo "  rebuild            clean + build"
	@echo "  install            build + copy bin to \$$BINDIR"
	@echo "  uninstall          remove installed bin"
	@echo "  deploy             clean + build + install"
	@echo "  service            install + register OS autostart unit"
	@echo "  service-uninstall  remove autostart unit"
	@echo "  run                cargo run --locked --release (use ARGS=... for flags)"
	@echo "  test               run unit and integration tests in parallel"
	@echo "  omega-stress       run structured tokens, spelling bounds and Impossible Minutes"
	@echo "  impossible-minute  replay 2,048 seeded bilingual typing sessions"
	@echo "  bench              run ignored correction/completion microbenchmarks"
	@echo "  version            print the version from Cargo.toml"
	@echo "  bundle-plist       regenerate the .app Info.plist from that version"
	@echo "  bundle             assemble and sign target/bundle/ReCast.app"
	@echo "  sign               sign the assembled app (CODESIGN_ID=- by default)"
	@echo "  dist               package the app with ditto"
	@echo "  notarize           notarize and staple dist (requires real signing)"
	@echo "  app                macOS: build + install ReCast.app to /Applications"
	@echo "  tray-icon          regenerate assets/tray-icon.rgba from the SVG"
	@echo
	@echo "Variables:"
	@echo "  PREFIX             install root (default: \$$HOME/.local)"
	@echo "  CARGO              cargo command (default: cargo)"
	@echo "  INSTALL            install command (default: install)"
	@echo
	@echo "Current values:"
	@echo "  PREFIX  = $(PREFIX)"
	@echo "  BINDIR  = $(BINDIR)"
	@echo "  BIN_DST = $(BIN_DST)"
	@echo
	@echo "The binary is self-contained — dictionaries are embedded at"
	@echo "compile time, so it runs identically from any working directory."
	@echo "For Windows: use deploy.ps1 (PowerShell)."

.PHONY: calibrate
calibrate:
	$(CARGO) test --locked --release --bin recast dictionary::calibration::calibration_report -- --exact --ignored --nocapture --test-threads=1

.PHONY: impossible-minute
impossible-minute:
	$(CARGO) test --locked --release --bin recast impossible_minute_stress -- --ignored --nocapture --test-threads=1

.PHONY: omega-stress
omega-stress:
	$(CARGO) test --locked --release --bin recast -- omega_structured_tokens omega_alignment_stress impossible_minute_stress --ignored --nocapture --test-threads=1
