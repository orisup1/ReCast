#!/usr/bin/env bash
#
# Build ReCast and install it into /Applications as a .app bundle.
#
# The bundle in target/bundle/ is scratch space, not a committed artifact: `make bundle`
# assembles it from the release binary, an Info.plist generated from Cargo.toml
# and assets/recast.icns. This script builds it and puts the result where macOS
# expects to find it.
#
# The tccutil reset lets users grant Accessibility to the newly signed bundle.
#
# Run it from anywhere; paths are resolved from the script's own location.

set -euo pipefail

BUNDLE_ID="com.recast.app"
APP_NAME="ReCast.app"
INSTALL_DIR="/Applications"

# ─── 1. macOS only ───────────────────────────────────────────────────────────
# Everything below this line is Darwin-specific: the .app layout, ditto,
# tccutil. On anything else there is nothing to do but say so.
if [[ "$(uname -s)" != "Darwin" ]]; then
    echo "This script only does anything on macOS (found $(uname -s))." >&2
    echo "  Linux:   make install" >&2
    echo "  Windows: deploy.ps1" >&2
    exit 1
fi

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SRC_BUNDLE="$REPO_ROOT/target/bundle/$APP_NAME"
DEST_BUNDLE="$INSTALL_DIR/$APP_NAME"

# ─── 2. Build the bundle ─────────────────────────────────────────────────────
# `make bundle` builds the release binary and assembles the whole .app around
# it — executable, Info.plist, icon. Nothing here assumes target/bundle/ already holds
# anything, because since the binaries were untracked it usually does not.
echo "==> Building (release) and assembling the bundle"
make -C "$REPO_ROOT" bundle

# ─── 3. Install the bundle ───────────────────────────────────────────────────
# /Applications is group-writable by admins on most machines but not all, so
# fall back to sudo rather than failing halfway through with a copied binary and
# no installed app.
SUDO=""
if [[ ! -w "$INSTALL_DIR" ]]; then
    echo "==> $INSTALL_DIR is not writable; using sudo"
    SUDO="sudo"
fi

# Stage on the destination volume so copy or signature failures leave the
# installed app intact. Keep the previous bundle until the move succeeds.
STAGING="$($SUDO mktemp -d "$INSTALL_DIR/.recast-install.XXXXXXXX")"
STAGED_BUNDLE="$STAGING/$APP_NAME"
PREVIOUS_BUNDLE="$STAGING/previous.app"
cleanup() {
    if $SUDO test -e "$PREVIOUS_BUNDLE" || $SUDO test -L "$PREVIOUS_BUNDLE"; then
        if [[ ! -e "$DEST_BUNDLE" && ! -L "$DEST_BUNDLE" ]]; then
            if ! $SUDO mv "$PREVIOUS_BUNDLE" "$DEST_BUNDLE"; then
                echo "Could not restore the previous bundle from $PREVIOUS_BUNDLE." >&2
                return
            fi
        fi
    fi
    $SUDO rm -rf "$STAGING"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

$SUDO ditto "$SRC_BUNDLE" "$STAGED_BUNDLE"
# A source archive can carry quarantine onto the locally built bundle.
$SUDO xattr -dr com.apple.quarantine "$STAGED_BUNDLE" 2>/dev/null || true
$SUDO test -x "$STAGED_BUNDLE/Contents/MacOS/recast"
$SUDO codesign --verify --deep --strict "$STAGED_BUNDLE"

# A running copy holds its own executable open, and TCC keeps bookkeeping for a
# live process. Stop it before the files move under it. `quit` first because
# ReCast is an LSUIElement with no window to close politely otherwise; the
# pkill is for the case where it is wedged or was never registered.
if pgrep -f "$INSTALL_DIR/$APP_NAME" >/dev/null 2>&1; then
    echo "==> Stopping the running ReCast"
    osascript -e 'quit app "ReCast"' >/dev/null 2>&1 || true
    sleep 1
    pkill -f "$INSTALL_DIR/$APP_NAME" >/dev/null 2>&1 || true
fi

echo "==> Installing to $DEST_BUNDLE"
if [[ -e "$DEST_BUNDLE" || -L "$DEST_BUNDLE" ]]; then
    $SUDO mv "$DEST_BUNDLE" "$PREVIOUS_BUNDLE"
fi
$SUDO mv "$STAGED_BUNDLE" "$DEST_BUNDLE"

# ─── 4. Reset the privacy grants ─────────────────────────────────────────────
# Non-fatal: tccutil exits non-zero when the bundle id has no records yet, which
# is exactly the state a first install is in and is not a problem.
echo "==> Resetting privacy permissions for $BUNDLE_ID"
if ! tccutil reset Accessibility "$BUNDLE_ID"; then
    echo "    (nothing to reset — first install, or the id was never registered)"
fi

echo
echo "Installed: $DEST_BUNDLE"
echo "Launch ReCast and follow setup to grant Accessibility access and enable"
echo "English and Hebrew keyboards. Quit and reopen if permission changes require it."
