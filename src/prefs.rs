//! Small pieces of state ReCast keeps between runs, and the OS hooks for
//! starting itself at login.
//!
//! Everything here is best-effort by design: a missing config directory, a
//! read-only home, a `launchctl` that refuses — none of it is worth failing
//! startup over. An unreadable correction switch keeps correction off until
//! the user can check the file or enable it explicitly. What it stores is
//! deliberately tiny (a switch, a marker); the *user's* files, `abbrev.txt` and
//! `ignore.txt`, stay in `crate::complete` where they are read.

use crate::complete::user_path;

/// The enabled/disabled switch, remembered across restarts. Turning the app off
/// is a decision about how the machine should behave, not about this run of the
/// process — before this, a reboot (or a `systemctl restart`) silently undid it
/// and text started being rewritten again with no one having asked.
const STATE_FILE: &str = "state.txt";

/// Marker for "this user has seen a correction happen at least once", written
/// the first time one lands. Its existence is the whole content — see
/// [`crate::notify::first_correction_hint`].
const WELCOME_FILE: &str = "welcomed";

/// A first run starts enabled. A read error could hide an explicit opt-out.
pub fn load_enabled() -> bool {
    let Some(path) = user_path(STATE_FILE) else {
        return true;
    };
    match crate::settings::read_optional_user_text(&path) {
        Ok(Some(text)) => parse_enabled(&text),
        Ok(None) => true,
        Err(error) => {
            eprintln!("Could not read {}: {error}. Correction stays disabled until you enable it or fix the file and restart.", path.display());
            false
        }
    }
}

/// The switch as written in the state file. Anything unrecognised reads as
/// enabled: a file we can't make sense of should leave the app working, not
/// silently switched off with no way to tell why.
fn parse_enabled(text: &str) -> bool {
    for line in text.lines() {
        if let Some(value) = line.trim().strip_prefix("enabled=") {
            return value.trim() != "0";
        }
    }
    true
}

/// Remember the enabled state across runs.
pub fn save_enabled(enabled: bool) -> std::io::Result<()> {
    write_user_file(
        STATE_FILE,
        &format!(
            "# Written by ReCast — the state of the Enable/Disable switch.\nenabled={}\n",
            u8::from(enabled)
        ),
    )
}

/// Whether the user has already been told, once, that corrections can be taken
/// back.
pub fn welcomed() -> bool {
    user_path(WELCOME_FILE).is_some_and(|p| p.exists())
}

/// Record that the one-time hint has been shown.
pub fn mark_welcomed() {
    let _ = write_user_file(
        WELCOME_FILE,
        "ReCast has shown its one-time hint about the undo gesture.\n\
         Delete this file to see it again.\n",
    );
}

/// Write one of our own small files under the config directory, creating the
/// directory if it isn't there yet.
fn write_user_file(name: &str, contents: &str) -> std::io::Result<()> {
    let path = user_path(name).ok_or_else(|| std::io::Error::other("No config directory"))?;
    crate::settings::write_atomic(&path, contents)
}

// ---------------------------------------------------------------------------
// Start at login
// ---------------------------------------------------------------------------
//
// `make service` / `deploy.ps1 -Target service` already register ReCast at
// login, but they are the install path — someone who was handed the binary, or
// who ran it once to try it, has no way to say "keep doing this" without going
// back to a shell. The tray checkbox writes the same launchd agent or toggles
// the Windows installer's existing task. Windows copies installed without a
// task use the per-user Run entry instead.

/// Whether ReCast is registered to start at login. `None` on platforms where
/// this isn't wired up, which is how the tray knows to leave the item out.
pub fn autostart_enabled() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        Some(macos_autostart::is_enabled())
    }
    #[cfg(target_os = "windows")]
    {
        Some(windows_autostart::is_enabled())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

/// Register or unregister ReCast at login. Returns whether the change stuck, so
/// the caller can leave the menu item alone rather than lie about it.
///
/// Only the tray checkbox calls it; Linux registers its autostart through
/// `make service` (a systemd user unit), which is not something to toggle from
/// under it.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn set_autostart(enable: bool) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_autostart::set(enable)
    }
    #[cfg(target_os = "windows")]
    {
        windows_autostart::set(enable)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

#[cfg(any(target_os = "windows", test))]
fn update_windows_registration<T>(
    task_exists: bool,
    enabled: bool,
    previous: Option<&T>,
    desired: Option<&T>,
    mut write_run: impl FnMut(Option<&T>) -> bool,
    set_task_enabled: impl FnOnce(bool) -> bool,
) -> bool {
    if !write_run(if task_exists { None } else { desired }) {
        return false;
    }
    if !task_exists || set_task_enabled(enabled) {
        return true;
    }
    // A failed task update must not discard the previous login registration.
    let _ = write_run(previous);
    false
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
const AUTOSTART_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5);

#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn cached_autostart_enabled(
    cached: &mut Option<(std::time::Instant, bool)>,
    fallback: bool,
    now: impl Fn() -> std::time::Instant,
    query: impl FnOnce() -> Result<Option<bool>, ()>,
) -> bool {
    if let Some((updated, enabled)) = *cached {
        if now().saturating_duration_since(updated) < AUTOSTART_CACHE_TTL {
            return enabled;
        }
    }
    let enabled = match query() {
        Ok(state) => state == Some(true),
        Err(()) => cached.map_or(fallback, |(_, enabled)| enabled),
    };
    // Timestamp completion so a slow query does not expire its own result.
    *cached = Some((now(), enabled));
    enabled
}

#[cfg(any(target_os = "macos", test))]
mod macos_autostart {
    use std::io::Read;
    use std::path::{Path, PathBuf};
    #[cfg(target_os = "macos")]
    use std::process::Command;

    /// Same label the Makefile's `service-macos` target uses, so the checkbox
    /// and the install script own one agent between them rather than two that
    /// would both launch a copy.
    const LABEL: &str = "org.recast";

    #[cfg(target_os = "macos")]
    fn plist_path() -> Option<PathBuf> {
        Some(
            dirs::home_dir()?
                .join("Library/LaunchAgents")
                .join(format!("{LABEL}.plist")),
        )
    }

    #[cfg(target_os = "macos")]
    fn cached_state() -> &'static std::sync::Mutex<Option<(std::time::Instant, bool)>> {
        static STATE: std::sync::Mutex<Option<(std::time::Instant, bool)>> =
            std::sync::Mutex::new(None);
        &STATE
    }

    #[cfg(target_os = "macos")]
    pub fn is_enabled() -> bool {
        if !plist_path().is_some_and(|path| path.exists()) {
            return false;
        }
        let Ok(mut cached) = cached_state().lock() else {
            return true;
        };
        // The plist indicates registration when launchd has not answered yet.
        super::cached_autostart_enabled(&mut cached, true, std::time::Instant::now, || {
            let domain = format!("gui/{}", unsafe { nix::libc::getuid() });
            let disabled = Command::new("/bin/launchctl")
                .args(["print-disabled", &domain])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .and_then(|out| launch_agent_disabled(&String::from_utf8_lossy(&out.stdout)));
            disabled.map(|disabled| Some(!disabled)).ok_or(())
        })
    }

    fn launch_agent_disabled(listing: &str) -> Option<bool> {
        let mut lines = listing.trim_start().lines().map(str::trim);
        if lines.next()? != "disabled services = {" {
            return None;
        }
        for line in lines {
            if line == "}" {
                return Some(false);
            }
            if let Some((key, value)) = line.split_once("=>") {
                if key.trim() == format!("\"{LABEL}\"") {
                    return match value.trim().trim_end_matches([',', ';']) {
                        "true" | "disabled" => Some(true),
                        "false" | "enabled" => Some(false),
                        _ => None,
                    };
                }
            }
        }
        None
    }

    #[cfg(target_os = "macos")]
    pub fn set(enable: bool) -> bool {
        let Some(path) = plist_path() else {
            return false;
        };
        let Some(library) = path.parent().and_then(Path::parent) else {
            return false;
        };
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let changed = set_with(
            &path,
            &exe,
            &library.join("Logs/ReCast"),
            unsafe { nix::libc::getuid() },
            enable,
            |args| {
                Command::new("/bin/launchctl")
                    .args(args)
                    .status()
                    .is_ok_and(|status| status.success())
            },
        );
        if changed {
            *crate::types::lock_forgiving(cached_state()) =
                Some((std::time::Instant::now(), enable));
        }
        changed
    }

    fn set_with(
        path: &Path,
        exe: &Path,
        log_dir: &Path,
        uid: u32,
        enable: bool,
        mut run: impl FnMut(&[&str]) -> bool,
    ) -> bool {
        if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return false;
        }
        let previous = match crate::settings::open_user_file(path).and_then(|mut file| {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            Ok(bytes)
        }) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return false,
        };
        let changed = if enable {
            if std::fs::create_dir_all(log_dir).is_err() {
                return false;
            }
            let escape_path = |path: &Path| {
                path.to_string_lossy()
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
            };
            let executable = escape_path(exe);
            let logs = escape_path(log_dir);
            // KeepAlive lets launchd restart a tap the OS tore down.
            let plist = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{executable}</string>
    </array>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><true/>
    <key>StandardOutPath</key><string>{logs}/recast.out.log</string>
    <key>StandardErrorPath</key><string>{logs}/recast.err.log</string>
</dict>
</plist>
"#
            );
            crate::settings::write_atomic(path, &plist)
        } else {
            match std::fs::remove_file(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                result => result,
            }
        };
        if changed.is_err() {
            return false;
        }
        // Change future login registration without stopping this process or
        // starting another copy. Loading/unloading the agent would do both.
        let target = format!("gui/{uid}/{LABEL}");
        if run(&[if enable { "enable" } else { "disable" }, &target]) {
            return true;
        }
        // A failed launchd update must not replace or discard the old plist.
        if let Some(previous) = previous {
            let _ = crate::settings::write_atomic_bytes(path, &previous);
        } else {
            let _ = std::fs::remove_file(path);
        }
        false
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn test_dir(name: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!(
                "recast-macos-autostart-{name}-{}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        #[test]
        fn disabled_overrides_match_only_the_recast_service() {
            assert_eq!(
                launch_agent_disabled(
                    "\n\tdisabled services = {\n\t\t\"org.recast\" => disabled\n\t}\n"
                ),
                Some(true)
            );
            assert_eq!(
                launch_agent_disabled("disabled services = {\n \"org.recast\" => enabled\n}\n"),
                Some(false)
            );
            assert_eq!(
                launch_agent_disabled("disabled services = {\n \"org.recast\" => true\n}\n"),
                Some(true)
            );
            assert_eq!(
                launch_agent_disabled("disabled services = {\n \"org.recast\" => false\n}\n"),
                Some(false)
            );
            assert_eq!(
                launch_agent_disabled("disabled services = {\n \"org.recast.other\" => true\n}\n"),
                Some(false)
            );
            assert_eq!(launch_agent_disabled("unrecognized response"), None);
            assert_eq!(
                launch_agent_disabled("disabled services = {\n \"org.recast\" => invalid\n}\n"),
                None
            );
        }

        #[test]
        fn toggling_registration_preserves_the_running_launch_agent() {
            let dir = test_dir("toggle");
            let path = dir.join("org.recast.plist");
            let logs = dir.join("Logs/ReCast");
            let exe = Path::new("/Applications/ReCast.app/Contents/MacOS/recast");
            for enable in [true, true, false, false] {
                let mut commands = Vec::new();
                assert!(set_with(&path, exe, &logs, 501, enable, |args| {
                    commands.push(args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
                    true
                }));
                assert_eq!(
                    commands,
                    [vec![
                        if enable { "enable" } else { "disable" }.to_string(),
                        "gui/501/org.recast".into()
                    ]]
                );
                assert_eq!(path.exists(), enable);
                if enable {
                    assert!(std::fs::read_to_string(&path)
                        .unwrap()
                        .contains("<key>KeepAlive</key><true/>"));
                }
            }
            std::fs::remove_dir_all(dir).unwrap();
        }

        #[test]
        fn failed_registration_commands_preserve_the_previous_plist() {
            let dir = test_dir("failure");
            let path = dir.join("org.recast.plist");
            let logs = dir.join("Logs/ReCast");
            let exe = Path::new("/Applications/new-recast");
            let binary_plist = b"bplist00\xd1\x01\x02ULabelZorg.recast\x08\x0b\x11\
                \x00\x00\x00\x00\x00\x00\x01\x01\x00\x00\x00\x00\x00\x00\x00\x03\
                \x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x1c";
            for previous in [
                None,
                Some(b"previous registration\n".as_slice()),
                Some(binary_plist.as_slice()),
            ] {
                for enable in [false, true] {
                    match previous {
                        Some(text) => std::fs::write(&path, text).unwrap(),
                        None => {
                            let _ = std::fs::remove_file(&path);
                        }
                    }
                    let mut called = false;
                    assert!(!set_with(&path, exe, &logs, 501, enable, |_| {
                        called = true;
                        false
                    }));
                    assert!(called);
                    assert_eq!(std::fs::read(&path).ok().as_deref(), previous);
                }
            }
            assert!(set_with(&path, exe, &logs, 501, false, |_| true));
            assert!(!path.exists());
            std::fs::remove_dir_all(dir).unwrap();
        }

        #[test]
        fn failed_file_updates_do_not_change_launchd_registration() {
            let dir = test_dir("file-failure");
            let path = dir.join("org.recast.plist");
            let logs = dir.join("Logs/ReCast");
            let exe = Path::new("/Applications/recast");
            std::fs::create_dir(&path).unwrap();
            for enable in [false, true] {
                assert!(!set_with(&path, exe, &logs, 501, enable, |_| {
                    panic!("unreadable registration must leave launchd untouched")
                }));
            }
            std::fs::remove_dir(&path).unwrap();
            std::fs::write(&path, "previous registration\n").unwrap();
            let temp = path.with_extension(format!("{}.tmp", std::process::id()));
            std::fs::create_dir(&temp).unwrap();
            assert!(!set_with(&path, exe, &logs, 501, true, |_| {
                panic!("failed save must leave launchd untouched")
            }));
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                "previous registration\n"
            );
            std::fs::remove_dir_all(dir).unwrap();
        }

        #[test]
        fn launch_agent_paths_escape_xml_metacharacters() {
            let dir = test_dir("xml");
            let path = dir.join("org.recast.plist");
            let logs = dir.join("Work & Play");
            let exe = Path::new("/Applications/Work & <Play>/ReCast.app/Contents/MacOS/recast");
            assert!(set_with(&path, exe, &logs, 501, true, |_| true));
            let plist = std::fs::read_to_string(path).unwrap();
            assert!(plist.contains(
                "/Applications/Work &amp; &lt;Play&gt;/ReCast.app/Contents/MacOS/recast"
            ));
            assert!(logs.is_dir());
            assert!(plist.contains("Work &amp; Play/recast.out.log"));
            assert!(plist.contains("Work &amp; Play/recast.err.log"));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        cached_autostart_enabled, parse_enabled, update_windows_registration, AUTOSTART_CACHE_TTL,
    };

    #[test]
    fn windows_task_cache_refreshes_external_changes_and_recovers_from_errors() {
        use std::{cell::Cell, time::Instant};

        let clock = Cell::new(Instant::now());
        let task = Cell::new(Ok(None));
        let queries = Cell::new(0);
        let read = |cache: &mut Option<(Instant, bool)>| {
            cached_autostart_enabled(
                cache,
                false,
                || clock.get(),
                || {
                    queries.set(queries.get() + 1);
                    task.get()
                },
            )
        };
        let mut cache = None;
        assert!(!read(&mut cache));
        assert_eq!(queries.get(), 1);

        for (state, expected) in [(Ok(Some(true)), true), (Ok(Some(false)), false)] {
            let previous = !expected;
            task.set(state);
            let before = queries.get();
            clock.set(clock.get() + AUTOSTART_CACHE_TTL - std::time::Duration::from_millis(1));
            assert_eq!(read(&mut cache), previous);
            assert_eq!(queries.get(), before, "rendering must reuse a fresh result");
            clock.set(clock.get() + std::time::Duration::from_millis(1));
            assert_eq!(read(&mut cache), expected);
            assert_eq!(queries.get(), before + 1);
        }

        task.set(Err(()));
        clock.set(clock.get() + AUTOSTART_CACHE_TTL);
        assert!(!read(&mut cache));
        let before = queries.get();
        task.set(Ok(Some(true)));
        assert!(!read(&mut cache));
        assert_eq!(queries.get(), before);
        clock.set(clock.get() + AUTOSTART_CACHE_TTL);
        assert!(read(&mut cache), "a query failure must expire too");
        assert_eq!(queries.get(), before + 1);

        task.set(Err(()));
        clock.set(clock.get() + AUTOSTART_CACHE_TTL);
        assert!(
            read(&mut cache),
            "a query error does not disable a known task"
        );
        task.set(Ok(None));
        assert!(
            read(&mut cache),
            "failed queries still observe the retry interval"
        );
        clock.set(clock.get() + AUTOSTART_CACHE_TTL);
        assert!(
            !read(&mut cache),
            "a successful query can confirm task removal"
        );
    }

    #[test]
    fn launch_agent_cache_keeps_confirmed_disable_when_query_fails() {
        use std::time::Instant;

        let start = Instant::now();
        let mut cache = None;
        assert!(cached_autostart_enabled(
            &mut cache,
            true,
            || start,
            || Err(())
        ));
        let disabled_at = start + AUTOSTART_CACHE_TTL;
        assert!(!cached_autostart_enabled(
            &mut cache,
            true,
            || disabled_at,
            || Ok(Some(false))
        ));
        assert!(!cached_autostart_enabled(
            &mut cache,
            true,
            || disabled_at + AUTOSTART_CACHE_TTL,
            || Err(())
        ));
    }

    #[test]
    fn failed_task_updates_restore_the_previous_run_value() {
        for enabled in [false, true] {
            let previous = Some("previous executable");
            let mut saved = previous;
            let mut writes = Vec::new();
            assert!(!update_windows_registration(
                true,
                enabled,
                previous.as_ref(),
                Some(&"new executable"),
                |value| {
                    saved = value.copied();
                    writes.push(saved);
                    true
                },
                |_| false,
            ));
            assert_eq!(saved, previous);
            assert_eq!(writes, [None, previous]);
        }
    }

    #[test]
    fn a_failed_run_update_preserves_the_scheduled_registration() {
        assert!(!update_windows_registration(
            true,
            false,
            Some(&"previous executable"),
            Some(&"new executable"),
            |_| false,
            |_| panic!("the scheduled task must survive a failed registry write"),
        ));
    }

    #[test]
    fn an_existing_task_keeps_its_definition_and_running_instance() {
        for initial_enabled in [false, true] {
            for enabled in [false, true] {
                let definition = ("installed executable", "logon", 3, 60);
                let mut task = (initial_enabled, definition, true);
                let previous = Some("duplicate Run entry");
                let mut saved = previous;
                assert!(update_windows_registration(
                    true,
                    enabled,
                    previous.as_ref(),
                    Some(&"new executable"),
                    |value| {
                        saved = value.copied();
                        true
                    },
                    |enabled| {
                        task.0 = enabled;
                        true
                    },
                ));
                assert_eq!(saved, None);
                assert_eq!(task, (enabled, definition, true));
            }
        }
    }

    #[test]
    fn an_install_without_a_task_keeps_using_the_run_entry() {
        for enabled in [false, true] {
            let previous = Some("previous executable");
            let desired = enabled.then_some("new executable");
            let mut saved = previous;
            assert!(update_windows_registration(
                false,
                enabled,
                previous.as_ref(),
                desired.as_ref(),
                |value| {
                    saved = value.copied();
                    true
                },
                |_| panic!("the UI must not create a scheduled task"),
            ));
            assert_eq!(saved, desired);
        }
    }

    #[test]
    fn reads_the_switch_back() {
        assert!(!parse_enabled("enabled=0\n"));
        assert!(parse_enabled("enabled=1\n"));
        assert!(!parse_enabled("# a comment\nenabled=0\n"));
    }

    #[test]
    fn correction_switch_reports_a_failed_save_without_leaving_correction_on() {
        const CHILD: &str = "RECAST_SWITCH_SAVE_TEST";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "prefs::tests::correction_switch_reports_a_failed_save_without_leaving_correction_on",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
            return;
        }

        let control = crate::types::AppControl::new_for_test();
        let state = super::user_path(super::STATE_FILE).unwrap();
        control.set_enabled(true).unwrap();
        let temp = state.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::create_dir(&temp).unwrap();

        let error = control.set_enabled(false).unwrap_err();
        assert!(error.contains("only to this session"), "{error}");
        assert!(!control.is_switched_on());
        assert!(super::load_enabled());

        std::fs::remove_dir(temp).unwrap();
        control.set_enabled(false).unwrap();
        assert!(!super::load_enabled());
        std::fs::remove_dir_all(state.parent().unwrap()).unwrap();
    }

    #[test]
    fn unrecognized_state_keys_keep_the_first_run_default() {
        assert!(parse_enabled(""));
        assert!(parse_enabled("nonsense\n"));
        // Not the key we write, so not an answer to the question.
        assert!(parse_enabled("disabled=1\n"));
    }
}

#[cfg(target_os = "windows")]
mod windows_autostart {
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::ptr;
    use std::sync::Mutex;
    use std::time::Instant;

    use winapi::shared::winerror::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use winapi::um::winbase::CREATE_NO_WINDOW;
    use winapi::um::winnt::{KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ};
    use winapi::um::winreg::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY_CURRENT_USER,
    };

    /// Copies installed without a Scheduled Task use the per-user Run key.
    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE_NAME: &str = "ReCast";
    static TASK_ENABLED: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

    // Enumerate instead of treating every failed GetTask as "not found". Access
    // errors must fail a change rather than leave a second active registration.
    const SCHEDULED_TASK: &str = r#"
$ErrorActionPreference = 'Stop'
try {
    $service = New-Object -ComObject 'Schedule.Service'
    $service.Connect()
    $folder = $service.GetFolder('\')
    $task = $folder.GetTasks(1) | Where-Object { $_.Name -eq 'recast' } | Select-Object -First 1
    if ($null -eq $task) {
        if ($env:RECAST_TASK_ACTION -ne 'query') { exit 1 }
        Write-Output 'absent'; exit 0
    }
    $principal = $task.Definition.Principal.UserId
    $current = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    if ($principal -match '^S-\d-') {
        $owner = $principal
    } else {
        $owner = ([System.Security.Principal.NTAccount]::new($principal)).Translate([System.Security.Principal.SecurityIdentifier]).Value
    }
    if ($owner -ne $current) {
        if ($env:RECAST_TASK_ACTION -ne 'query') { exit 1 }
        Write-Output 'absent'; exit 0
    }
    if ($env:RECAST_TASK_ACTION -eq 'enable') { $task.Enabled = $true }
    elseif ($env:RECAST_TASK_ACTION -eq 'disable') { $task.Enabled = $false }
    if ($task.Enabled) {
        Write-Output 'enabled'
    } else {
        Write-Output 'disabled'
    }
    exit 0
} catch { exit 1 }
"#;

    struct RunValue {
        kind: u32,
        bytes: Vec<u8>,
    }

    fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
    }

    fn read_run() -> Result<Option<RunValue>, ()> {
        let subkey = wide(RUN_KEY);
        let name = wide(VALUE_NAME);
        unsafe {
            let mut hkey = ptr::null_mut();
            let opened = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                KEY_QUERY_VALUE,
                &mut hkey,
            );
            if opened == ERROR_FILE_NOT_FOUND as i32 {
                return Ok(None);
            }
            if opened != ERROR_SUCCESS as i32 {
                return Err(());
            }
            let result = (|| {
                let mut size = 0u32;
                let mut kind = 0u32;
                let found = RegQueryValueExW(
                    hkey,
                    name.as_ptr(),
                    ptr::null_mut(),
                    &mut kind,
                    ptr::null_mut(),
                    &mut size,
                );
                if found == ERROR_FILE_NOT_FOUND as i32 {
                    return Ok(None);
                }
                if found != ERROR_SUCCESS as i32 || size > 1024 * 1024 {
                    return Err(());
                }
                let mut bytes = vec![0; size as usize];
                if RegQueryValueExW(
                    hkey,
                    name.as_ptr(),
                    ptr::null_mut(),
                    &mut kind,
                    bytes.as_mut_ptr(),
                    &mut size,
                ) != ERROR_SUCCESS as i32
                {
                    return Err(());
                }
                bytes.truncate(size as usize);
                Ok(Some(RunValue { kind, bytes }))
            })();
            RegCloseKey(hkey);
            result
        }
    }

    fn write_run(value: Option<&RunValue>) -> bool {
        let subkey = wide(RUN_KEY);
        let name = wide(VALUE_NAME);
        unsafe {
            let mut hkey = ptr::null_mut();
            let opened = if value.is_some() {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    0,
                    ptr::null_mut(),
                    0,
                    KEY_SET_VALUE,
                    ptr::null_mut(),
                    &mut hkey,
                    ptr::null_mut(),
                )
            } else {
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    0,
                    KEY_SET_VALUE,
                    &mut hkey,
                )
            };
            if opened == ERROR_FILE_NOT_FOUND as i32 && value.is_none() {
                return true;
            }
            if opened != ERROR_SUCCESS as i32 {
                return false;
            }
            let ok = if let Some(value) = value {
                RegSetValueExW(
                    hkey,
                    name.as_ptr(),
                    0,
                    value.kind,
                    value.bytes.as_ptr(),
                    value.bytes.len() as u32,
                ) == ERROR_SUCCESS as i32
            } else {
                matches!(
                    RegDeleteValueW(hkey, name.as_ptr()) as u32,
                    ERROR_SUCCESS | ERROR_FILE_NOT_FOUND
                )
            };
            RegCloseKey(hkey);
            ok
        }
    }

    fn scheduled_task(enabled: Option<bool>) -> Result<Option<bool>, ()> {
        let output = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", SCHEDULED_TASK])
            .env(
                "RECAST_TASK_ACTION",
                match enabled {
                    Some(true) => "enable",
                    Some(false) => "disable",
                    None => "query",
                },
            )
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|_| ())?;
        if !output.status.success() {
            return Err(());
        }
        match String::from_utf8_lossy(&output.stdout).trim() {
            "enabled" if enabled != Some(false) => Ok(Some(true)),
            "disabled" if enabled != Some(true) => Ok(Some(false)),
            "absent" if enabled.is_none() => Ok(None),
            _ => Err(()),
        }
    }

    pub fn is_enabled() -> bool {
        if read_run().is_ok_and(|value| value.is_some()) {
            return true;
        }
        // Limit per-frame queries while still noticing external task changes.
        let mut cached = crate::types::lock_forgiving(&TASK_ENABLED);
        super::cached_autostart_enabled(&mut cached, false, Instant::now, || scheduled_task(None))
    }

    pub fn set(enable: bool) -> bool {
        let Ok(task) = scheduled_task(None) else {
            return false;
        };
        let Ok(previous) = read_run() else {
            return false;
        };
        let desired = if enable && task.is_none() {
            let Ok(exe) = std::env::current_exe() else {
                return false;
            };
            let mut command = OsString::from("\"");
            command.push(exe);
            command.push("\"");
            Some(RunValue {
                kind: REG_SZ,
                bytes: wide(command)
                    .into_iter()
                    .flat_map(u16::to_le_bytes)
                    .collect(),
            })
        } else {
            None
        };
        let saved = super::update_windows_registration(
            task.is_some(),
            enable,
            previous.as_ref(),
            desired.as_ref(),
            write_run,
            |enabled| scheduled_task(Some(enabled)).is_ok(),
        );
        *crate::types::lock_forgiving(&TASK_ENABLED) =
            saved.then(|| (Instant::now(), task.is_some() && enable));
        saved
    }
}
