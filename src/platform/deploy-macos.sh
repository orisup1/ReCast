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

REPO_ROOT="$(CDPATH= cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SRC_BUNDLE="$REPO_ROOT/target/bundle/$APP_NAME"
DEST_BUNDLE="$INSTALL_DIR/$APP_NAME"
DEST_EXECUTABLE="$DEST_BUNDLE/Contents/MacOS/recast"

if [[ -e "$DEST_EXECUTABLE" ]] && ! command -v lsof >/dev/null; then
    echo "Cannot check for running ReCast. lsof must be available to upgrade $DEST_BUNDLE." >&2
    exit 1
fi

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

# TCC tracks the live process, so confirm the installed copy has exited before
# replacing its bundle. Match the executable file even for relative launches.
installed_processes() {
    [[ -e "$DEST_EXECUTABLE" ]] || return 0
    local listing status=0
    local pid_list=$'^[1-9][0-9]*(\n[1-9][0-9]*)*$'
    listing=$(lsof -nPt -a -d txt "$@" -- "$DEST_EXECUTABLE" 2>&1) || status=$?
    # lsof exits 1 for both an empty result and an inspection error.
    if [[ $status -eq 1 && -z "$listing" ]]; then
        return 0
    fi
    if [[ $status -ne 0 || ! $listing =~ $pid_list ]]; then
        echo "Cannot check for running ReCast with lsof (exit $status)." >&2
        if [[ -n "$listing" ]]; then
            printf '%s\n' "$listing" >&2
        fi
        return 1
    fi
    printf '%s\n' "$listing"
}
pids=$(installed_processes)
if [[ -n "$pids" ]]; then
    echo "==> Stopping the running ReCast"
    osascript -e 'on run argv' -e 'with timeout of 2 seconds' \
        -e 'tell application (item 1 of argv) to quit' \
        -e 'end timeout' -e 'end run' "$DEST_BUNDLE" >/dev/null 2>&1 || true
    sleep 1
    pids=$(installed_processes)
    if [[ -n "$pids" ]]; then
        while IFS= read -r pid; do
            still_running=$(installed_processes -p "$pid")
            if [[ -n "$still_running" ]]; then
                kill "$pid" 2>/dev/null || true
            fi
        done <<< "$pids"
        sleep 1
    fi
    pids=$(installed_processes)
    if [[ -n "$pids" ]]; then
        echo "ReCast is still running. Quit $DEST_BUNDLE before retrying." >&2
        exit 1
    fi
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
