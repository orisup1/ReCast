//! On-demand, authenticated loopback diagnostics. No typed text is transmitted.
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{atomic::Ordering, Arc};
use std::time::{Duration, Instant};

use crate::{complete, config, footprint, layout, personal, prefs, settings, types::AppControl};

const TIMEOUT: Duration = Duration::from_secs(2);
const AUTH_TIMEOUT: Duration = Duration::from_millis(250);
// A cold Windows Task Scheduler query starts PowerShell while building the report.
const REPORT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REPORT: u64 = 64 * 1024;
const HEADER: &str = "ReCast live status v1";

fn endpoint_path(pid: u32) -> Option<PathBuf> {
    Some(
        dirs::cache_dir()?
            .join("recast")
            .join(format!("status-{pid}")),
    )
}

/// Started after daemonization. A failed diagnostics server must not disable typing.
pub fn start(control: Arc<AppControl>) {
    // Cache I/O and the publication lock belong on the diagnostics thread too.
    let spawned = std::thread::Builder::new()
        .name("recast-status".into())
        .spawn(move || {
            if let Err(error) = serve(&control) {
                eprintln!("Live status unavailable: {error}");
            }
        });
    if let Err(error) = spawned {
        eprintln!("Live status unavailable: {error}");
    }
}

fn serve(control: &AppControl) -> io::Result<()> {
    let path =
        endpoint_path(std::process::id()).ok_or_else(|| io::Error::other("No cache directory"))?;
    let (listener, token) = bind(&path)?;
    loop {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                ) =>
            {
                continue
            }
            Err(error) => {
                let _ = std::fs::remove_file(&path);
                return Err(error);
            }
        };
        let _ = respond(stream, &token, || {
            let (summary, app) = crate::platform::status_with_application(control);
            report(control, &summary, app.as_deref())
        });
    }
}

fn bind(path: &Path) -> io::Result<(TcpListener, [u8; 32])> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut token = [0; 32];
    getrandom::fill(&mut token).map_err(|error| io::Error::other(error.to_string()))?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing cache directory"))?;
    std::fs::create_dir_all(parent)?;
    // Another instance can publish a new record if the OS reuses a PID.
    // Serialize pruning with publication to keep the new record intact.
    let _lock = lock_endpoints(parent)?;
    prune_dead_endpoints(parent);
    // A previous process may have used this PID. Unlink the entry itself, never
    // follow a stale symlink; create_new also protects the subsequent creation.
    match std::fs::remove_file(path) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    let written = listener.local_addr().and_then(|address| {
        file.write_all(&address.port().to_be_bytes())?;
        file.write_all(&token)
    });
    if let Err(error) = written {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok((listener, token))
}

fn lock_endpoints(parent: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(winapi::um::winbase::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(parent.join("status.lock"))?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid status lock",
        ));
    }
    file.lock()?;
    Ok(file)
}

fn prune_dead_endpoints(parent: &Path) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(pid) = name
            .strip_prefix("status-")
            .and_then(|pid| pid.parse::<u32>().ok())
        else {
            continue;
        };
        if name == format!("status-{pid}")
            && entry.file_type().is_ok_and(|kind| kind.is_file())
            && crate::instance::process_has_exited(pid)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn respond(
    mut stream: TcpStream,
    token: &[u8; 32],
    report: impl FnOnce() -> String,
) -> io::Result<()> {
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut supplied = [0; 32];
    read_exact_until(&mut stream, &mut supplied, Instant::now() + AUTH_TIMEOUT)?;
    if supplied != *token {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Invalid status token",
        ));
    }
    let mut text = report();
    if text.len() as u64 > MAX_REPORT {
        const TRUNCATED: &str = "[Live status truncated]\n";
        let budget = MAX_REPORT as usize - TRUNCATED.len();
        // A newline is also a UTF-8 boundary. Keep complete lines, including
        // the status header, when a long settings list exceeds the wire limit.
        let end = text.as_bytes()[..budget]
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |end| end + 1);
        text.truncate(end);
        text.push_str(TRUNCATED);
    }
    stream.write_all(&(text.len() as u32).to_be_bytes())?;
    stream.write_all(text.as_bytes())
}

fn read_exact_until(
    stream: &mut TcpStream,
    mut bytes: &mut [u8],
    deadline: Instant,
) -> io::Result<()> {
    while !bytes.is_empty() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Status read timed out",
            ));
        }
        stream.set_read_timeout(Some(left))?;
        match stream.read(bytes) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => bytes = &mut bytes[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn query(path: &Path, pid: u32) -> io::Result<String> {
    // Live status only publishes regular files. A stale special file must not
    // block the CLI before it can apply any of its network timeouts.
    let invalid_endpoint = || io::Error::new(io::ErrorKind::InvalidData, "Invalid status endpoint");
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(invalid_endpoint());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid_endpoint());
    }
    let mut endpoint = Vec::new();
    file.take(35).read_to_end(&mut endpoint)?;
    if endpoint.len() != 34 {
        return Err(invalid_endpoint());
    }
    let port = u16::from_be_bytes([endpoint[0], endpoint[1]]);
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&address, TIMEOUT)?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.write_all(&endpoint[2..])?;
    let deadline = Instant::now() + REPORT_TIMEOUT;
    let mut size = [0; 4];
    read_exact_until(&mut stream, &mut size, deadline)?;
    let size = u32::from_be_bytes(size) as u64;
    if size > MAX_REPORT {
        return Err(io::Error::other("Status response too large"));
    }
    let mut bytes = vec![0; size as usize];
    read_exact_until(&mut stream, &mut bytes, deadline)?;
    let text = String::from_utf8(bytes).map_err(io::Error::other)?;
    let header = format!("{HEADER} (pid {pid})\n");
    if !text.starts_with(&header) {
        return Err(io::Error::other("Invalid status response"));
    }
    Ok(text)
}

pub fn print() {
    let pids = crate::instance::running_pids().unwrap_or_else(|error| {
        eprintln!("Could not check for running ReCast processes: {error}");
        std::process::exit(1);
    });
    if pids.is_empty() {
        crate::require_readable_config();
        println!("recast {}\n  running:        no", env!("CARGO_PKG_VERSION"));
        println!("Offline diagnostics: this invocation's settings, not the running daemon.");
        print!("{}", diagnostics(None));
        for complaint in
            settings::complaints(config::NUMERIC_KEYS, config::BOOLEAN_KEYS, config::ALL_KEYS)
        {
            eprintln!("\n  ! {complaint}");
        }
        return;
    }
    if pids.len() > 1 {
        println!(
            "Warning: {} ReCast processes found; concurrent copies can correct text twice.",
            pids.len()
        );
    }
    for pid in pids {
        println!("  running:        yes (pid {pid})");
        let result = endpoint_path(pid)
            .ok_or_else(|| io::Error::other("No cache directory"))
            .and_then(|path| query(&path, pid));
        match result {
            Ok(text) => print!("{text}"),
            Err(error) => println!("  live status:    unavailable ({error}). The process may be starting, unresponsive, or an older build; reopen ReCast to enable live diagnostics."),
        }
    }
}

fn report(control: &AppControl, summary: &str, app: Option<&str>) -> String {
    let mut text = format!(
        "{HEADER} (pid {})\nrecast {}\n",
        std::process::id(),
        env!("CARGO_PKG_VERSION")
    );
    writeln!(text, "  status:         {summary}").unwrap();
    writeln!(
        text,
        "  application:    {}",
        app.unwrap_or("unknown or ReCast controls")
    )
    .unwrap();
    let mode = match control.app_mode(app) {
        Some(config::AppMode::Full) => "Full correction",
        Some(config::AppMode::LayoutOnly) => "Layout only",
        Some(config::AppMode::ManualOnly) => "Manual only",
        Some(config::AppMode::Off) => "Off",
        None => "unknown (processing suspended)",
    };
    writeln!(text, "  application mode: {mode}").unwrap();
    writeln!(
        text,
        "  listener:       {}",
        if control.listener_ready.load(Ordering::Relaxed) {
            "ready"
        } else {
            "unavailable"
        }
    )
    .unwrap();
    if let Some(left) = control.pause_remaining() {
        writeln!(
            text,
            "  pause:          {} seconds remaining",
            crate::types::remaining_seconds(left)
        )
        .unwrap();
    }
    if let Some(app) = control.paused_app() {
        writeln!(text, "  paused in:      {app}").unwrap();
    }
    writeln!(
        text,
        "  corrections:    {} ({} undone)",
        control.fixed_count(),
        control.undo_count()
    )
    .unwrap();
    if let Some(check) = *crate::types::lock_forgiving(&control.last_check) {
        use crate::types::AutomaticCheck::*;
        let message = match check {
            Kept => "Kept the original. Use spelling suggestions to review alternatives.",
            Ambiguous => "Too little evidence. Use spelling suggestions to review alternatives.",
            FocusChanged => "Focus changed. Type a fresh word in the intended field.",
            Unsupported => "Cannot safely reproduce the edit. Try an accessible plain-text field.",
            Refused => {
                "Edit canceled before writing. Check focus, keyboard layouts and field support."
            }
            Uncertain => "Delivery unconfirmed. Inspect the text before editing again.",
            Verified => "Editor confirmed the edit.",
            #[cfg(any(test, not(target_os = "macos")))]
            Queued => "Sent keyboard input. The editor did not confirm the result.",
        };
        writeln!(text, "  last automatic check: {message}").unwrap();
    }
    #[cfg(target_os = "macos")]
    writeln!(
        text,
        "  last word edit: {}",
        crate::platform::macos::last_edit_status()
    )
    .unwrap();
    text.push_str(&diagnostics(Some(control)));
    text
}

fn diagnostics(control: Option<&AppControl>) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "  correction:     {}",
        if control.map_or_else(prefs::load_enabled, AppControl::is_switched_on) {
            "enabled"
        } else {
            "disabled"
        }
    )
    .unwrap();
    // The layout pipeline is the headline feature and the one that can be
    // silently unavailable: on a Linux session ReCast cannot drive, mistyped
    // words go through untouched and nothing else says why.
    writeln!(out, "  layout switch:  {}", layout::describe_backend()).unwrap();
    match prefs::autostart_enabled() {
        Some(true) => writeln!(out, "  start at login: yes").unwrap(),
        Some(false) => writeln!(out, "  start at login: no").unwrap(),
        None => {}
    }
    match complete::config_dir() {
        Some(dir) => writeln!(out, "  config dir:     {}", dir.display()).unwrap(),
        None => writeln!(out, "  config dir:     (none — no OS config directory)").unwrap(),
    }
    // Whether the file exists is the first thing to check when a setting in it
    // did nothing, and the most likely answer is that it is somewhere else.
    match settings::file_path() {
        Some(path) if path.exists() => {
            writeln!(out, "  config.toml:    {}", path.display()).unwrap()
        }
        Some(path) => writeln!(
            out,
            "  config.toml:    none ({} — --write-config makes one)",
            path.display()
        )
        .unwrap(),
        None => writeln!(out, "  config.toml:    (none — no OS config directory)").unwrap(),
    }
    let (abbrevs, ignored, learned) = complete::list_counts();
    writeln!(
        out,
        "  phrases.txt:    {} personal phrase(s)",
        complete::phrases::personal_count()
    )
    .unwrap();
    writeln!(out, "  abbrev.txt:     {abbrevs} abbreviation(s)").unwrap();
    writeln!(out, "  ignore.txt:     {ignored} word(s)").unwrap();
    writeln!(out, "  learned.txt:    {learned} saved legacy exception(s)").unwrap();
    writeln!(
        out,
        "  memory:         {}",
        footprint::rss_human().unwrap_or_else(|| "unavailable on this platform".into())
    )
    .unwrap();

    // The other half of "is it configured the way I think it is". Every one of
    // these can be overridden from the environment and none of them used to be
    // reported, so someone who set RECAST_SPELL_DIST had no way to confirm it
    // had been read — least of all when the value was a typo and had silently
    // fallen back to the default.
    let cfg = control.map_or_else(
        || Arc::new(config::Config::from_env()),
        |_| config::Config::global(),
    );
    if cfg.action_shortcut != "none" {
        writeln!(
            out,
            "  action:         {} to undo an eligible fix. Otherwise it can convert the current word or selection.",
            cfg.action_gesture()
        )
        .unwrap();
    }
    if cfg.undo_shortcut == "none" {
        writeln!(out, "  undo-only:      Choose a separate Ctrl key in Settings > Shortcuts to avoid conversion.").unwrap();
    } else {
        let shared = cfg.action_shortcut == "ctrl" || cfg.action_shortcut == cfg.undo_shortcut;
        writeln!(
            out,
            "  undo-only:      Tap {} once{}.",
            config::modifier_label(&cfg.undo_shortcut),
            if shared { " and wait 500 ms" } else { "" }
        )
        .unwrap();
    }
    if !cfg.automatic_spelling_enabled() {
        writeln!(
            out,
            "  spelling off:   Enable spelling and set a nonzero edit distance in Settings."
        )
        .unwrap();
    }
    if cfg.correction_shortcut == "none" {
        writeln!(
            out,
            "  suggestions:    Assign a spelling shortcut in Settings > Shortcuts."
        )
        .unwrap();
    } else {
        writeln!(out, "  suggestions:    {}", cfg.correction_gesture()).unwrap();
    }
    writeln!(out, "\n  settings:").unwrap();
    writeln!(
        out,
        "    language preference  {}",
        cfg.language_preference.label()
    )
    .unwrap();
    writeln!(
        out,
        "    excluded apps        {}",
        if cfg.excluded_apps.is_empty() {
            "none".to_string()
        } else {
            cfg.excluded_apps.join(", ")
        }
    )
    .unwrap();
    writeln!(
        out,
        "    layout-only apps     {}",
        if cfg.layout_only_apps.is_empty() {
            "none".into()
        } else {
            cfg.layout_only_apps.join(", ")
        }
    )
    .unwrap();
    writeln!(
        out,
        "    manual-only apps     {}",
        if cfg.manual_only_apps.is_empty() {
            "none".into()
        } else {
            cfg.manual_only_apps.join(", ")
        }
    )
    .unwrap();
    writeln!(
        out,
        "    smart selection      {}",
        on_off(cfg.smart_selection)
    )
    .unwrap();
    writeln!(out, "    action shortcut      {}", cfg.action_gesture()).unwrap();
    writeln!(out, "    completion shortcut  {}", cfg.completion_gesture()).unwrap();
    writeln!(out, "    correction shortcut  {}", cfg.correction_gesture()).unwrap();
    writeln!(
        out,
        "    extra undo shortcut  {}",
        crate::practice::shortcut_label(&cfg.undo_shortcut)
    )
    .unwrap();
    writeln!(
        out,
        "    short words          {}",
        on_off(cfg.short_enabled)
    )
    .unwrap();
    writeln!(
        out,
        "    missing-space split  {}",
        on_off(cfg.split_enabled)
    )
    .unwrap();
    writeln!(out, "    frequency tie-break  {}", on_off(cfg.freq_enabled)).unwrap();
    writeln!(
        out,
        "    spelling             {}  (min length {}, max rank {}, max distance {})",
        on_off(cfg.automatic_spelling_enabled()),
        cfg.spell_min_len,
        cfg.spell_max_rank,
        cfg.spell_max_dist,
    )
    .unwrap();
    writeln!(
        out,
        "    auto-complete        {}  (min prefix {}, max rank {})",
        on_off(cfg.complete_enabled),
        cfg.complete_min_len,
        cfg.complete_max_rank,
    )
    .unwrap();
    writeln!(
        out,
        "    phrase completion    {}",
        on_off(cfg.complete_enabled && cfg.phrase_completion),
    )
    .unwrap();
    writeln!(
        out,
        "    personalization      {}{}",
        on_off(cfg.personal_enabled),
        personal::data_dir()
            .map(|path| format!("  ({})", path.display()))
            .unwrap_or_default(),
    )
    .unwrap();
    writeln!(
        out,
        "    rule statistics      {}",
        on_off(cfg.rule_stats_enabled)
    )
    .unwrap();

    if cfg.rule_stats_enabled {
        writeln!(
            out,
            "    saved usefulness     {}\n    saved abstentions    {}",
            personal::usefulness_summary(),
            personal::abstention_summary()
        )
        .unwrap();
    }

    for complaint in
        settings::complaints(config::NUMERIC_KEYS, config::BOOLEAN_KEYS, config::ALL_KEYS)
    {
        if control.is_some() {
            writeln!(out, "\n  ! {complaint}").unwrap();
        }
    }
    out
}

fn on_off(value: bool) -> &'static str {
    if value {
        "on"
    } else {
        "off"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_explain_recovery_without_history_text() {
        let control = AppControl::new_for_test();
        control.record_fix(
            "sentinelquartz",
            "sentineljade",
            crate::types::FixKind::Spelling,
        );
        *control.last_check.lock().unwrap() = Some(crate::types::AutomaticCheck::Uncertain);
        let text = report(&control, "Active", None);
        assert!(text.contains("Delivery unconfirmed"));
        assert!(!text.contains("sentinel"));
        assert!(text.contains("undo-only"));
        assert!(text.contains("can convert"));
    }

    #[cfg(unix)]
    #[test]
    fn status_start_does_not_wait_for_the_cache_lock() {
        const CHILD: &str = "RECAST_TEST_LOCKED_STATUS_CACHE";
        if let Some(cache) = std::env::var_os(CHILD) {
            assert_eq!(
                endpoint_path(std::process::id()).unwrap().parent(),
                Some(Path::new(&cache))
            );
            start(Arc::new(AppControl::new_for_test()));
            return;
        }

        let home = complete::config_dir()
            .unwrap()
            .join("locked-status-cache-test");
        let cache = if cfg!(target_os = "macos") {
            home.join("Library/Caches/recast")
        } else {
            home.join("recast")
        };
        std::fs::create_dir_all(&cache).unwrap();
        let lock = lock_endpoints(&cache).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "status::tests::status_start_does_not_wait_for_the_cache_lock",
            ])
            .env(CHILD, &cache)
            .env("HOME", &home)
            .env("XDG_CACHE_HOME", &home)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let result = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                break child.wait().unwrap();
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        drop(lock);
        std::fs::remove_dir_all(home).unwrap();
        assert!(
            result.success(),
            "status startup blocked on its cache: {result}"
        );
    }

    #[test]
    fn starting_status_prunes_dead_records_and_preserves_live_records() {
        let dir = complete::config_dir().unwrap().join("status-prune-test");
        std::fs::create_dir_all(&dir).unwrap();
        let dead_pid = i32::MAX as u32;
        let dead = dir.join(format!("status-{dead_pid}"));
        let live = dir.join(format!("status-{}", std::process::id()));
        let other = dir.join(format!("status-0{dead_pid}"));
        assert!(crate::instance::process_has_exited(dead_pid));
        for path in [&dead, &live, &other] {
            std::fs::write(path, [0; 34]).unwrap();
        }
        let (listener, _) = bind(&dir.join("new-endpoint")).unwrap();
        assert!(!dead.exists());
        assert!(live.exists());
        assert!(other.exists());
        drop(listener);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn expired_status_read_does_not_consume_the_response() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut writer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut reader, _) = listener.accept().unwrap();
        writer.write_all(b"ok").unwrap();
        let mut bytes = [0; 2];
        assert_eq!(
            read_exact_until(&mut reader, &mut bytes, Instant::now())
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        read_exact_until(&mut reader, &mut bytes, Instant::now() + TIMEOUT).unwrap();
        assert_eq!(&bytes, b"ok");
    }

    #[cfg(unix)]
    #[test]
    fn status_endpoint_rejects_symlinks_and_pipes() {
        let dir = complete::config_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("status-special-file-test");
        let target = dir.join("status-special-file-target");
        std::fs::write(&target, [0; 34]).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert_eq!(
            query(&path, 1).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        std::fs::remove_file(&path).unwrap();
        nix::unistd::mkfifo(&path, nix::sys::stat::Mode::S_IRWXU).unwrap();
        assert_eq!(
            query(&path, 1).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(target).unwrap();
    }

    #[test]
    fn live_report_uses_runtime_settings_and_control_state() {
        const CHILD: &str = "RECAST_STATUS_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "status::tests::live_report_uses_runtime_settings_and_control_state",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("RECAST_LAYOUT_BACKEND", "none")
                .env_remove("RECAST_PREFER")
                .env_remove("RECAST_SPELL_DIST")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let settings_path = settings::file_path().unwrap();
        std::fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
        std::fs::write(&settings_path, "prefer = typo\n").unwrap();
        let control = AppControl::new_with_config(config::Config::from_env());
        config::Config::update_live(|cfg| cfg.spell_enabled = false);
        control
            .layout_only_apps
            .lock()
            .unwrap()
            .push("editor.exe".into());
        control.listener_ready.store(true, Ordering::Relaxed);
        control.pause_for(Duration::from_secs(120));
        control.pause_in_app("editor.exe");
        let path = complete::config_dir().unwrap().join("live-report-test");
        let (listener, token) = bind(&path).unwrap();
        let pid = std::process::id();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            respond(stream, &token, || {
                report(&control, "Paused", Some("editor.exe"))
            })
            .unwrap();
            // A live save must resolve its own warning without loading unrelated disk edits.
            std::fs::write(
                settings::file_path().unwrap(),
                "prefer = typo\nspell_dist = 1\n",
            )
            .unwrap();
            settings::set_live(&control, "prefer", "hebrew").unwrap();
            assert_eq!(settings::get("RECAST_SPELL_DIST"), None);
            control.set_enabled(false).unwrap();
            control.listener_ready.store(false, Ordering::Relaxed);
            let (stream, _) = listener.accept().unwrap();
            respond(stream, &token, || {
                report(&control, "Disabled", Some("editor.exe"))
            })
            .unwrap();
            config::Config::update_live(|cfg| {
                cfg.excluded_apps = (0..800)
                    .map(|n| format!("editor-{n}-{}", "יישום".repeat(20)))
                    .collect();
            });
            let (stream, _) = listener.accept().unwrap();
            respond(stream, &token, || {
                report(&control, "Disabled", Some("editor.exe"))
            })
            .unwrap();
        });
        let text = query(&path, pid).unwrap();
        for expected in [
            "status:         Paused",
            "application:    editor.exe",
            "application mode: Layout only",
            "listener:       ready",
            "seconds remaining",
            "paused in:      editor.exe",
            "spelling             off",
            "prefer in config.toml",
            "memory:",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        let text = query(&path, pid).unwrap();
        for expected in [
            "status:         Disabled",
            "correction:     disabled",
            "listener:       unavailable",
            "language preference  Prefer Hebrew",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        assert!(!text.contains("seconds remaining"));
        assert!(!text.contains("prefer in config.toml"), "{text}");
        let text = query(&path, pid).unwrap();
        assert!(text.contains("status:         Disabled"), "{text}");
        assert!(text.ends_with("[Live status truncated]\n"));
        server.join().unwrap();
        std::fs::remove_file(settings_path).unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn status_transport_authenticates_bounds_and_rejects_stale_endpoints() {
        let path = crate::complete::config_dir().unwrap().join("status-test");
        let (listener, token) = bind(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let pid = std::process::id();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            assert!(respond(stream, &token, || panic!("unauthenticated request")).is_err());
            for request in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                respond(stream, &token, || {
                    if request == 0 {
                        // Report generation can outlast the connection timeout.
                        std::thread::sleep(TIMEOUT + Duration::from_millis(100));
                    }
                    format!("{HEADER} (pid {pid})\n  status: Paused\n")
                })
                .unwrap();
            }
            for size in [MAX_REPORT as u32 + 1, 10] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut supplied = [0; 32];
                stream.read_exact(&mut supplied).unwrap();
                stream.write_all(&size.to_be_bytes()).unwrap();
                // The second response ends before the declared length.
                if size == 10 {
                    stream.write_all(b"bad").unwrap();
                }
            }
        });
        let mut wrong = TcpStream::connect({
            let bytes = std::fs::read(&path).unwrap();
            (
                Ipv4Addr::LOCALHOST,
                u16::from_be_bytes([bytes[0], bytes[1]]),
            )
        })
        .unwrap();
        wrong.write_all(&[0; 32]).unwrap();
        assert!(query(&path, pid).unwrap().contains("Paused"));
        assert!(query(&path, pid + 1).is_err());
        assert!(
            query(&path, pid).is_err(),
            "oversized response must be rejected"
        );
        assert!(
            query(&path, pid).is_err(),
            "truncated response must be rejected"
        );
        server.join().unwrap();
        assert!(
            query(&path, pid).is_err(),
            "dead endpoint must not look live"
        );
        std::fs::write(&path, b"truncated").unwrap();
        assert!(query(&path, pid).is_err());
        std::fs::remove_file(path).unwrap();
    }
}
