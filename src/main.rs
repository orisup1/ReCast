// Release builds on Windows run as a GUI app (no console window) so launching
// from Explorer behaves like a normal menubar/tray app — parity with macOS,
// which already lives only in the menubar. Debug builds keep the console so
// `println!` diagnostics remain visible during development.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

// Startup ASCII-art banner: shown when launched from a terminal (tty), not
// when started by a background service / LaunchAgent whose stdout has no TTY.
mod banner;
#[cfg(test)]
mod benchmarks;
mod complete;
mod config;
mod daemon;
mod dictionary;
mod explain;
mod footprint;
#[cfg(target_os = "linux")]
mod gui;
mod instance;
mod intent;
mod keymap;
mod layout;
mod notify;
mod personal;
mod platform;
mod practice;
mod prefs;
mod review;
mod settings;
mod spell;
mod status;
mod timing;
mod types;
// The terminal dashboard is Linux/Windows only: on macOS the event tap owns the
// main run loop, so `--gui` is refused there and the whole module would be dead
// code — which is what it was, warning about itself on every macOS build.
#[cfg(not(target_os = "macos"))]
mod tui;

use crate::dictionary::{en_dict, he_dict};
use std::process;
use std::sync::Arc;

const HELP: &str = "\
recast — automatic English/Hebrew layout and spelling correction

Usage: recast [OPTIONS]

Options:
  -g, --gui         Run in the foreground with a terminal dashboard (TUI)
  -w, --window      Run in the foreground with a small control window
                    (Linux only)
  -s, --stop        Stop the running ReCast (Linux and macOS; on Windows,
                    quit it from the tray)
  -f, --foreground  Linux: don't daemonize (implied when run under systemd)
      --keep-others Don't stop instances that are already running (by default a
                    new ReCast replaces the old one — two at once correct every
                    word twice)
      --status      Show settings and the last automatic check without typed text
      --review      Review layout, spelling and spacing from stdin as TSV
      --review-apply FILE  Apply retained review rows to the original stdin
      --find-phrases  Suggest repeated phrases from stdin (UTF-8, up to 64 KiB)
      --rescue-apply FILE  Apply only retained preview rows to stdin
      --rescue-preview  List proposed layout edits from stdin as TSV
      --rescue      Fix likely wrong-layout words in mixed text from stdin
                    (UTF-8, up to 64 KiB). Write only the result to stdout.
      --complete WORD --layout en|he [--after-space] [--context 'prior visible words']
                    Show the first page of completion choices without typing
      --explain=--flag --layout en   Preview a literal command-line flag
      --explain WORD --layout en|he [--context 'prior visible words']
                    Preview one visible word using an explicit layout, then exit
                    (no keyboard capture, layout changes, or typing)
      --write-config  Write a commented config.toml with every setting in it
                    (never overwrites an existing one), then exit
      --export-personal-data DIR  Copy saved personal files to a new directory
      --clear-personal-data  Delete local personalization and rule statistics
                    files, then exit (stop ReCast first)
  -v, --version     Print the version and exit
  -h, --help        Show this help

Settings:
  Everything below can be set two ways: as the environment variable named
  here, or in <config dir>/recast/config.toml as `key = value` with the
  RECAST_ prefix dropped and the name lowercased — RECAST_SPELL_DIST is
  `spell_dist`. The environment wins where both are set. Run
  `recast --write-config` to get a commented file with all of them in it.

  A service manager starts ReCast on every platform and none of them pass
  the shell environment through, so the file is the one that works when
  ReCast is started the way it is meant to be.

  RECAST_DEBUG=1      Trace automatic decisions and delivery without word text
  RECAST_SPLIT=0      Disable automatic merged-word corrections
  RECAST_SMART_SELECTION=1  Rescue only likely wrong-layout words in selections
  RECAST_SHORT=0      Restrict short (≤3 char) switches to very common words
  RECAST_FREQ=0       Disable the homograph frequency tie-break
  RECAST_PREFER=      balanced (default), english, or hebrew. Require stronger
                      evidence before switching to the less-preferred language.
  RECAST_SPELL=0      Disable English and Hebrew spelling autocorrect
  RECAST_SPELL_MIN=n  Shortest word the autocorrect may fix (default 4)
  RECAST_SPELL_RANK=n Worst frequency rank a suggestion may have (default 75000)
  RECAST_SPELL_DIST=n Maximum edit distance, 0 to 3 (0 disables; default 3)
  RECAST_COMPLETE=0   Disable completion and abbreviations
  RECAST_PHRASE_COMPLETION=0  Omit common phrases from completion choices
  RECAST_COMPLETE_MIN=n  Shortest prefix that will be completed (default 2)
  RECAST_COMPLETE_RANK=n Worst frequency rank a completion may have (default 100000)
  RECAST_PERSONAL=1   Opt in to local word/correction/timing personalization;
                      off by default because its files can contain typed words
  RECAST_RULE_STATS=1 Save aggregate correction, undo, and completion-use counts;
                      off by default; no typed words or app names stored
  RECAST_EXCLUDE_APPS=  Comma-separated exact application IDs to leave alone:
                      Linux app_id/WM_CLASS, macOS bundle ID, Windows exe name.
                      Case-insensitive; unknown apps are skipped when set.
  RECAST_MANUAL_ONLY_APPS=  Exact app IDs where edits require a typing shortcut.
  RECAST_LAYOUT_ONLY_APPS=  Exact app IDs for layout correction only; spelling,
                      abbreviations, completion, and personalization are off there.
  RECAST_UNDO_SHORTCUT=  none (default), left_ctrl, or right_ctrl to add a
                      single Ctrl tap for undo in addition to the action shortcut.
  RECAST_ACTION_SHORTCUT=  Double-tap key: ctrl (default), left_ctrl, right_ctrl,
                      left_shift, right_shift, or none.
  RECAST_COMPLETION_SHORTCUT=  Single-tap key: right_shift (default), left_shift,
                      left_ctrl, right_ctrl, or none. Must not share another gesture.
  RECAST_CORRECTION_SHORTCUT=  Spelling suggestions: left_shift (default), right_shift,
                      left_ctrl, right_ctrl, or none. Must not share another gesture.
  RECAST_WAYLAND_INPUT=0 Disable fast Wayland input; use uinput keyboard replay.
  RECAST_DESKTOP_HELPER=0 Disable automatic Linux AT-SPI focus/suffix/selection support.
  RECAST_LAYOUT_BACKEND=  Linux: what drives the keyboard layout — hyprland,
                      sway, kde, gnome, x11 or none. Detected when unset;
                      --status prints what was chosen.

Injection timing (microseconds; only worth touching if corrections come out
scrambled, or if you want them faster and are willing to measure):
  RECAST_INJECT_PRESS_GAP=n     Key-down to key-up (macOS only)
  RECAST_INJECT_KEY_GAP=n       Between injected keys (macOS only)
  RECAST_INJECT_SETTLE=n        After the last event, before listening again
  RECAST_INJECT_HELD_TIMEOUT=n  Longest wait for you to lift a key being retyped
  RECAST_INJECT_TERM_TIMEOUT=n  Longest wait for you to lift space/enter (Linux);
                                the space after a correction cannot be typed
                                until you do
  RECAST_INJECT_HELD_POLL=n     How often those waits re-check
  RECAST_INJECT_DEVICE_SETTLE=n Injector device detection at startup (Linux)
  RECAST_INJECT_LAYOUT_CONFIRM=n  Longest wait for a layout switch to take
                                effect before the correction is given up on
  RECAST_INJECT_LAYOUT_POLL=n   How often that confirmation re-checks
  RECAST_INJECT_BATCH_GAP=n     Between writes of a correction (Linux); 0 sends
                                it as one write, which risks the kernel dropping
                                the end of long words

Auto-complete:
  Default shortcuts (change in Settings or config.toml):
  Tap Right Shift before or after Space to complete the tracked word.
  After Space, try good for good morning or תודה for תודה רבה.
  Save phrases in Settings > Word rules > Personal phrases. Type initials
  for three or more words and tap Right Shift before Space to look them up.
  macOS previews choices first: type or Space to accept; Enter cancels.
  Four choices, then your original text; keep tapping for the next page.
  Tracked trailing spaces survive every choice and undo.
  Abbreviations expand when a word is finished, and are offered by the
  first tap too; define them one per line as `abbr = expansion` in
  <config dir>/recast/abbrev.txt.

Spelling suggestions:
  Tap Left Shift before or after Space; tap again to cycle alternatives and
  return to your original text. Includes short and already valid words.
  A confident layout repair can also fix a typo in the other language.
  On macOS, type or press Space to accept the highlight. Enter cancels.
  Original is a no-op. The strip anchors to the caret or a single-line search field.
  Windows/Linux retain direct replacement cycling.
  This explicit gesture works when automatic spelling or completion is off.

Undo or convert (Ctrl tapped twice within half a second):
  Undo the latest correction, abbreviation expansion, or completion. If the last
  word was unchanged, convert it to the other layout, even for unknown words.
  Conversion works before or after Space; repeat to convert back without
  changing saved word exceptions. Extra spaces preserve undo. Supported native
  fields also preserve up to 32 following characters. Enter or cursor movement
  ends the gesture. Enter never triggers a rewrite.
  The optional single-Ctrl undo shortcut only restores corrections; it never unlists
  skipped words. Practice offers one-tap undo and shows any shortcut changes
  before you choose them. Shared bindings wait half a second for a double tap.
  Undo pauses automatic fixes for that word this session. Choose Resume word
  in Recent corrections to lift that pause. Shift + Space skips one fix.
  Select text in a supported editable field and double-tap Ctrl to convert
  its layout. Repeat to restore the original. Requires accessibility selection
  editing (Linux automatically tries its desktop helper); the clipboard is untouched.

Your files (<config dir>/recast/):
  config.toml `key = value` per line, everything under Settings above
  abbrev.txt  `abbr = expansion` per line
  phrases.txt one English or Hebrew phrase per line for explicit completion
  ignore.txt  skip spelling fixes for these words, one per line
  personal/   created with RECAST_PERSONAL=1 or RECAST_RULE_STATS=1;
              word files exist only with RECAST_PERSONAL=1
  Word lists are re-read within a couple of seconds of being edited;
  config.toml is read once, so a change to it takes a restart.";

fn read_sample() -> Result<String, String> {
    use platform::engine::MAX_SELECTION_BYTES;
    use std::io::{self, Read};

    let mut bytes = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_SELECTION_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Could not read stdin: {error}"))?;
    if bytes.len() > MAX_SELECTION_BYTES || bytes.contains(&0) {
        return Err("Expected up to 64 KiB of text without NUL characters.".into());
    }
    String::from_utf8(bytes).map_err(|_| "Expected UTF-8 text on stdin.".into())
}

fn find_phrases() -> Result<(), String> {
    use std::io::Write;
    let sample = read_sample()?;
    let report = complete::discovery::find(&sample, "")?;
    std::io::stdout()
        .lock()
        .write_all(report.as_bytes())
        .map_err(|error| format!("Could not write phrases: {error}"))
}

fn process_draft(command: &str, review: Option<&str>) -> Result<(), String> {
    use platform::engine::MAX_SELECTION_BYTES;
    use std::io::{self, Read, Write};

    let report = review
        .map(|path| {
            // Even a two-byte candidate has ample room for all TSV fields.
            let limit = MAX_SELECTION_BYTES * 32;
            let mut report = String::new();
            std::fs::File::open(path)
                .and_then(|file| file.take(limit as u64 + 1).read_to_string(&mut report))
                .map_err(|error| format!("Could not read review file: {error}"))?;
            if report.len() > limit {
                return Err("Review file exceeds 2 MiB.".to_owned());
            }
            Ok(report)
        })
        .transpose()?;
    let input = read_sample()?;
    let result = if matches!(command, "--review" | "--review-apply") {
        require_readable_config();
        config::Config::update_live(|cfg| *cfg = config::Config::from_env());
        review::command(input, report.as_deref())?
    } else {
        let (size, result) = if command == "--rescue-preview" {
            dictionary::rescue::preview(&input)
        } else {
            let result = match report {
                Some(report) => dictionary::rescue::apply_review(&input, &report)?,
                None => dictionary::rescue::convert(&input),
            };
            (result.len(), result)
        };
        if size > MAX_SELECTION_BYTES {
            return Err("Rescued text exceeds the 64 KiB selection limit.".into());
        }
        result
    };
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(result.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|error| format!("Could not write output: {error}"))
}

fn main() {
    // Windows release builds run as a GUI-subsystem app with no console, so
    // reattach the launching terminal's console first — otherwise stdout is not
    // a TTY and the banner never prints. No-op without a parent console.
    #[cfg(target_os = "windows")]
    platform::windows::attach_parent_console();

    let Ok(args) = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect::<Result<Vec<_>, _>>()
    else {
        eprintln!("Command-line arguments must be valid Unicode.");
        process::exit(2);
    };
    if args.iter().any(|arg| arg == "--export-personal-data") {
        match args.as_slice() {
            [flag, path]
                if flag == "--export-personal-data"
                    && !path.is_empty()
                    && !path.starts_with('-') =>
            {
                match personal::export_data(std::path::Path::new(path)) {
                    Ok(0) => println!("No saved personal data to export."),
                    Ok(count) => println!("Exported {count} saved personal files to {path}."),
                    Err(error) => {
                        eprintln!("Personal data export failed. Use a new directory. {error}");
                        process::exit(1);
                    }
                }
                return;
            }
            _ => {
                eprintln!("Usage: recast --export-personal-data NEW_DIRECTORY");
                process::exit(2);
            }
        }
    }
    if args.iter().any(|arg| {
        arg.starts_with("--explain=")
            || arg.starts_with("--complete=")
            || matches!(
                arg.as_str(),
                "--explain" | "--complete" | "--after-space" | "--layout" | "--context"
            )
    }) {
        if let Err(error) = explain::run(&args) {
            eprintln!("{error}");
            process::exit(2);
        }
        return;
    }
    if let Some(action) = args
        .iter()
        .find(|arg| matches!(arg.as_str(), "--rescue-apply" | "--review-apply"))
    {
        match args.as_slice() {
            [flag, path] if flag == action && !path.is_empty() && !path.starts_with('-') => {
                if let Err(error) = process_draft(flag, Some(path)) {
                    eprintln!("{error}");
                    process::exit(1);
                }
                return;
            }
            _ => {
                eprintln!("Usage: recast {action} FILE < original.txt");
                process::exit(2);
            }
        }
    }
    if args.len() > 1 {
        if let Some(command) = args.iter().find(|arg| {
            matches!(
                arg.as_str(),
                "-s" | "--stop"
                    | "--find-phrases"
                    | "--review"
                    | "--rescue"
                    | "--rescue-preview"
                    | "--status"
                    | "--write-config"
                    | "--clear-personal-data"
                    | "-v"
                    | "-V"
                    | "--version"
                    | "-h"
                    | "--help"
            )
        }) {
            eprintln!("Use {command} without other options.");
            process::exit(2);
        }
    }
    let mut with_gui = false;
    let mut with_window = false;
    let mut with_kill = false;
    let mut with_foreground = false;
    let mut keep_others = false;
    for arg in &args {
        match arg.as_str() {
            "-g" | "--gui" => with_gui = true,
            "-w" | "--window" => with_window = true,
            "-s" | "--stop" => with_kill = true,
            "-f" | "--foreground" => with_foreground = true,
            "--keep-others" => keep_others = true,
            "--find-phrases" => {
                if let Err(error) = find_phrases() {
                    eprintln!("{error}");
                    process::exit(1);
                }
                return;
            }
            "--rescue" | "--rescue-preview" | "--review" => {
                if let Err(error) = process_draft(arg, None) {
                    eprintln!("{error}");
                    process::exit(1);
                }
                return;
            }
            "--status" => {
                status::print();
                return;
            }
            "--write-config" => {
                match settings::write_sample() {
                    Ok(path) => {
                        println!("Wrote {}", path.display());
                        println!("Every setting is in there, commented out, showing its default.");
                    }
                    Err(why) => {
                        eprintln!("{why}");
                        process::exit(1);
                    }
                }
                return;
            }
            "--clear-personal-data" => {
                match personal::clear_data() {
                    Ok(Some(path)) => println!("Cleared personal data from {}.", path.display()),
                    Ok(None) => println!("No personal data directory is available on this OS."),
                    Err(why) => {
                        eprintln!("Failed to clear personal data: {why}");
                        process::exit(1);
                    }
                }
                return;
            }
            "-v" | "-V" | "--version" => {
                println!("recast {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "-h" | "--help" => {
                println!("{HELP}");
                return;
            }
            other => {
                eprintln!("Unknown option: {other}\n\n{HELP}");
                process::exit(2);
            }
        }
    }

    if with_kill {
        match daemon::stop_daemon() {
            Ok(daemon::Stopped::Signalled(pid)) => {
                println!("Stopped ReCast (pid {pid}).");
            }
            Ok(daemon::Stopped::Stale) => {
                println!("ReCast is not running — cleared a stale pidfile.");
            }
            Ok(daemon::Stopped::NotRunning) => {
                println!("ReCast is not running.");
            }
            // Not an error the user made, but not a stop either: say which it
            // is and how to actually do it here.
            Ok(daemon::Stopped::Unsupported(how)) => {
                eprintln!("--stop is not supported on this platform.");
                eprintln!("To stop it: {how}");
                process::exit(1);
            }
            Err(e) => {
                eprintln!("Failed to stop ReCast: {e}");
                process::exit(1);
            }
        }
        return;
    }

    let uses_dashboard = cfg!(any(target_os = "linux", target_os = "windows"))
        && with_gui
        && !(cfg!(target_os = "linux") && with_window);
    if uses_dashboard && !banner::ran_from_terminal() {
        eprintln!("--gui requires an interactive terminal.");
        process::exit(1);
    }
    require_readable_config();
    if !uses_dashboard && banner::ran_from_terminal() {
        banner::print_logo(args.is_empty());
    }

    #[cfg(target_os = "linux")]
    let injector = platform::linux::preflight().unwrap_or_else(|problem| {
        eprintln!("{problem}");
        process::exit(1);
    });
    #[cfg(target_os = "macos")]
    if !platform::macos::setup_guidance() {
        return;
    }

    // Before capture starts: an old instance still holding
    // its injector and its device threads would correct every word alongside
    // this one. `--keep-others` is for the rare deliberate second copy.
    if !keep_others {
        clear_the_way();
    }

    // Every complaint the settings raise is about something the user wrote and
    // ReCast could not use. Printed here rather than only under `--status`,
    // because a daemon launched at login is one nobody runs `--status` on until
    // they have already spent a while wondering why their setting did nothing.
    for complaint in
        settings::complaints(config::NUMERIC_KEYS, config::BOOLEAN_KEYS, config::ALL_KEYS)
    {
        eprintln!("Warning: {complaint}");
    }

    let cfg = config::Config::from_env();
    let en = en_dict();
    let he = he_dict();
    // The switch is remembered across restarts: someone who turned correction
    // off should not have it turned back on for them by a reboot.
    let enabled = prefs::load_enabled();
    if !enabled {
        println!("Correction is off. Enable it in Settings or the terminal dashboard.");
    }
    let control = Arc::new(types::AppControl::new_with_config_and_state(cfg, enabled));

    #[cfg(not(target_os = "linux"))]
    if with_window {
        eprintln!("--window is Linux-only; ignoring (use the tray menu instead).");
    }
    #[cfg(not(target_os = "linux"))]
    let _ = with_foreground;

    // Each platform owns its entire startup sequence in its own module, so a
    // change to one OS's launch path can't reach into another's. `main` only
    // parses arguments and dispatches; the per-OS `start` functions live in
    // `platform/{linux,macos,windows}.rs`.
    #[cfg(target_os = "linux")]
    platform::linux::start(
        en,
        he,
        control,
        with_gui,
        with_window,
        with_foreground,
        injector,
    );

    #[cfg(target_os = "macos")]
    platform::macos::start(en, he, control, with_gui);

    #[cfg(target_os = "windows")]
    platform::windows::start(en, he, control, with_gui);

    // The terminal dashboard and Linux control window return here on close.
    personal::flush_pending();
}

/// Make sure this is the only ReCast running, and say what that took.
///
/// Silent when nothing else was running, which is almost always. Everything it
/// does print is something the user would otherwise have to work out from
/// symptoms: a service that stopped or a peer that blocked startup.
fn clear_the_way() {
    let replaced = instance::replace_running().unwrap_or_else(|error| {
        eprintln!("Could not inspect the running ReCast: {error}");
        process::exit(1);
    });
    let mut survived = false;
    for (pid, outcome) in replaced {
        match outcome {
            instance::Outcome::Ended => {
                println!("Replaced the running ReCast (pid {pid}).");
            }
            instance::Outcome::EndedService(restart) => {
                println!("Replaced the running ReCast service (pid {pid}).");
                println!("  The service stays stopped until you start it again: {restart}");
            }
            #[cfg(target_os = "macos")]
            instance::Outcome::Supervised(stop) => {
                eprintln!("ReCast is already running under a service manager (pid {pid}).");
                eprintln!(
                    "Stopping it here would only make the service manager start it again.\n\
                     To stop it: {stop}"
                );
                process::exit(1);
            }
            instance::Outcome::Survived => {
                eprintln!("Could not stop the ReCast already running (pid {pid}).");
                survived = true;
            }
        }
    }
    if survived {
        process::exit(1);
    }
}

fn require_readable_config() {
    if let Err(error) = settings::check_readable() {
        eprintln!("{error}; refusing to discard configured settings.");
        process::exit(1);
    }
}
