//! Where a setting's value comes from: the environment, then the config file,
//! then the shipped default.
//!
//! Every knob in the program used to be environment-only, and that made almost
//! all of them unreachable in practice. ReCast is started by a service manager
//! on all three platforms — a systemd user unit, a launchd LaunchAgent, a logon
//! Scheduled Task — and none of those inherit the shell environment a user
//! would type `RECAST_SPELL_DIST=1` into. `--help` documented twenty settings
//! that only worked if you ran the binary by hand from a terminal, which is the
//! one way it is not meant to be run.
//!
//! So there is a file as well: `<config dir>/recast/config.toml`, next to the
//! `abbrev.txt` and `ignore.txt` that are already there. The environment still
//! wins where both are set, because a variable is the more deliberate of the
//! two — someone who exports one for a single run is overriding the file on
//! purpose.
//!
//! # The format
//!
//! Flat `key = value` lines, `#` comments, blank lines ignored — a strict
//! subset of TOML, so an editor's TOML mode does the right thing and nobody has
//! to learn a format for ten scalars. There are no tables and no arrays: every
//! setting here is a bool, number, or string. Keys are the environment names without
//! their `RECAST_` prefix, lowercased, so `RECAST_SPELL_DIST` is `spell_dist`
//! and the two spellings of a setting can never drift apart — [`file_key`] is
//! the only place the mapping exists.
//!
//! Read once at startup. Live settings saves update the cached keys used by
//! diagnostics. External edits take effect on restart.

use crate::types::CaptureChange;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

// Settings windows and the tray share one file and one live configuration.
static SETTINGS_EDIT: Mutex<()> = Mutex::new(());

pub(crate) fn line_ending(text: &str) -> &'static str {
    match text.split_once('\n') {
        Some((first, _)) if first.ends_with('\r') => "\r\n",
        _ => "\n",
    }
}

/// Where the file lives. `None` when the OS has no config directory at all,
/// which is also how "there is no file" is spelled — neither is an error.
pub fn file_path() -> Option<PathBuf> {
    crate::complete::user_path("config.toml")
}

pub(crate) fn open_user_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let wrong_type =
        || std::io::Error::new(std::io::ErrorKind::InvalidData, "Expected a regular file");
    if !std::fs::metadata(path)?.is_file() {
        return Err(wrong_type());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // The path could be replaced by a pipe after the metadata check.
        options.custom_flags(nix::libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(wrong_type());
    }
    Ok(file)
}

/// Windows text editors can prefix UTF-8 settings and word lists with a BOM.
pub(crate) fn read_user_text(path: &std::path::Path) -> std::io::Result<String> {
    read_text_file(open_user_file(path)?)
}

// Keep sparse files and concurrent appends from exhausting the listener.
// Apply the same limit on save so our own output always fits on reload.
const USER_FILE_LIMIT: u64 = 8 * 1024 * 1024;

fn check_file_size(len: u64) -> std::io::Result<()> {
    if len > USER_FILE_LIMIT {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "ReCast user files cannot exceed 8 MiB",
        ));
    }
    Ok(())
}

pub(crate) fn read_user_bytes(file: std::fs::File) -> std::io::Result<Vec<u8>> {
    check_file_size(file.metadata()?.len())?;
    let mut bytes = Vec::new();
    file.take(USER_FILE_LIMIT + 1).read_to_end(&mut bytes)?;
    check_file_size(bytes.len() as u64)?;
    Ok(bytes)
}

pub(crate) fn read_text_file(file: std::fs::File) -> std::io::Result<String> {
    let mut text = String::from_utf8(read_user_bytes(file)?).map_err(|error| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, error.utf8_error())
    })?;
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    Ok(text)
}

pub(crate) fn read_optional_user_text(path: &std::path::Path) -> std::io::Result<Option<String>> {
    match read_user_text(path) {
        Ok(text) => Ok(Some(text)),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && std::fs::symlink_metadata(path)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// A manual edit may spell the same setting differently or make its default explicit.
fn same_live_setting(key: &str, left: Option<&str>, right: Option<&str>) -> bool {
    if left == right {
        return true;
    }
    match key {
        "spell" | "complete" | "phrase_completion" | "split" | "smart_selection" => {
            let default = if key == "smart_selection" {
                "false"
            } else {
                "true"
            };
            parse_flag(left.unwrap_or(default))
                .is_some_and(|flag| parse_flag(right.unwrap_or(default)) == Some(flag))
        }
        "spell_dist" => {
            let distance = |value: Option<&str>| {
                value.map_or(
                    Some(u64::from(crate::config::DEFAULT_SPELL_MAX_DIST)),
                    |s| parse_number("RECAST_SPELL_DIST", s).ok(),
                )
            };
            distance(left).is_some_and(|n| distance(right) == Some(n))
        }
        "prefer" => left.unwrap_or("balanced") == right.unwrap_or("balanced"),
        _ => false,
    }
}

pub fn enable_instant_undo(
    control: &crate::types::AppControl,
    setup: crate::config::UndoSetup,
) -> Result<(), String> {
    let live = crate::config::Config::global();
    if live.instant_undo() != Some(setup) {
        return Err("Shortcuts changed. Review the new keys and try again.".into());
    }
    let mut values = vec![("undo_shortcut", setup.undo)];
    if let Some(action) = setup.action {
        values.push(("action_shortcut", action));
    }
    set_shortcuts(control, &values, Some(&live))
}

pub fn swap_suggestion_keys(
    control: &crate::types::AppControl,
    config: &crate::config::Config,
) -> Result<(), String> {
    set_shortcuts(
        control,
        &[
            ("completion_shortcut", &config.correction_shortcut),
            ("correction_shortcut", &config.completion_shortcut),
        ],
        Some(config),
    )
}

// Validate and publish the whole gesture change at once. No intermediate
// conflicting mapping should ever reach disk or the keyboard listener.
fn set_shortcuts(
    control: &crate::types::AppControl,
    changes: &[(&str, &str)],
    expected: Option<&crate::config::Config>,
) -> Result<(), String> {
    let _edit = crate::types::lock_forgiving(&SETTINGS_EDIT);
    let live = crate::config::Config::global();
    if expected.is_some_and(|old| old.shortcuts() != live.shortcuts()) {
        return Err("Shortcuts changed. Review the new keys and try again.".into());
    }
    for &(key, value) in changes {
        let valid = match key {
            "undo_shortcut" => crate::config::valid_undo_shortcut(value),
            "action_shortcut" => crate::config::valid_action_shortcut(value),
            "completion_shortcut" | "correction_shortcut" => {
                crate::config::valid_completion_shortcut(value)
            }
            _ => false,
        };
        if !valid {
            return Err("Invalid setting value".into());
        }
        let name = format!("RECAST_{}", key.to_uppercase());
        if std::env::var(&name).is_ok() {
            return Err(format!(
                "Remove the {name} environment override and relaunch to change this shortcut."
            ));
        }
    }
    let path = file_path().ok_or("No config directory available")?;
    let previous =
        read_optional_user_text(&path).map_err(|e| format!("Could not read settings: {e}"))?;
    let saved = parse(previous.as_deref().unwrap_or_default());
    let get = |name: &str| {
        std::env::var(name)
            .ok()
            .or_else(|| saved.settings.get(&file_key(name)).cloned())
    };
    let mut candidate = live.as_ref().clone();
    candidate.load_shortcuts(get);
    if candidate.shortcuts() != live.shortcuts() {
        return Err("Shortcuts changed in config.toml. Relaunch ReCast to load those changes before saving here.".into());
    }
    let change = |key: &str| {
        changes
            .iter()
            .find_map(|&(k, value)| (k == key).then_some(value))
    };
    candidate.load_shortcuts(|name| {
        change(&file_key(name))
            .map(str::to_owned)
            .or_else(|| get(name))
    });
    for (key, label, before, after) in [
        (
            "completion_shortcut",
            "completion",
            &live.completion_shortcut,
            &candidate.completion_shortcut,
        ),
        (
            "correction_shortcut",
            "spelling suggestions",
            &live.correction_shortcut,
            &candidate.correction_shortcut,
        ),
    ] {
        let requested = change(key).unwrap_or(before);
        if requested != "none" && after == "none" {
            let advice = if changes
                .iter()
                .all(|(key, _)| matches!(*key, "completion_shortcut" | "correction_shortcut"))
                && (requested == live.completion_shortcut || requested == live.correction_shortcut)
            {
                "Choose Swap suggestion keys to exchange them."
            } else {
                "Choose a free key or move the conflicting shortcut first."
            };
            return Err(format!(
                "{} conflicts with {label}. {advice}",
                crate::config::modifier_label(requested)
            ));
        }
    }
    save_live_values(&path, previous.as_deref(), changes)
        .map_err(|e| format!("Could not save shortcuts: {e}"))?;
    if candidate.shortcuts() != live.shortcuts() {
        crate::config::Config::update_live(|cfg| *cfg = candidate);
        control.cancel_capture(CaptureChange::CorrectionSettings);
    }
    Ok(())
}

/// Save a menu setting before applying it, so a failed save cannot look successful.
pub fn set_live(control: &crate::types::AppControl, key: &str, value: &str) -> Result<(), String> {
    if key.ends_with("_shortcut") {
        return set_shortcuts(control, &[(key, value)], None);
    }
    let env_key = format!("RECAST_{}", key.to_uppercase());
    if std::env::var(&env_key).is_ok() {
        return Err(format!("{key} is controlled by an environment variable. Remove that override and relaunch to change it here."));
    }
    match key {
        "spell" | "complete" | "phrase_completion" | "split" | "smart_selection"
            if parse_flag(value).is_some() => {}
        "spell_dist" if parse_number("RECAST_SPELL_DIST", value).is_ok() => (),
        "prefer" if crate::config::LanguagePreference::parse(value).is_some() => (),
        "exclude_apps" | "layout_only_apps" | "manual_only_apps"
            if !value.contains(['\n', '\r', '"', '\\']) => {}
        _ => return Err("Invalid setting value".into()),
    }
    let _edit = crate::types::lock_forgiving(&SETTINGS_EDIT);
    let live = crate::config::Config::global();
    let mut candidate = live.as_ref().clone();
    match key {
        "spell" => candidate.spell_enabled = parse_flag(value).unwrap(),
        "split" => candidate.split_enabled = parse_flag(value).unwrap(),
        "smart_selection" => candidate.smart_selection = parse_flag(value).unwrap(),
        "complete" => candidate.complete_enabled = parse_flag(value).unwrap(),
        "phrase_completion" => candidate.phrase_completion = parse_flag(value).unwrap(),
        "spell_dist" => candidate.spell_max_dist = value.trim().parse().unwrap(),
        "prefer" => {
            candidate.language_preference = crate::config::LanguagePreference::parse(value).unwrap()
        }
        "exclude_apps" => candidate.excluded_apps = crate::config::parse_excluded_apps(value),
        "layout_only_apps" => {
            candidate.layout_only_apps = crate::config::parse_excluded_apps(value)
        }
        "manual_only_apps" => {
            candidate.manual_only_apps = crate::config::parse_excluded_apps(value)
        }
        _ => unreachable!(),
    }
    let path = file_path().ok_or("No config directory available")?;
    let previous =
        read_optional_user_text(&path).map_err(|e| format!("Could not read settings: {e}"))?;
    let saved = parse(previous.as_deref().unwrap_or_default());
    // The disk snapshot protects against edits during the write. Also
    // protect changes made since startup or the last successful live save.
    let cache = parsed();
    let disk = saved.settings.get(key).map(String::as_str);
    let applied = cache.settings.get(key).map(String::as_str);
    if !same_live_setting(key, disk, applied) && !same_live_setting(key, disk, Some(value)) {
        return Err(format!(
            "{key} changed in config.toml. Relaunch ReCast to load that change before saving here."
        ));
    }
    drop(cache);
    save_live_values(&path, previous.as_deref(), &[(key, value)])
        .map_err(|e| format!("Could not save settings: {e}"))?;
    let app_rules_changed = candidate.excluded_apps != live.excluded_apps
        || candidate.layout_only_apps != live.layout_only_apps
        || candidate.manual_only_apps != live.manual_only_apps;
    let correction_changed = candidate.spell_enabled != live.spell_enabled
        || candidate.spell_max_dist != live.spell_max_dist
        || candidate.split_enabled != live.split_enabled
        || candidate.smart_selection != live.smart_selection
        || candidate.complete_enabled != live.complete_enabled
        || candidate.phrase_completion != live.phrase_completion
        || candidate.language_preference != live.language_preference;
    crate::config::Config::update_live(|cfg| *cfg = candidate);
    if key == "exclude_apps" {
        *crate::types::lock_forgiving(&control.excluded_apps) =
            crate::config::parse_excluded_apps(value);
    }
    if key == "layout_only_apps" {
        *crate::types::lock_forgiving(&control.layout_only_apps) =
            crate::config::parse_excluded_apps(value);
    }
    if key == "manual_only_apps" {
        *crate::types::lock_forgiving(&control.manual_only_apps) =
            crate::config::parse_excluded_apps(value);
    }
    if app_rules_changed {
        control.cancel_capture(CaptureChange::Interrupt);
    } else if correction_changed {
        control.cancel_capture(CaptureChange::CorrectionSettings);
    }
    Ok(())
}

#[cfg(test)]
fn save_value(path: &std::path::Path, key: &str, value: &str) -> std::io::Result<()> {
    let previous = read_optional_user_text(path)?;
    save_values(path, previous.as_deref(), &[(key, value)])
}

fn save_live_values(
    path: &std::path::Path,
    previous: Option<&str>,
    values: &[(&str, &str)],
) -> std::io::Result<()> {
    save_values(path, previous, values)?;
    // Only these keys were applied to the running instance. Other settings
    // may have changed on disk since startup.
    let mut cache = parsed();
    for &(key, value) in values {
        cache.settings.insert(key.to_owned(), value.to_owned());
    }
    Ok(())
}

fn save_values(
    path: &std::path::Path,
    previous: Option<&str>,
    values: &[(&str, &str)],
) -> std::io::Result<()> {
    let contents = previous.unwrap_or_default();
    let newline = line_ending(contents);
    let mut written = vec![false; values.len()];
    let mut text = String::new();
    for line in contents.split_inclusive('\n') {
        let matching = line.split_once('=').and_then(|(key, rhs)| {
            values
                .iter()
                .position(|(name, _)| key.trim().eq_ignore_ascii_case(name))
                .map(|index| (index, rhs))
        });
        let Some((index, rhs)) = matching else {
            text.push_str(line);
            continue;
        };
        let old_value = without_inline_comment(rhs);
        let comment = rhs[old_value.len()..].trim_end_matches(['\r', '\n']);
        if !written[index] {
            let (key, value) = values[index];
            text.push_str(&format!("{key} = \"{value}\""));
            if !comment.is_empty() {
                text.push(' ');
            }
            written[index] = true;
        } else if comment.is_empty() {
            continue;
        }
        text.push_str(comment);
        if line.ends_with('\n') {
            text.push_str(line_ending(line));
        }
    }
    for ((key, value), written) in values.iter().zip(written) {
        if !written {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push_str(newline);
            }
            text.push_str(&format!("{key} = \"{value}\"{newline}"));
        }
    }
    write_if_current(path, &text, previous)
}

pub(crate) fn write_if_current(
    path: &std::path::Path,
    text: &str,
    previous: Option<&str>,
) -> std::io::Result<()> {
    write_atomic_with(path, text.as_bytes(), || {
        if read_optional_user_text(path)?.as_deref() == previous {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "The file changed while saving. Reload it and try again.",
            ))
        }
    })
}

/// Replace a small user file without exposing a partial write.
pub(crate) fn write_atomic(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    write_atomic_bytes(path, text.as_bytes())
}

pub(crate) fn write_atomic_bytes(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_with(path, bytes, || Ok(()))
}

fn write_atomic_with(
    path: &std::path::Path,
    bytes: &[u8],
    check: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    check_file_size(bytes.len() as u64)?;
    let reject_symlink = || {
        if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(std::io::Error::other(
                "This file is a symlink; edit its target instead",
            ));
        }
        Ok(())
    };
    reject_symlink()?;
    std::fs::create_dir_all(
        path.parent()
            .ok_or_else(|| std::io::Error::other("Missing settings directory"))?,
    )?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // A crashed writer can leave a snapshot behind, and its PID can be reused.
    // Claim another name without altering the existing snapshot.
    let mut id = std::process::id();
    let (temp, mut file) = loop {
        let temp = path.with_extension(format!("{id}.tmp"));
        match options.open(&temp) {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                match std::fs::symlink_metadata(&temp) {
                    Ok(metadata) if metadata.is_file() => (),
                    Err(gone) if gone.kind() == std::io::ErrorKind::NotFound => (),
                    _ => return Err(error),
                }
                id = id.wrapping_add(1).max(1);
            }
            Err(error) => return Err(error),
        }
    };
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        check()?;
        reject_symlink()?;
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Save the application lists together so changing modes cannot partially discard an exclusion.
pub fn set_app_mode(
    control: &crate::types::AppControl,
    id: &str,
    mode: crate::config::AppMode,
) -> Result<(), String> {
    use crate::config::AppMode;
    if id.trim().is_empty() || id.contains([',', '\n', '\r', '"', '\\']) {
        return Err("This application identifier cannot be saved".into());
    }
    for key in [
        "RECAST_EXCLUDE_APPS",
        "RECAST_LAYOUT_ONLY_APPS",
        "RECAST_MANUAL_ONLY_APPS",
    ] {
        if std::env::var(key).is_ok() {
            return Err(format!("{key} controls application modes. Remove the override and relaunch to change them here."));
        }
    }
    let _edit = crate::types::lock_forgiving(&SETTINGS_EDIT);
    let id = id.trim().to_lowercase();
    let mut excluded = crate::types::lock_forgiving(&control.excluded_apps).clone();
    let mut layout = crate::types::lock_forgiving(&control.layout_only_apps).clone();
    let mut manual = crate::types::lock_forgiving(&control.manual_only_apps).clone();
    let path = file_path().ok_or("No config directory available")?;
    let previous = read_optional_user_text(&path)
        .map_err(|e| format!("Could not read application modes: {e}"))?;
    let saved = parse(previous.as_deref().unwrap_or_default());
    // Configuration edits wait for a restart. Never replace pending app-list
    // changes with the running process's older snapshot when editing another ID.
    let same_apps = |live: &[String], key: &str| {
        let saved = saved
            .settings
            .get(key)
            .map(|value| crate::config::parse_excluded_apps(value))
            .unwrap_or_default();
        live.iter().all(|app| saved.contains(app)) && saved.iter().all(|app| live.contains(app))
    };
    if !same_apps(&excluded, "exclude_apps")
        || !same_apps(&layout, "layout_only_apps")
        || !same_apps(&manual, "manual_only_apps")
    {
        return Err("Application modes changed in config.toml. Relaunch ReCast to load those changes before saving here.".into());
    }
    let mode_changed = control.app_mode(Some(&id)) != Some(mode);
    excluded.retain(|app| app != &id);
    layout.retain(|app| app != &id);
    manual.retain(|app| app != &id);
    match mode {
        AppMode::Off => excluded.push(id),
        AppMode::LayoutOnly => layout.push(id),
        AppMode::ManualOnly => manual.push(id),
        AppMode::Full => {}
    }
    save_live_values(
        &path,
        previous.as_deref(),
        &[
            ("exclude_apps", &excluded.join(", ")),
            ("layout_only_apps", &layout.join(", ")),
            ("manual_only_apps", &manual.join(", ")),
        ],
    )
    .map_err(|e| format!("Could not save application modes: {e}"))?;
    crate::config::Config::update_live(|cfg| {
        cfg.excluded_apps = excluded.clone();
        cfg.layout_only_apps = layout.clone();
        cfg.manual_only_apps = manual.clone();
    });
    {
        let mut live_excluded = crate::types::lock_forgiving(&control.excluded_apps);
        let mut live_layout = crate::types::lock_forgiving(&control.layout_only_apps);
        *live_excluded = excluded;
        *live_layout = layout;
        *crate::types::lock_forgiving(&control.manual_only_apps) = manual;
    }
    // Capture can hold the engine lock while consulting the app lists.
    // Release all list locks before notifying it.
    if mode_changed {
        control.cancel_capture(CaptureChange::Interrupt);
    }
    Ok(())
}

/// The file key for an environment name: `RECAST_SPELL_DIST` → `spell_dist`.
///
/// Mechanical on purpose. The alternative — a table pairing the two spellings —
/// is a table someone has to remember to add a line to, and the failure when
/// they forget is a setting that silently only works one of the two ways.
fn file_key(env_key: &str) -> String {
    env_key
        .strip_prefix("RECAST_")
        .unwrap_or(env_key)
        .to_lowercase()
}

/// The parsed file, or an empty table if there isn't one.
///
/// A missing file is optional. Read errors must stop startup because falling
/// back could silently discard application exclusions.
fn parsed() -> std::sync::MutexGuard<'static, Parsed> {
    static PARSED: OnceLock<Mutex<Parsed>> = OnceLock::new();
    crate::types::lock_forgiving(PARSED.get_or_init(|| {
        Mutex::new(file_path().map_or_else(Parsed::default, |path| load_file(&path)))
    }))
}

fn load_file(path: &std::path::Path) -> Parsed {
    match read_optional_user_text(path) {
        Ok(text) => text.map_or_else(Parsed::default, |text| parse(&text)),
        Err(error) => Parsed {
            read_error: Some(format!("Cannot read {}: {error}", path.display())),
            ..Parsed::default()
        },
    }
}

/// Check the same cached read used by every setting, before stopping peers.
pub fn check_readable() -> Result<(), String> {
    parsed().read_error.clone().map_or(Ok(()), Err)
}

/// What one config file amounts to: the settings in it, and the lines that
/// were not settings.
#[derive(Default)]
struct Parsed {
    settings: HashMap<String, String>,
    read_error: Option<String>,
    /// 1-based line numbers with no `=` on them, for [`complaints`]. Kept as
    /// numbers rather than as the text: a config file can contain anything, and
    /// echoing a line back is how a diagnostic becomes the longest thing on the
    /// screen.
    malformed: Vec<usize>,
}

/// Split `key = value` lines into a table.
///
/// Deliberately forgiving about everything except the shape: a line without an
/// `=` is skipped rather than rejected, because the file is hand-edited and the
/// cost of one bad line should be that line, not the nine good ones under it.
/// What it is *not* forgiving about is silence — anything skipped or unknown is
/// named by [`complaints`].
fn parse(text: &str) -> Parsed {
    let mut out = Parsed::default();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            out.malformed.push(n + 1);
            continue;
        };
        // String settings can contain literal # characters, including app IDs.
        let value = without_inline_comment(value).trim();
        // Quotes are stripped so `spell = "0"` and `spell = 0` mean the same
        // thing. A TOML string is what an editor's autocomplete will offer, and
        // the difference between the two is not one worth having an opinion
        // about for a value that is always a bool or an integer.
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        out.settings
            .insert(key.trim().to_lowercase(), value.to_string());
    }
    out
}

fn without_inline_comment(value: &str) -> &str {
    let mut quoted = false;
    let mut escaped = false;
    for (index, character) in value.char_indices() {
        if escaped {
            escaped = false;
        } else {
            match character {
                '\\' if quoted => escaped = true,
                '"' => quoted = !quoted,
                '#' if !quoted => return &value[..index],
                _ => (),
            }
        }
    }
    value
}

/// Where a value came from, so a complaint about it can say where to fix it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Env,
    File,
}

impl Source {
    /// How to name this source to the user, given the environment spelling of
    /// the key.
    pub fn describe(self, env_key: &str) -> String {
        match self {
            Source::Env => env_key.to_string(),
            Source::File => format!("{} in config.toml", file_key(env_key)),
        }
    }
}

/// The raw value of a setting and where it came from, or `None` if neither
/// source sets it.
pub fn lookup(env_key: &str) -> Option<(String, Source)> {
    if let Ok(value) = std::env::var(env_key) {
        return Some((value, Source::Env));
    }
    parsed()
        .settings
        .get(&file_key(env_key))
        .map(|v| (v.clone(), Source::File))
}

/// The value of a setting, whichever source set it.
pub fn get(env_key: &str) -> Option<String> {
    lookup(env_key).map(|(value, _)| value)
}

/// Loading and diagnostics must accept exactly the same values.
pub fn parse_number(key: &str, raw: &str) -> Result<u64, String> {
    let value = raw
        .trim()
        .parse::<u64>()
        .map_err(|_| "is not an unsigned integer".to_string())?;
    let max = match key {
        "RECAST_SPELL_DIST" => 3,
        "RECAST_SPELL_RANK" | "RECAST_COMPLETE_RANK" => u32::MAX as u64,
        "RECAST_SPELL_MIN" | "RECAST_COMPLETE_MIN" => usize::MAX as u64,
        _ => u64::MAX,
    };
    if value > max {
        return Err(format!("must be between 0 and {max}"));
    }
    Ok(value)
}

/// Settings that were set but could not be used, described for the user.
///
/// Falling back to the shipped default on a value that cannot be parsed is the
/// right behaviour — a bad value should not stop the program — but doing it
/// *silently* inverts the user's intent in the one case that matters.
/// `spell_dist = l` (an el for a one) reads as the default 3, the loosest
/// setting there is, from someone who was plainly trying to tighten it.
///
/// `--status` reports invalid values, unrecognized keys, and malformed lines.
pub fn complaints(numeric_keys: &[&str], boolean_keys: &[&str], all_keys: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for key in all_keys {
        if matches!(std::env::var(key), Err(std::env::VarError::NotUnicode(_))) {
            out.push(format!(
                "{key} is not valid Unicode. Using config.toml or the default."
            ));
        }
    }
    if let Some((raw, source)) = lookup("RECAST_PREFER") {
        if crate::config::LanguagePreference::parse(&raw).is_none() {
            out.push(format!(
                "{}={raw:?} must be balanced, english, or hebrew — using balanced.",
                source.describe("RECAST_PREFER")
            ));
        }
    }
    if let Some(value) = get("RECAST_UNDO_SHORTCUT") {
        if !crate::config::valid_undo_shortcut(&value) {
            out.push("undo_shortcut must be none, left_ctrl, or right_ctrl — using none.".into());
        }
    }

    let mut shortcuts = crate::config::Config::from_env();
    for (key, effective, valid) in [
        (
            "RECAST_ACTION_SHORTCUT",
            shortcuts.action_shortcut.as_str(),
            crate::config::valid_action_shortcut as fn(&str) -> bool,
        ),
        (
            "RECAST_COMPLETION_SHORTCUT",
            shortcuts.completion_shortcut.as_str(),
            crate::config::valid_completion_shortcut,
        ),
        (
            "RECAST_CORRECTION_SHORTCUT",
            shortcuts.correction_shortcut.as_str(),
            crate::config::valid_completion_shortcut,
        ),
    ] {
        if get(key).is_some_and(|value| !valid(&value)) {
            out.push(format!("{} is invalid — using {effective}.", file_key(key)));
        }
    }
    let correction_disabled = shortcuts.correction_shortcut == "none";
    shortcuts.completion_shortcut = get("RECAST_COMPLETION_SHORTCUT")
        .filter(|value| crate::config::valid_completion_shortcut(value))
        .unwrap_or_else(|| "right_shift".into());
    shortcuts.correction_shortcut = get("RECAST_CORRECTION_SHORTCUT")
        .filter(|value| crate::config::valid_completion_shortcut(value))
        .unwrap_or_else(|| "left_shift".into());
    if shortcuts.completion_conflict() {
        out.push(
            "Completion shortcut conflicts with an action/undo key — completion shortcut disabled."
                .into(),
        );
        shortcuts.completion_shortcut = "none".into();
    }
    if correction_disabled && shortcuts.correction_conflict() {
        out.push("Correction shortcut conflicts with completion or an action/undo key — correction shortcut disabled.".into());
    }

    for key in numeric_keys {
        if let Some((raw, source)) = lookup(key) {
            if let Err(reason) = parse_number(key, &raw) {
                out.push(format!(
                    "{}={raw:?} {reason} — using the default instead.",
                    source.describe(key)
                ));
            }
        }
    }

    for key in boolean_keys {
        if let Some((raw, source)) = lookup(key) {
            if parse_flag(&raw).is_none() {
                out.push(format!(
                    "{}={raw:?} is not true/false or 1/0 — using the default instead.",
                    source.describe(key)
                ));
            }
        }
    }

    // A key the program does not know is the quietest failure of the lot: the
    // file parses, the daemon starts, and the setting the user came to change
    // is exactly as it was.
    let known: Vec<String> = all_keys.iter().map(|k| file_key(k)).collect();
    let cache = parsed();
    let mut unknown: Vec<&String> = cache
        .settings
        .keys()
        .filter(|k| !known.contains(k))
        .collect();
    unknown.sort();
    for key in unknown {
        out.push(format!("{key} in config.toml is not a ReCast setting."));
    }

    for line in &cache.malformed {
        out.push(format!(
            "config.toml line {line} has no `=` on it — skipped."
        ));
    }

    out
}

/// The commented sample file, written on demand so there is something to edit.
///
/// Every line is commented out, so writing it changes no behaviour: it is a
/// list of what can be set and what the shipped value is, which is the thing
/// `--help` could never be — you cannot edit `--help`.
pub fn sample() -> String {
    let d = crate::timing::DEFAULTS;
    format!(
        "\
# ReCast settings. Every line here is commented out and shows the shipped
# default — uncomment one to change it. The matching RECAST_* environment
# variable overrides this file when both are set.
#
# Read once at startup, so changes take effect on the next launch.

# Correction pipelines
#prefer = \"balanced\"  # balanced, english, hebrew; stricter switches away from your preference
#exclude_apps = \"\"    # exact app IDs where correction is Off
#layout_only_apps = \"\" # exact app IDs where only layout correction is allowed
#manual_only_apps = \"\" # exact app IDs where edits require an explicit gesture
#undo_shortcut = \"none\" # optional single-tap undo: none, left_ctrl, right_ctrl
#action_shortcut = \"ctrl\" # double-tap: ctrl, left_ctrl, right_ctrl, left_shift, right_shift, none
#completion_shortcut = \"right_shift\" # single-tap: left_ctrl, right_ctrl, left_shift, right_shift, none
#correction_shortcut = \"left_shift\" # explicit spelling offers; separate from completion/action/undo
#personal = false      # persist local word/correction/timing data (privacy-sensitive)
#rule_stats = false    # persist aggregate correction, undo, and completion-use counts
#smart_selection = false # rescue only likely wrong-layout words in selected text
#short = true          # short switches: rank <= 30000 (50000 with language history); false limits to 500
#split = true          # restore missing spaces and check merged word endings
#freq = true           # homograph frequency tie-break
#spell = true          # English and Hebrew spelling autocorrect
#spell_min = {spell_min}           # shortest word the speller may fix
#spell_rank = {spell_rank}      # worst frequency rank a suggestion may have
#spell_dist = {spell_dist}          # maximum edit distance, 0 to 3 (0 disables)
#complete = true       # word completion + abbreviation expansion
#phrase_completion = true # include common phrases when requesting completion
#complete_min = {complete_min}        # shortest prefix that will be completed
#complete_rank = {complete_rank}   # ordinary completion cutoff; long exact dictionary matches may exceed it
#debug = false         # log every word check and switch decision

# Linux only: what drives the keyboard layout. Detected from the session when
# unset — set it if the guess is wrong. One of hyprland, sway, kde, gnome,
# x11, none. `recast --status` prints what was chosen and the layouts it found.
#wayland_input = true   # fast compositor text injection on supported Wayland desktops
#desktop_helper = true  # auto Linux AT-SPI support when Python GI/Atspi is available
#layout_backend = x11

# Injection timings, in microseconds. Only worth touching if corrections come
# out scrambled, or if you want them faster and are willing to measure.
#inject_press_gap = {press_gap}       # key-down to key-up (macOS)
#inject_key_gap = {key_gap}         # between injected keys (macOS)
#inject_settle = {settle}         # after the last event, before listening again
#inject_held_timeout = {held}   # longest wait for you to lift a key being retyped
#inject_term_timeout = {term}  # longest wait for you to lift space/enter (Linux)
#inject_held_poll = {held_poll}         # how often those waits re-check
#inject_device_settle = {device}  # injector device detection at startup (Linux)
#inject_layout_confirm = {confirm} # longest wait for a layout switch to take effect
#inject_layout_poll = {layout_poll}      # how often that confirmation re-checks
#inject_batch_gap = {batch}        # between writes of a correction (Linux)
",
        spell_min = crate::config::DEFAULT_SPELL_MIN_LEN,
        spell_rank = crate::config::DEFAULT_SPELL_MAX_RANK,
        spell_dist = crate::config::DEFAULT_SPELL_MAX_DIST,
        complete_min = crate::config::DEFAULT_COMPLETE_MIN_LEN,
        complete_rank = crate::config::DEFAULT_COMPLETE_MAX_RANK,
        press_gap = d.press_gap.as_micros(),
        key_gap = d.inter_key_gap.as_micros(),
        settle = d.settle.as_micros(),
        held = d.held_release_timeout.as_micros(),
        term = d.terminator_release_timeout.as_micros(),
        held_poll = d.held_poll.as_micros(),
        device = d.device_settle.as_micros(),
        confirm = d.layout_confirm.as_micros(),
        layout_poll = d.layout_poll.as_micros(),
        batch = d.batch_gap.as_micros(),
    )
}

/// Write the sample file, unless one is already there.
///
/// Returns the path on success. Refuses to overwrite: the file is the user's,
/// and the one thing worse than not having a config file is having the one you
/// wrote replaced by a comment block.
pub fn write_sample() -> Result<PathBuf, String> {
    let _edit = crate::types::lock_forgiving(&SETTINGS_EDIT);
    let path = file_path().ok_or_else(|| "no OS config directory to write to".to_string())?;
    if path.exists() {
        return Err(format!(
            "{} already exists — leaving it alone.",
            path.display()
        ));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let result = file
        .write_all(sample().as_bytes())
        .and_then(|_| file.sync_all());
    drop(file);
    if let Err(error) = result {
        if let Err(cleanup) = std::fs::remove_file(&path) {
            if cleanup.kind() != std::io::ErrorKind::NotFound {
                return Err(format!(
                    "{}: {error}. Could not remove the incomplete sample: {cleanup}",
                    path.display()
                ));
            }
        }
        return Err(format!("{}: {error}", path.display()));
    }
    Ok(path)
}

/// Get a boolean setting from the environment, falling back to `default` when
/// unset or unparsable.
pub fn flag(key: &str, default: bool) -> bool {
    get(key).and_then(|v| parse_flag(&v)).unwrap_or(default)
}

fn parse_flag(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_presets_save_together_or_leave_both_keys_alone() {
        use crate::config::Config;
        const CHILD: &str = "RECAST_PRESET_TEST";
        if std::env::var_os(CHILD).is_none() {
            for overridden in [false, true] {
                let mut command = std::process::Command::new(std::env::current_exe().unwrap());
                command
                    .args([
                        "--exact",
                        "settings::tests::shortcut_presets_save_together_or_leave_both_keys_alone",
                    ])
                    .env(CHILD, "1")
                    .env_remove("RECAST_ACTION_SHORTCUT")
                    .env_remove("RECAST_UNDO_SHORTCUT")
                    .env_remove("RECAST_CORRECTION_SHORTCUT")
                    .env_remove("RECAST_COMPLETION_SHORTCUT");
                if overridden {
                    command.env("RECAST_ACTION_SHORTCUT", "ctrl");
                }
                let output = command.output().unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stdout)
                );
            }
            return;
        }
        let path = file_path().unwrap();
        let original = "# mine\r\nprefer = hebrew\r\n";
        write_atomic(&path, original).unwrap();
        let control = crate::types::AppControl::new_with_config(Config::from_env());
        let initial = Config::global();
        let setup = initial.instant_undo().unwrap();
        assert_eq!(
            (setup.undo, setup.action),
            ("right_ctrl", Some("left_ctrl"))
        );
        if std::env::var_os("RECAST_ACTION_SHORTCUT").is_some() {
            assert!(enable_instant_undo(&control, setup).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
            assert_eq!(Config::global().shortcuts(), initial.shortcuts());
        } else {
            enable_instant_undo(&control, setup).unwrap();
            assert_eq!(Config::global().undo_gesture(), "tap Right Ctrl");
            assert_eq!(Config::global().action_gesture(), "double-tap Left Ctrl");
            assert!(enable_instant_undo(&control, setup).is_err());
            let split = Config::global();
            swap_suggestion_keys(&control, &split).unwrap();
            assert_eq!(
                Config::global().shortcuts(),
                ["right_ctrl", "left_ctrl", "left_shift", "right_shift"]
            );
            assert_eq!(Config::from_env().shortcuts(), Config::global().shortcuts());
            assert!(swap_suggestion_keys(&control, &split).is_err());
            swap_suggestion_keys(&control, &Config::global()).unwrap();
            assert_eq!(Config::global().shortcuts(), split.shortcuts());
            let contents = std::fs::read_to_string(&path).unwrap();
            assert!(contents.starts_with(original));
            assert!(!contents.replace("\r\n", "").contains('\n'));
            save_value(&path, "undo_shortcut", "none").unwrap();
            assert!(swap_suggestion_keys(&control, &split).is_err());
            assert_eq!(Config::global().shortcuts(), split.shortcuts());
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn shortcut_edits_apply_startup_conflict_resolution() {
        const CHILD: &str = "RECAST_SHORTCUT_RELOAD_TEST";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "settings::tests::shortcut_edits_apply_startup_conflict_resolution",
                ])
                .env(CHILD, "1")
                .env_remove("RECAST_UNDO_SHORTCUT")
                .env_remove("RECAST_ACTION_SHORTCUT")
                .env_remove("RECAST_COMPLETION_SHORTCUT")
                .env_remove("RECAST_CORRECTION_SHORTCUT")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
            return;
        }

        let path = file_path().unwrap();
        save_value(&path, "completion_shortcut", "left_shift").unwrap();
        let control = crate::types::AppControl::new_with_config(crate::config::Config::from_env());
        assert_eq!(
            crate::config::Config::global().correction_shortcut,
            "right_shift"
        );

        set_live(&control, "completion_shortcut", "right_shift").unwrap();
        assert_eq!(
            crate::config::Config::global().completion_shortcut,
            "right_shift"
        );
        assert_eq!(
            crate::config::Config::global().correction_shortcut,
            "left_shift"
        );
        set_live(&control, "completion_shortcut", "left_shift").unwrap();
        assert_eq!(
            crate::config::Config::global().correction_shortcut,
            "right_shift"
        );
        set_live(&control, "completion_shortcut", "none").unwrap();
        assert_eq!(crate::config::Config::global().completion_shortcut, "none");
        assert_eq!(
            crate::config::Config::global().correction_shortcut,
            "left_shift"
        );

        save_value(&path, "correction_shortcut", "right_shift").unwrap();
        assert!(set_live(&control, "action_shortcut", "left_ctrl").is_err());
        assert_eq!(crate::config::Config::global().action_shortcut, "ctrl");
        assert_eq!(
            load_file(&path).settings["correction_shortcut"],
            "right_shift"
        );
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn live_changes_preserve_pending_edits_to_the_same_setting() {
        const CHILD: &str = "RECAST_LIVE_EXTERNAL_EDITS_TEST";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "settings::tests::live_changes_preserve_pending_edits_to_the_same_setting",
                ])
                .env(CHILD, "1")
                .env_remove("RECAST_PREFER")
                .env_remove("RECAST_SPELL_DIST")
                .env_remove("RECAST_COMPLETE")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
            return;
        }
        use crate::config::{Config, LanguagePreference};
        let path = file_path().unwrap();
        save_value(&path, "prefer", "english").unwrap();
        let control = crate::types::AppControl::new_with_config(Config::from_env());
        let external = "prefer = hebrew\nspell_dist = 1\ncomplete = 1\n";
        std::fs::write(&path, external).unwrap();
        for (key, value) in [("prefer", "balanced"), ("spell_dist", "2")] {
            let error = set_live(&control, key, value).unwrap_err();
            assert!(error.contains(key) && error.contains("config.toml"));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), external);
        }
        assert_eq!(
            Config::global().language_preference,
            LanguagePreference::English
        );
        assert_eq!(get("RECAST_PREFER").as_deref(), Some("english"));
        assert_eq!(get("RECAST_SPELL_DIST"), None);

        // Equivalent defaults and matching edits are safe. Editing another
        // key must not silently acknowledge the pending preference.
        set_live(&control, "complete", "false").unwrap();
        set_live(&control, "spell_dist", "1").unwrap();
        assert_eq!(Config::global().spell_max_dist, 1);
        assert!(set_live(&control, "prefer", "balanced").is_err());
        set_live(&control, "prefer", "hebrew").unwrap();
        set_live(&control, "prefer", "balanced").unwrap();
        save_value(&path, "spell_dist", "01").unwrap();
        set_live(&control, "spell_dist", "2").unwrap();
        std::fs::write(&path, "prefer = balanced\n").unwrap();
        assert!(set_live(&control, "spell_dist", "1").is_err());
        assert_eq!(Config::global().spell_max_dist, 2);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn application_mode_changes_preserve_pending_external_edits() {
        const CHILD: &str = "RECAST_APP_MODE_EXTERNAL_EDITS_TEST";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "settings::tests::application_mode_changes_preserve_pending_external_edits",
                ])
                .env(CHILD, "1")
                .env_remove("RECAST_EXCLUDE_APPS")
                .env_remove("RECAST_LAYOUT_ONLY_APPS")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        use crate::config::AppMode;
        let control = crate::types::AppControl::new_for_test();
        set_app_mode(&control, "Editor", AppMode::Off).unwrap();
        let path = file_path().unwrap();
        for pending in [
            "exclude_apps = \"Editor, Secret\"\nlayout_only_apps = \"\"\n",
            "exclude_apps = \"Editor\"\nlayout_only_apps = \"Secret\"\n",
            "exclude_apps = \"\"\nlayout_only_apps = \"\"\n",
        ] {
            std::fs::write(&path, pending).unwrap();
            assert!(set_app_mode(&control, "Terminal", AppMode::LayoutOnly).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), pending);
            assert_eq!(control.app_mode(Some("Editor")), Some(AppMode::Off));
            assert_eq!(control.app_mode(Some("Secret")), Some(AppMode::Full));
            assert_eq!(control.app_mode(Some("Terminal")), Some(AppMode::Full));
            assert_eq!(crate::config::Config::global().excluded_apps, ["editor"]);
            assert!(crate::config::Config::global().layout_only_apps.is_empty());
        }
        // Equivalent formatting and unrelated settings must not block a save
        // or apply restart-only changes to the running process.
        std::fs::write(&path, "exclude_apps = \"EDITOR, editor\"\nspell = false\n").unwrap();
        set_app_mode(&control, "Terminal", AppMode::LayoutOnly).unwrap();
        assert_eq!(control.app_mode(Some("Editor")), Some(AppMode::Off));
        assert_eq!(
            control.app_mode(Some("Terminal")),
            Some(AppMode::LayoutOnly)
        );
        assert_eq!(load_file(&path).settings["spell"], "false");
        assert!(crate::config::Config::global().spell_enabled);
        let barrier = &std::sync::Barrier::new(2);
        std::thread::scope(|writers| {
            for id in ["Reader", "Writer"] {
                let control = &control;
                writers.spawn(move || {
                    barrier.wait();
                    set_app_mode(control, id, AppMode::Off).unwrap();
                });
            }
        });
        let saved = load_file(&path);
        for id in ["reader", "writer"] {
            assert_eq!(control.app_mode(Some(id)), Some(AppMode::Off));
            assert!(
                crate::config::parse_excluded_apps(&saved.settings["exclude_apps"])
                    .contains(&id.to_string())
            );
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn inline_comments_preserve_quoted_application_ids() {
        let parsed = parse(
            "exclude_apps = \"org.example#client, עורך#פרטי\" # protected apps\n\
             layout_only_apps = \"layout#client\"\n\
             spell = false # disabled\n\
             spell_dist = 1 # conservative\n",
        );
        assert_eq!(
            parsed.settings["exclude_apps"],
            "org.example#client, עורך#פרטי"
        );
        assert_eq!(parsed.settings["layout_only_apps"], "layout#client");
        assert_eq!(parsed.settings["spell"], "false");
        assert_eq!(parsed.settings["spell_dist"], "1");
        let excluded = crate::config::parse_excluded_apps(&parsed.settings["exclude_apps"]);
        assert!(!crate::config::app_allowed(
            &excluded,
            Some("org.example#client")
        ));
        assert!(!crate::config::app_allowed(&excluded, Some("עורך#פרטי")));
        assert!(crate::config::app_allowed(&excluded, Some("other-client")));

        // Escaped quotes must not end a quoted value when locating its comment.
        let parsed = parse(r##"exclude_apps = "app\"#client" # comment"##);
        assert_eq!(parsed.settings["exclude_apps"], r##"app\"#client"##);
    }

    #[test]
    fn live_menu_changes_apply_and_persist() {
        // Isolate process-global config from the parallel dictionary tests.
        if std::env::var_os("RECAST_MENU_TEST_CHILD").is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "settings::tests::live_menu_changes_apply_and_persist",
                ])
                .env("RECAST_MENU_TEST_CHILD", "1")
                .env_remove("RECAST_SPLIT")
                .env_remove("RECAST_SMART_SELECTION")
                .env_remove("RECAST_PHRASE_COMPLETION")
                .env_remove("RECAST_SPELL")
                .env_remove("RECAST_COMPLETE")
                .env_remove("RECAST_SPELL_DIST")
                .env_remove("RECAST_EXCLUDE_APPS")
                .env_remove("RECAST_PREFER")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let control = crate::types::AppControl::new_for_test();
        std::env::set_var("RECAST_COMPLETION_SHORTCUT", "left_shift");
        let shortcuts = crate::config::Config::from_env();
        assert_eq!(shortcuts.completion_shortcut, "left_shift");
        assert_eq!(shortcuts.correction_shortcut, "right_shift");
        assert!(complaints(&[], &[], &[]).is_empty());
        std::env::set_var("RECAST_CORRECTION_SHORTCUT", "left_shift");
        assert_eq!(
            crate::config::Config::from_env().correction_shortcut,
            "none"
        );
        assert!(complaints(&[], &[], &[])
            .iter()
            .any(|message| message.contains("correction shortcut disabled")));
        std::env::remove_var("RECAST_CORRECTION_SHORTCUT");
        std::env::remove_var("RECAST_COMPLETION_SHORTCUT");
        assert!(same_live_setting("phrase_completion", None, Some("1")));
        assert!(crate::config::Config::global().phrase_completion);
        set_live(&control, "phrase_completion", "false").unwrap();
        assert!(!crate::config::Config::global().phrase_completion);
        assert!(!crate::config::Config::from_env().phrase_completion);
        assert!(crate::config::Config::global().complete_enabled);
        assert!(set_live(&control, "phrase_completion", "maybe").is_err());
        std::env::set_var("RECAST_PHRASE_COMPLETION", "1");
        assert!(crate::config::Config::from_env().phrase_completion);
        assert!(set_live(&control, "phrase_completion", "true").is_err());
        std::env::remove_var("RECAST_PHRASE_COMPLETION");
        set_live(&control, "phrase_completion", "true").unwrap();
        assert!(same_live_setting("split", None, Some("1")));
        let try_phrase = || {
            crate::explain::preview("goodmorning", crate::types::Language::English, None)
                .unwrap()
                .0
        };
        assert_eq!(try_phrase(), "good morning");
        set_live(&control, "split", "false").unwrap();
        assert!(!crate::config::Config::from_env().split_enabled);
        assert_eq!(try_phrase(), "goodmorning");
        assert!(set_live(&control, "split", "sometimes").is_err());
        std::env::set_var("RECAST_SPLIT", "1");
        assert!(set_live(&control, "split", "true").is_err());
        std::env::remove_var("RECAST_SPLIT");
        set_live(&control, "split", "true").unwrap();
        assert_eq!(try_phrase(), "good morning");
        assert!(crate::config::Config::from_env().split_enabled);

        assert!(!crate::config::Config::global().smart_selection);
        assert!(same_live_setting("smart_selection", None, Some("0")));
        assert!(!same_live_setting("smart_selection", None, Some("true")));
        set_live(&control, "smart_selection", "true").unwrap();
        assert!(crate::config::Config::global().smart_selection);
        assert!(crate::config::Config::from_env().smart_selection);
        assert_eq!(
            load_file(&file_path().unwrap()).settings["smart_selection"],
            "true"
        );
        assert!(set_live(&control, "smart_selection", "typo").is_err());
        std::env::set_var("RECAST_SMART_SELECTION", "0");
        assert!(!crate::config::Config::from_env().smart_selection);
        assert!(set_live(&control, "smart_selection", "false").is_err());
        std::env::remove_var("RECAST_SMART_SELECTION");
        set_live(&control, "smart_selection", "false").unwrap();
        use crate::config::LanguagePreference;
        assert_eq!(
            crate::config::Config::global().language_preference,
            LanguagePreference::Balanced
        );
        for preference in LanguagePreference::ALL {
            set_live(&control, "prefer", preference.value()).unwrap();
            assert_eq!(
                crate::config::Config::global().language_preference,
                preference
            );
            assert_eq!(
                load_file(&file_path().unwrap()).settings["prefer"],
                preference.value()
            );
        }
        assert!(set_live(&control, "prefer", "engish").is_err());
        std::env::set_var("RECAST_PREFER", "english");
        assert!(set_live(&control, "prefer", "balanced").is_err());
        assert_eq!(
            crate::config::Config::from_env().language_preference,
            LanguagePreference::English
        );
        std::env::remove_var("RECAST_PREFER");
        set_live(&control, "prefer", "english").unwrap();
        let keys: Vec<_> = "thbyrby".chars().zip("אינטרנט".chars()).collect();
        let mut history = crate::dictionary::History::default();
        let check = |current, run| {
            crate::dictionary::check_and_correct(
                &keys,
                |k| Some(k.0),
                |k| Some(k.1),
                |_| false,
                run,
                crate::dictionary::en_dict(),
                crate::dictionary::he_dict(),
                Some(current),
                false,
                |_| crate::layout::LayoutSwitch::Switched,
            )
        };
        for _ in 0..3 {
            let outcome = check(crate::types::Language::English, history.run());
            assert!(outcome.fix.is_none());
            assert!(
                outcome.lang.is_none(),
                "a rejected switch must not seed language history"
            );
            assert!(outcome
                .details
                .contains("Layout preserved by language preference"));
        }
        for _ in 0..2 {
            let outcome = check(crate::types::Language::Hebrew, history.run());
            assert!(outcome.fix.is_none());
            history.push(outcome.lang.unwrap());
        }
        assert!(check(crate::types::Language::English, history.run())
            .fix
            .is_some());
        set_live(&control, "prefer", "balanced").unwrap();
        let dict = crate::dictionary::Dict::of(&["hello"]);
        let freq = crate::dictionary::Freq::of(&[("hello", 1)]);
        assert_eq!(
            crate::spell::correct("helo", dict, freq).as_deref(),
            Some("hello")
        );
        let previous = crate::config::Config::global();
        for _ in 0..5 {
            control.record_fix("helo", "hello", crate::types::FixKind::Spelling);
            control.record_undo(None);
        }
        assert!(control.tighten_hint().is_some());
        set_live(&control, "spell", "false").unwrap();
        assert!(control.tighten_hint().is_none());
        assert!(
            previous.spell_enabled,
            "in-flight searches keep their snapshot"
        );
        assert!(crate::spell::correct("helo", dict, freq).is_none());
        set_live(&control, "spell", "true").unwrap();
        assert!(control.tighten_hint().is_some());
        assert_eq!(
            crate::spell::correct("helo", dict, freq).as_deref(),
            Some("hello")
        );
        set_live(&control, "complete", "false").unwrap();
        assert!(crate::complete::completions("hel", dict, freq).is_empty());
        set_live(&control, "complete", "true").unwrap();
        assert_eq!(crate::complete::completions("hel", dict, freq), ["hello"]);
        set_live(&control, "spell_dist", "1").unwrap();
        assert_eq!(crate::config::Config::global().spell_max_dist, 1);
        assert!(control.tighten_hint().is_none());
        assert!(set_live(&control, "spell_dist", "4").is_err());
        set_app_mode(&control, "Editor", crate::config::AppMode::Off).unwrap();
        assert_eq!(
            *crate::types::lock_forgiving(&control.excluded_apps),
            ["editor"]
        );
        assert_eq!(
            load_file(&file_path().unwrap()).settings["exclude_apps"],
            "editor"
        );
        set_app_mode(&control, "EDITOR", crate::config::AppMode::Full).unwrap();
        assert!(crate::types::lock_forgiving(&control.excluded_apps).is_empty());
        use crate::config::AppMode;
        set_app_mode(&control, "Editor", AppMode::ManualOnly).unwrap();
        assert_eq!(control.app_mode(Some("EDITOR")), Some(AppMode::ManualOnly));
        assert_eq!(control.app_mode(None), None);
        assert_eq!(
            load_file(&file_path().unwrap()).settings["manual_only_apps"],
            "editor"
        );
        set_app_mode(&control, "Editor", AppMode::LayoutOnly).unwrap();
        assert!(crate::types::lock_forgiving(&control.manual_only_apps).is_empty());
        assert_eq!(control.app_mode(Some("EDITOR")), Some(AppMode::LayoutOnly));
        assert_eq!(
            load_file(&file_path().unwrap()).settings["layout_only_apps"],
            "editor"
        );
        assert_eq!(control.app_mode(None), None);
        assert!(set_app_mode(&control, "bad,id", AppMode::Off).is_err());
        set_app_mode(&control, "Editor", AppMode::Off).unwrap();
        assert!(crate::types::lock_forgiving(&control.layout_only_apps).is_empty());
        assert_eq!(
            load_file(&file_path().unwrap()).settings["exclude_apps"],
            "editor"
        );
        set_app_mode(&control, "Org.Example#Client", AppMode::Off).unwrap();
        set_app_mode(&control, "Layout#Client", AppMode::LayoutOnly).unwrap();
        assert_eq!(
            control.app_mode(Some("Org.Example#Client")),
            Some(AppMode::Off)
        );
        assert_eq!(
            control.app_mode(Some("Layout#Client")),
            Some(AppMode::LayoutOnly)
        );
        assert_eq!(
            load_file(&file_path().unwrap()).settings["layout_only_apps"],
            "layout#client"
        );
        set_live(
            &control,
            "exclude_apps",
            "Editor, Org.Example#Client, CLI#Client",
        )
        .unwrap();
        assert_eq!(control.app_mode(Some("CLI#Client")), Some(AppMode::Off));
        assert_eq!(
            load_file(&file_path().unwrap()).settings["exclude_apps"],
            "Editor, Org.Example#Client, CLI#Client"
        );
        set_live(&control, "undo_shortcut", "right_ctrl").unwrap();
        assert_eq!(crate::config::Config::global().undo_shortcut, "right_ctrl");
        assert!(set_live(&control, "undo_shortcut", "ctrl+z").is_err());
        assert!(set_live(&control, "completion_shortcut", "left_ctrl").is_err());
        assert_eq!(
            crate::config::Config::global().completion_shortcut,
            "right_shift"
        );
        assert!(set_live(&control, "action_shortcut", "right_shift").is_err());
        assert!(set_live(&control, "correction_shortcut", "right_shift").is_err());
        assert!(set_live(&control, "correction_shortcut", "left_ctrl").is_err());
        assert!(set_live(&control, "correction_shortcut", "tab").is_err());
        set_live(&control, "correction_shortcut", "none").unwrap();
        set_live(&control, "action_shortcut", "left_shift").unwrap();
        assert!(set_live(&control, "completion_shortcut", "right_ctrl").is_err());
        set_live(&control, "completion_shortcut", "left_ctrl").unwrap();
        assert_eq!(
            load_file(&file_path().unwrap()).settings["completion_shortcut"],
            "left_ctrl"
        );
        assert_eq!(
            load_file(&file_path().unwrap()).settings["action_shortcut"],
            "left_shift"
        );
        assert!(set_live(&control, "undo_shortcut", "left_ctrl").is_err());
        assert!(set_live(&control, "action_shortcut", "ctrl+z").is_err());
        assert!(set_live(&control, "completion_shortcut", "tab").is_err());
        std::env::set_var("RECAST_ACTION_SHORTCUT", "ctrl");
        assert!(set_live(&control, "action_shortcut", "none").is_err());
        std::env::remove_var("RECAST_ACTION_SHORTCUT");
        set_live(&control, "action_shortcut", "none").unwrap();
        set_live(&control, "completion_shortcut", "none").unwrap();
        set_live(&control, "correction_shortcut", "right_shift").unwrap();
        assert_eq!(
            load_file(&file_path().unwrap()).settings["correction_shortcut"],
            "right_shift"
        );
        std::env::set_var("RECAST_CORRECTION_SHORTCUT", "left_shift");
        assert!(set_live(&control, "correction_shortcut", "none").is_err());
        std::env::remove_var("RECAST_CORRECTION_SHORTCUT");
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;

            let invalid = std::ffi::OsStr::from_bytes(&[0xff]);
            for key in ["RECAST_SPELL", "RECAST_EXCLUDE_APPS"] {
                std::env::set_var(key, invalid);
            }
            let warnings = complaints(&[], &[], crate::config::ALL_KEYS);
            for key in ["RECAST_SPELL", "RECAST_EXCLUDE_APPS"] {
                assert!(warnings
                    .iter()
                    .any(|warning| warning.starts_with(&format!("{key} is not valid Unicode"))));
            }
            set_live(&control, "spell", "false").unwrap();
            assert!(!crate::config::Config::global().spell_enabled);
            set_live(&control, "spell", "true").unwrap();
            set_app_mode(&control, "InvalidOverrideEditor", AppMode::Off).unwrap();
            assert_eq!(
                control.app_mode(Some("InvalidOverrideEditor")),
                Some(AppMode::Off)
            );
            for key in ["RECAST_SPELL", "RECAST_EXCLUDE_APPS"] {
                std::env::remove_var(key);
            }
        }
        std::fs::write(file_path().unwrap(), [0xff]).unwrap();
        assert!(set_app_mode(&control, "Editor", AppMode::Full).is_err());
        assert_eq!(control.app_mode(Some("Editor")), Some(AppMode::Off));
        assert!(set_live(&control, "spell", "false").is_err());
        assert!(crate::config::Config::global().spell_enabled);
        std::fs::remove_file(file_path().unwrap()).unwrap();
    }

    #[test]
    fn windows_utf8_files_keep_the_first_setting_on_read_and_save() {
        let path = std::env::temp_dir().join(format!("recast-bom-{}.toml", std::process::id()));
        std::fs::write(&path, "\u{feff}spell = false\r\ncomplete = true\r\n").unwrap();
        assert_eq!(load_file(&path).settings["spell"], "false");
        save_value(&path, "spell", "true").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path)
                .unwrap()
                .matches("spell =")
                .count(),
            1
        );
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .starts_with("spell = \"true\"\r\n"));
        assert_eq!(load_file(&path).settings["complete"], "true");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn menu_settings_preserve_other_settings_and_refuse_unreadable_files() {
        let dir = std::env::temp_dir().join(format!("recast-menu-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "# My settings\nspell = true # keep this note\nSPELL = true # second note\nexclude_apps = \"Code.exe\"",
        )
        .unwrap();
        save_value(&path, "spell", "false").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "# My settings\nspell = \"false\" # keep this note\n# second note\nexclude_apps = \"Code.exe\""
        );
        save_value(&path, "exclude_apps", "Code.exe, Terminal.exe").unwrap();
        assert_eq!(
            load_file(&path).settings["exclude_apps"],
            "Code.exe, Terminal.exe"
        );
        let previously_validated = read_optional_user_text(&path).unwrap();
        let external = "exclude_apps = \"Code.exe, Secret.exe\"\n";
        std::fs::write(&path, external).unwrap();
        let error = save_values(
            &path,
            previously_validated.as_deref(),
            &[("exclude_apps", "Code.exe, Terminal.exe")],
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), external);
        assert!(!path
            .with_extension(format!("{}.tmp", std::process::id()))
            .exists());
        save_value(&path, "spell", "false").unwrap();
        assert_eq!(
            load_file(&path).settings["exclude_apps"],
            "Code.exe, Secret.exe"
        );
        std::fs::write(&path, [0xff]).unwrap();
        assert!(save_value(&path, "spell", "true").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), [0xff]);
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn oversized_files_are_never_parsed_as_prefixes_or_overwritten_on_save() {
        let dir = std::env::temp_dir().join(format!("recast-size-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("config.toml");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(USER_FILE_LIMIT + 1).unwrap();
        drop(file);
        assert!(load_file(&path).read_error.is_some());
        assert!(save_value(&path, "spell", "true").is_err());
        assert_eq!(path.metadata().unwrap().len(), USER_FILE_LIMIT + 1);
        assert!(check_file_size(USER_FILE_LIMIT).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saves_can_retry_after_a_pid_is_reused() {
        let dir = std::env::temp_dir().join(format!("recast-save-retry-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("config.toml");
        let stalled = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&stalled, "previous snapshot").unwrap();

        save_value(&path, "spell", "false").unwrap();
        assert_eq!(load_file(&path).settings["spell"], "false");
        assert_eq!(
            std::fs::read_to_string(&stalled).unwrap(),
            "previous snapshot"
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_config_is_optional_but_unreadable_config_is_an_error() {
        let dir = std::env::temp_dir().join(format!("recast-config-read-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("config.toml");
        assert!(load_file(&path).read_error.is_none());
        std::fs::write(&path, b"exclude_apps = \"Editor\"\n").unwrap();
        assert_eq!(load_file(&path).settings["exclude_apps"], "Editor");
        std::fs::write(&path, [0xff]).unwrap();
        assert!(load_file(&path).read_error.is_some());
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(load_file(&path).read_error.is_some());
        std::fs::remove_dir(&path).unwrap();
        #[cfg(unix)]
        {
            nix::unistd::mkfifo(&path, nix::sys::stat::Mode::S_IRWXU).unwrap();
            assert!(load_file(&path)
                .read_error
                .unwrap()
                .contains("Expected a regular file"));
            std::fs::remove_file(&path).unwrap();
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("missing"), &path).unwrap();
            assert!(load_file(&path).read_error.is_some());
            std::fs::remove_file(&path).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn the_file_key_is_the_env_name_without_its_prefix() {
        assert_eq!(file_key("RECAST_SPELL_DIST"), "spell_dist");
        assert_eq!(file_key("RECAST_INJECT_BATCH_GAP"), "inject_batch_gap");
        // Already a file key, or something that never had the prefix: left
        // alone rather than mangled.
        assert_eq!(file_key("spell_dist"), "spell_dist");
    }

    #[test]
    fn comments_and_blank_lines_are_not_settings() {
        let t = parse(
            "\
# a comment

spell_dist = 1

  # an indented comment
spell_min = 5
",
        );
        assert_eq!(t.settings.get("spell_dist").map(String::as_str), Some("1"));
        assert_eq!(t.settings.get("spell_min").map(String::as_str), Some("5"));
        assert_eq!(t.settings.len(), 2);
        assert!(t.malformed.is_empty(), "a comment is not a broken line");
    }

    #[test]
    fn quotes_and_whitespace_are_stripped_from_both_sides() {
        let t = parse("  SPELL  =  \"0\"  \nsplit=1\n");
        // Keys fold to lowercase, so a user shouting at the file still gets the
        // setting they asked for.
        assert_eq!(t.settings.get("spell").map(String::as_str), Some("0"));
        assert_eq!(t.settings.get("split").map(String::as_str), Some("1"));
    }

    #[test]
    fn uncommented_sample_values_parse_as_written() {
        let t = parse("personal = false # privacy-sensitive\nspell_min = 4 # shortest word\n");
        assert_eq!(
            t.settings.get("personal").map(String::as_str),
            Some("false")
        );
        assert_eq!(t.settings.get("spell_min").map(String::as_str), Some("4"));
        assert_eq!(parse_flag(t.settings["personal"].as_str()), Some(false));
        assert_eq!(parse_flag("TRUE"), Some(true));
        assert_eq!(parse_flag("yes"), None);
    }

    #[test]
    fn a_line_without_an_equals_costs_only_that_line_and_is_reported() {
        let t = parse("# fine\nthis is not a setting\nspell = 0\n");
        assert_eq!(t.settings.len(), 1);
        assert_eq!(t.settings.get("spell").map(String::as_str), Some("0"));
        // The line number is what makes the complaint actionable, and it counts
        // every line including the comments — the user is looking at the file.
        assert_eq!(t.malformed, vec![2]);
    }

    #[test]
    fn a_value_containing_an_equals_keeps_it() {
        // `split_once`, not `split`: nothing here needs it today, but a value
        // truncated at its second `=` is the kind of bug that only shows up
        // once some future setting takes a string.
        let t = parse("key = a=b\n");
        assert_eq!(t.settings.get("key").map(String::as_str), Some("a=b"));
    }

    #[test]
    fn numeric_loading_and_diagnostics_share_type_and_range_limits() {
        for value in ["4", "256", "-1", "l", "18446744073709551616"] {
            assert!(parse_number("RECAST_SPELL_DIST", value).is_err(), "{value}");
        }
        for value in ["0", "1", " 3 "] {
            assert!(parse_number("RECAST_SPELL_DIST", value).is_ok());
        }
        assert_eq!(
            parse_number("RECAST_SPELL_RANK", "4294967295"),
            Ok(u32::MAX as u64)
        );
        assert!(parse_number("RECAST_COMPLETE_RANK", "4294967296").is_err());
        assert_eq!(parse_number("RECAST_INJECT_BATCH_GAP", "0"), Ok(0));
        assert_eq!(
            parse_number("RECAST_INJECT_SETTLE", "18446744073709551615"),
            Ok(u64::MAX)
        );
        let parsed = parse("exclude_apps = \"Code.exe, com.apple.Terminal\" # exact IDs\n");
        assert_eq!(
            crate::config::parse_excluded_apps(&parsed.settings["exclude_apps"]),
            ["code.exe", "com.apple.terminal"]
        );
    }

    /// The sample is the only documentation of the file format that the user
    /// can actually edit, so a key in it that the program does not read would
    /// be worse than no sample at all.
    #[test]
    fn every_key_in_the_sample_is_a_real_setting() {
        let sample = sample();
        let known: Vec<String> = crate::config::ALL_KEYS
            .iter()
            .map(|k| file_key(k))
            .collect();
        let mut found = 0;
        for line in sample.lines() {
            let Some(line) = line.strip_prefix('#') else {
                continue;
            };
            // Only the `#key = value` lines; prose comments have no `=` before
            // any whitespace-free head, and are filtered by the key test below.
            let Some((key, _)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            if key.is_empty() || key.contains(char::is_whitespace) {
                continue;
            }
            assert!(
                known.contains(&key.to_string()),
                "the sample offers `{key}`, which nothing reads"
            );
            found += 1;
        }
        assert_eq!(
            found,
            crate::config::ALL_KEYS.len(),
            "the sample shows {found} settings but there are {}",
            crate::config::ALL_KEYS.len()
        );
    }
}
