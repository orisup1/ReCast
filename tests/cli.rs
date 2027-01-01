use std::process::Command;

fn fixture_command(binary: impl AsRef<std::ffi::OsStr>, dir: &std::path::Path) -> Command {
    let mut command = Command::new(binary);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("RECAST_") {
            command.env_remove(key);
        }
    }
    command
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("XDG_CACHE_HOME", dir)
        .env("APPDATA", dir)
        .env("RECAST_LAYOUT_BACKEND", "none");
    command
}

#[cfg(unix)]
#[test]
fn write_config_can_retry_after_an_incomplete_write() {
    use nix::libc;
    use std::os::unix::process::CommandExt;

    let dir = fixture_dir("write-config-retry");
    let config = if cfg!(target_os = "macos") {
        dir.join("Library/Application Support/recast/config.toml")
    } else {
        dir.join("recast/config.toml")
    };
    let command = || {
        let mut command = fixture_command(env!("CARGO_BIN_EXE_recast"), &dir);
        command.arg("--write-config");
        command
    };
    let mut limited = command();
    unsafe {
        limited.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: 64,
                rlim_max: 64,
            };
            if libc::signal(libc::SIGXFSZ, libc::SIG_IGN) == libc::SIG_ERR
                || libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    assert_eq!(limited.output().unwrap().status.code(), Some(1));
    assert!(!config.exists(), "failed write left a partial config");
    assert!(command().output().unwrap().status.success());
    assert!(std::fs::metadata(config).unwrap().len() > 64);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn status_distinguishes_missing_disabled_and_unreadable_switches() {
    let binary = isolated_binary("enabled-state");
    let dir = binary.parent().unwrap();
    let config = if cfg!(target_os = "macos") {
        dir.join("Library/Application Support/recast")
    } else {
        dir.join("recast")
    };
    std::fs::create_dir_all(&config).unwrap();
    let status = || {
        let result = fixture_command(&binary, dir)
            .arg("--status")
            .output()
            .unwrap();
        assert!(result.status.success());
        (
            String::from_utf8(result.stdout).unwrap(),
            String::from_utf8(result.stderr).unwrap(),
        )
    };
    let state = config.join("state.txt");
    assert!(status().0.contains("correction:     enabled"));
    std::fs::write(&state, "\u{feff}enabled=0\r\n").unwrap();
    assert!(status().0.contains("correction:     disabled"));
    std::fs::write(&state, [0xff]).unwrap();
    let (report, warning) = status();
    assert!(report.contains("correction:     disabled"));
    assert!(
        warning.contains("state.txt") && warning.contains("disabled"),
        "{warning}"
    );
    assert_eq!(std::fs::read(state).unwrap(), [0xff]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn cli_rejects_non_unicode_arguments_without_panicking() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let result = Command::new(env!("CARGO_BIN_EXE_recast"))
        .arg("--explain")
        .arg(OsStr::from_bytes(&[0xff]))
        .args(["--layout", "en"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&result.stderr).contains("must be valid Unicode"));
}

#[cfg(unix)]
#[test]
fn file_commands_reject_extra_options_before_changing_files() {
    let dir = fixture_dir("file-options");
    let config_dir = if cfg!(target_os = "macos") {
        dir.join("Library/Application Support/recast")
    } else {
        dir.join("recast")
    };
    let personal = config_dir.join("personal/profile.txt");
    std::fs::create_dir_all(personal.parent().unwrap()).unwrap();
    std::fs::write(&personal, "keep this fixture\n").unwrap();

    for command in ["--write-config", "--clear-personal-data"] {
        let result = fixture_command(env!("CARGO_BIN_EXE_recast"), &dir)
            .args([command, "--unknown-check"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&result.stderr).contains("without other options"));
    }
    assert!(!config_dir.join("config.toml").exists());
    assert_eq!(
        std::fs::read_to_string(&personal).unwrap(),
        "keep this fixture\n"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[test]
fn dashboard_rejects_redirected_output_before_starting() {
    let binary = isolated_binary("dashboard-terminal");
    let dir = binary.parent().unwrap();
    let result = Command::new(&binary).arg("--gui").output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("requires an interactive terminal"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn stop_reports_pidfile_read_errors() {
    let binary = isolated_binary("stop-errors");
    let dir = std::env::temp_dir().join(format!("recast-stop-errors-{}", std::process::id()));
    let cache = if cfg!(target_os = "macos") {
        dir.join("Library/Caches/recast")
    } else {
        dir.join("recast")
    };
    std::fs::create_dir_all(&cache).unwrap();
    let pidfile = cache.join("pid");
    let stop = || {
        Command::new(&binary)
            .arg("--stop")
            .env("HOME", &dir)
            .env("XDG_CACHE_HOME", &dir)
            .output()
            .unwrap()
    };
    assert!(stop().status.success(), "a missing pidfile is harmless");
    std::fs::create_dir(&pidfile).unwrap();
    let output = stop();
    assert!(
        !output.status.success(),
        "an unreadable pidfile is not evidence that ReCast stopped"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("Failed to stop ReCast"));
    std::fs::remove_dir(&pidfile).unwrap();
    // A stale PID can be reused by the stop command itself.
    let result = Command::new("sh")
        .args([
            "-c",
            r#"echo "$$" > "$1" && exec "$2" --stop"#,
            "recast-test",
        ])
        .arg(&pidfile)
        .arg(&binary)
        .env("HOME", &dir)
        .env("XDG_CACHE_HOME", &dir)
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("stale pidfile"));
    assert!(!pidfile.exists());
    std::fs::write(&pidfile, [0xff]).unwrap();
    assert!(
        !stop().status.success(),
        "invalid UTF-8 must report a read error"
    );
    let oversized = format!("{}0\n", " ".repeat(128));
    std::fs::write(&pidfile, &oversized).unwrap();
    let output = stop();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Invalid pidfile: too large"));
    assert_eq!(std::fs::read_to_string(&pidfile).unwrap(), oversized);
    std::fs::remove_file(&pidfile).unwrap();
    nix::unistd::mkfifo(&pidfile, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let output = stop();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Invalid pidfile"));
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(binary.parent().unwrap()).unwrap();
}

#[cfg(unix)]
#[test]
fn language_preference_supports_file_environment_status_and_preview() {
    let binary = isolated_binary("prefer");
    let dir = std::env::temp_dir().join(format!("recast-prefer-{}", std::process::id()));
    let config = if cfg!(target_os = "macos") {
        dir.join("Library/Application Support/recast")
    } else {
        dir.join("recast")
    };
    std::fs::create_dir_all(&config).unwrap();
    let invoke = |args: &[&str], preference: Option<&str>| {
        let mut command = fixture_command(&binary, &dir);
        command.args(args);
        if let Some(preference) = preference {
            command.env("RECAST_PREFER", preference);
        }
        let result = command.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        result
    };
    for (mode, label, english_after, hebrew_after) in [
        ("balanced", "Balanced", "מגירה", "flute"),
        ("english", "Prefer English", "ndhrv", "flute"),
        ("hebrew", "Prefer Hebrew", "מגירה", "כךואק"),
    ] {
        std::fs::write(config.join("config.toml"), format!("prefer = \"{mode}\"\n")).unwrap();
        let status = invoke(&["--status"], None);
        let stdout = String::from_utf8_lossy(&status.stdout);
        assert!(
            stdout.contains(&format!("language preference  {label}")),
            "{stdout}"
        );
        for (word, layout, after) in [
            ("ndhrv", "en", english_after),
            ("כךואק", "he", hebrew_after),
            ("akuo", "en", "שלום"),
        ] {
            let preview = invoke(&["--explain", word, "--layout", layout], None);
            let stdout = String::from_utf8_lossy(&preview.stdout);
            assert!(
                stdout.contains(&format!("Replacement: {after:?}")),
                "{mode}: {stdout}"
            );
            assert!(
                stdout.contains(&format!("Language preference: {label}")),
                "{stdout}"
            );
        }
    }
    std::fs::write(config.join("config.toml"), "prefer = \"english\"\n").unwrap();
    let status = invoke(&["--status"], Some("hebrew"));
    assert!(String::from_utf8_lossy(&status.stdout).contains("language preference  Prefer Hebrew"));
    for invalid in ["engish", "", "balanced\nprefer=hebrew"] {
        let status = invoke(&["--status"], Some(invalid));
        assert!(String::from_utf8_lossy(&status.stdout).contains("language preference  Balanced"));
        assert!(String::from_utf8_lossy(&status.stderr)
            .contains("must be balanced, english, or hebrew"));
    }
    std::fs::remove_file(config.join("config.toml")).unwrap();
    let status = invoke(&["--status"], None);
    assert!(String::from_utf8_lossy(&status.stdout).contains("language preference  Balanced"));
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(binary.parent().unwrap()).unwrap();
}

// File-only tests need a private home but can reuse Cargo's executable.
fn fixture_dir(name: &str) -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_BIN_EXE_recast"))
        .parent()
        .unwrap()
        .join(format!("recast-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fixture_path(name: &str) -> std::path::PathBuf {
    fixture_dir(name).join(format!(
        "rc-{}-{name}{}",
        std::process::id(),
        std::env::consts::EXE_SUFFIX
    ))
}

// A unique executable name keeps status tests from discovering a developer's
// actual ReCast instance or another CLI test running in parallel.
fn isolated_binary(name: &str) -> std::path::PathBuf {
    // Keep the fixture on the binary's filesystem. Linux needs a hard link to
    // avoid ETXTBSY while other tests spawn children of the source executable.
    // macOS derives proc_pidpath from the executable's vnode, so hard links can
    // all report the same name. A copy gives each fixture its own identity.
    let source = std::path::Path::new(env!("CARGO_BIN_EXE_recast"));
    let path = fixture_path(name);
    #[cfg(target_os = "macos")]
    std::fs::copy(source, &path).unwrap();
    #[cfg(not(target_os = "macos"))]
    std::fs::hard_link(source, &path).unwrap();
    path
}

#[cfg(unix)]
struct HeldChild(std::process::Child);

#[cfg(unix)]
#[test]
fn hold_cli_peer() {
    use std::io::Write;

    if std::env::var_os("RECAST_TEST_HOLD_CLI_PEER").is_some() {
        println!("ReCast peer fixture ready");
        std::io::stdout().flush().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
}

#[cfg(unix)]
impl HeldChild {
    fn named_like(binary: &std::path::Path) -> Self {
        use std::io::{BufRead, BufReader};
        use std::os::unix::process::CommandExt;

        // Peer detection uses the executable file name. Hold a disposable
        // process with that name without starting ReCast's keyboard listener.
        let dir = binary.parent().unwrap().join("peer");
        std::fs::create_dir_all(&dir).unwrap();
        let executable = dir.join(binary.file_name().unwrap());
        // A parallel fork can inherit the writable copy descriptor until exec,
        // making this spawn fail with ETXTBSY. Match isolated_binary above.
        #[cfg(target_os = "linux")]
        std::fs::hard_link(std::env::current_exe().unwrap(), &executable).unwrap();
        #[cfg(not(target_os = "linux"))]
        std::fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        let mut command = Command::new(executable);
        command
            .args(["--exact", "hold_cli_peer", "--nocapture"])
            .env("RECAST_TEST_HOLD_CLI_PEER", "1")
            .stdout(std::process::Stdio::piped());
        unsafe {
            command.pre_exec(|| {
                if nix::libc::signal(nix::libc::SIGTERM, nix::libc::SIG_IGN) == nix::libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = Self(command.spawn().unwrap());
        let mut lines = BufReader::new(child.0.stdout.take().unwrap()).lines();
        assert!(lines.any(|line| line.unwrap() == "ReCast peer fixture ready"));
        child
    }
}

#[cfg(unix)]
impl Drop for HeldChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
#[test]
fn personal_data_cannot_be_cleared_while_another_instance_can_rewrite_it() {
    let binary = isolated_binary("clear");
    let dir = std::env::temp_dir().join(format!("recast-clear-{}", std::process::id()));
    let config = if cfg!(target_os = "macos") {
        dir.join("Library/Application Support/recast")
    } else {
        dir.join("recast")
    };
    let personal = config.join("personal");
    std::fs::create_dir_all(&personal).unwrap();
    let frequency = personal.join("freq.txt");
    std::fs::write(&frequency, "retainedprivateword\t7\n").unwrap();
    let mut held = HeldChild::named_like(&binary);
    let clear = || {
        Command::new(&binary)
            .arg("--clear-personal-data")
            .env("HOME", &dir)
            .env("XDG_CONFIG_HOME", &dir)
            .output()
            .unwrap()
    };
    let refused = clear();
    assert!(
        !refused.status.success(),
        "a live peer can restore old data"
    );
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(error.contains("Stop ReCast first"), "{error}");
    assert_eq!(
        std::fs::read_to_string(&frequency).unwrap(),
        "retainedprivateword\t7\n"
    );
    assert!(held.0.try_wait().unwrap().is_none());
    let cache = if cfg!(target_os = "macos") {
        dir.join("Library/Caches/recast")
    } else {
        dir.join("recast")
    };
    std::fs::create_dir_all(&cache).unwrap();
    let pidfile = cache.join("pid");
    let pid_record = format!("{}\n", held.0.id());
    std::fs::write(&pidfile, &pid_record).unwrap();
    let stop = Command::new(&binary)
        .arg("--stop")
        .env("HOME", &dir)
        .env("XDG_CACHE_HOME", &dir)
        .output()
        .unwrap();
    assert!(
        !stop.status.success(),
        "a stop request must not report success while its peer is still running"
    );
    let error = String::from_utf8_lossy(&stop.stderr);
    assert!(error.contains("is still running"), "{error}");
    assert_eq!(std::fs::read_to_string(&pidfile).unwrap(), pid_record);
    assert!(held.0.try_wait().unwrap().is_none());
    drop(held);
    let cleared = clear();
    assert!(
        cleared.status.success(),
        "{}",
        String::from_utf8_lossy(&cleared.stderr)
    );
    assert!(!personal.exists());
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(binary.parent().unwrap()).unwrap();
}

#[cfg(unix)]
#[test]
fn status_does_not_discover_another_isolated_cli_binary() {
    let held_binary = fixture_path("held");
    let viewer_binary = isolated_binary("view");
    let viewer_home = viewer_binary.parent().unwrap().join("home");
    std::fs::create_dir_all(&viewer_home).unwrap();
    let mut held = HeldChild::named_like(&held_binary);
    let output = Command::new(&viewer_binary)
        .arg("--status")
        .env("HOME", &viewer_home)
        .env("XDG_CONFIG_HOME", &viewer_home)
        .env("RECAST_LAYOUT_BACKEND", "none")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("not the running daemon"), "{stdout}");
    assert!(held.0.try_wait().unwrap().is_none());
    drop(held);
    std::fs::remove_dir_all(held_binary.parent().unwrap()).unwrap();
    std::fs::remove_dir_all(viewer_binary.parent().unwrap()).unwrap();
}

#[test]
fn explain_previews_both_layouts_and_rejects_invalid_arguments() {
    let dir = std::env::temp_dir().join(format!("recast-explain-{}", std::process::id()));
    let config = if cfg!(target_os = "macos") {
        dir.join("Library/Application Support/recast")
    } else {
        dir.join("recast")
    };
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("abbrev.txt"), "zztest = preview expansion\n").unwrap();
    std::fs::write(config.join("ignore.txt"), "keyboad\n").unwrap();
    let preview = |args: &[&str]| {
        fixture_command(env!("CARGO_BIN_EXE_recast"), &dir)
            .args(args)
            .output()
            .unwrap()
    };
    for (word, layout, expected, reason) in [
        ("recieve", "en", "receive", "English spelling"),
        ("(Alot!)", "en", "(A lot!)", "Restored a missing space"),
        ("couldnot", "en", "could not", "Restored a missing space"),
        ("ofcourse", "en", "of course", "Restored a missing space"),
        ("justalot", "en", "justalot", "Protected word"),
        ("CouldNot", "en", "CouldNot", "Protected word"),
        ("DOESNOT", "en", "DOESNOT", "Protected word"),
        ("doesnot/", "en", "doesnot/", "Protected word"),
        ("cannot", "en", "cannot", "Protected word"),
        ("maybe", "en", "maybe", "Protected word"),
        ("(THanks!)", "en", "(Thanks!)", "English spelling"),
        ("THe", "en", "The", "English spelling"),
        ("TEh", "en", "The", "English spelling"),
        ("numRows", "en", "numRows", "Internal capitals"),
        ("refId", "en", "refId", "Internal capitals"),
        ("iTerm", "en", "iTerm", "Internal capitals"),
        ("fileIO", "en", "fileIO", "Internal capitals"),
        ("iPhone", "en", "iPhone", "Protected word"),
        ("HELLO", "en", "HELLO", "Protected word"),
        ("Shouldve,", "en", "Should've,", "English spelling"),
        ("(Dindt!)", "en", "(Didn't!)", "restored its apostrophe"),
        ("didtn", "en", "didn't", "restored its apostrophe"),
        ("havnt", "en", "haven't", "restored its apostrophe"),
        ("wuoldnt", "en", "wouldn't", "restored its apostrophe"),
        ("couldtn", "en", "couldn't", "restored its apostrophe"),
        ("haven", "en", "haven", "Protected word"),
        ("doesent", "en", "doesent", "Protected word"),
        ("shoudlnt", "en", "shouldn't", "restored its apostrophe"),
        ("dontt", "en", "don't", "restored its apostrophe"),
        ("(Should'nt!)", "en", "(Shouldn't!)", "misplaced apostrophe"),
        ("theyr'e", "en", "they're", "misplaced apostrophe"),
        ("ca'nt", "en", "can't", "misplaced apostrophe"),
        ("wo'nt", "en", "won't", "misplaced apostrophe"),
        ("itll", "en", "it'll", "English spelling"),
        ("shell", "en", "shell", "Protected word"),
        ("well", "en", "well", "Protected word"),
        ("Doesnt,", "en", "Doesn't,", "English spelling"),
        ("werent", "en", "weren't", "English spelling"),
        ("cant", "en", "cant", "Protected word"),
        ("wont", "en", "wont", "Protected word"),
        ("hellorecieve", "en", "receive", "Merged-token"),
        ("helloRecieve!", "en", "Receive!", "Merged-token"),
        ("helloakuo", "en", "שלום", "Merged-token"),
        ("helloakuo,", "en", "שלום,", "Merged-token"),
        ("(hellorecieve)", "en", "(receive)", "Merged-token"),
        ("שלוםיקךךם", "he", "hello", "Merged-token"),
        ("שלוםרקבןקהק", "he", "receive", "Merged-token"),
        ("שלוםמקלדתת", "he", "מקלדת", "Merged-token"),
        ("helloworld", "en", "helloworld", "Protected word"),
        ("hellokeyboad", "en", "hellokeyboad", "Protected word"),
        ("enviroment", "en", "environment", "English spelling"),
        ("priviledge", "en", "privilege", "English spelling"),
        (
            "ines",
            "en",
            "ines",
            "Protected word or no confident correction",
        ),
        (
            "nour",
            "en",
            "nour",
            "Protected word or no confident correction",
        ),
        (
            "soren",
            "en",
            "soren",
            "Protected word or no confident correction",
        ),
        (
            "wasmtime",
            "en",
            "wasmtime",
            "Protected word or no confident correction",
        ),
        ("מקלדתת", "he", "מקלדת", "Hebrew spelling"),
        ("וכשמקלדתת", "he", "וכשמקלדת", "Hebrew spelling"),
        (
            "מחשבש",
            "he",
            "מחשבש",
            "Protected word or no confident correction",
        ),
        ("thos", "en", "this", "English spelling"),
        ("xocmputer", "en", "computer", "English spelling"),
        ("computerx", "en", "computer", "English spelling"),
        (
            "סםבצפואקר",
            "he",
            "computer",
            "Keyboard-layout correction with spelling",
        ),
        ("גםמ,א", "he", "don't", "Keyboard-layout correction"),
        ("ן,צ", "he", "i'm", "Keyboard-layout correction"),
        (
            "לקטנםשרג,ד",
            "he",
            "keyboard's",
            "Keyboard-layout correction",
        ),
        (
            "איםד",
            "he",
            "this",
            "Keyboard-layout correction with spelling",
        ),
        ("Recieve!", "en", "Receive!", "English spelling"),
        ("akuo", "en", "שלום", "Keyboard-layout correction"),
        (
            "thbyrbhy.",
            "en",
            "אינטרנט.",
            "Keyboard-layout correction with spelling",
        ),
        ("יקךךם", "he", "hello", "Keyboard-layout correction"),
        (
            "תודדה.",
            "he",
            "תודה.",
            "Hebrew spelling or learned replacement",
        ),
        (
            "רקבןקהק",
            "he",
            "receive",
            "Keyboard-layout correction with spelling",
        ),
        (
            "שלום",
            "he",
            "שלום",
            "Protected word or no confident correction",
        ),
        (
            "hello",
            "en",
            "hello",
            "Protected word or no confident correction",
        ),
        (
            "keyboad",
            "en",
            "keyboad",
            "Protected word or no confident correction",
        ),
        (
            "zztest",
            "en",
            "preview expansion",
            "Configured abbreviation",
        ),
    ] {
        // Windows resolves config through Known Folders, ignoring APPDATA.
        // Fixture-dependent checks run where HOME isolates the files.
        if cfg!(windows) && matches!(word, "keyboad" | "hellokeyboad" | "zztest") {
            continue;
        }
        let output = preview(&["--explain", word, "--layout", layout]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.contains(&format!("Replacement: {expected:?}")),
            "{text}"
        );
        assert!(text.contains(reason), "{text}");
        assert!(text.contains("English reading:"), "{text}");
        assert!(text.contains("Hebrew reading:"), "{text}");
        if word == "recieve" {
            assert!(text.contains("receive: score"), "{text}");
            assert!(text.contains("frequency rank"), "{text}");
        }
        if word == "keyboad" {
            assert!(text.contains("ignored word"), "{text}");
        }
        if word == "hello" {
            assert!(text.contains("Protected dictionary word"), "{text}");
        }
        if matches!(word, "מקלדתת" | "וכשמקלדתת" | "מחשבש") {
            assert!(text.contains("Hebrew spelling candidates"), "{text}");
            assert!(text.contains("Keep original:"), "{text}");
        }
        if word == "מחשבש" {
            assert!(text.contains("Score gap:"), "{text}");
            assert!(
                text.contains("leading Hebrew candidates are too close"),
                "{text}"
            );
        }
    }
    for literal in ["--quiet", "--stop"] {
        let output = preview(&[&format!("--explain={literal}"), "--layout", "en"]);
        assert!(output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(&format!("Replacement: {literal:?}"))
        );
    }
    for args in [
        vec!["--explain=", "--layout", "en"],
        vec!["--explain=--quiet", "--explain", "word", "--layout", "en"],
        vec!["--explain"],
        vec!["--explain", "hello"],
        vec!["--layout", "en"],
        vec!["--explain", "hello", "--layout", "fr"],
        vec!["--explain", "", "--layout", "en"],
        vec!["--explain", "two words", "--layout", "en"],
        vec!["--explain", "🙂", "--layout", "en"],
        vec!["--explain", "hello", "--layout", "en", "--stop"],
        vec!["--explain", "hello", "--layout", "en", "--layout", "he"],
        vec!["--context", "data"],
        vec!["--context", "data", "--layout", "en"],
        vec!["--explain", "baye", "--layout", "en", "--context"],
        vec!["--explain", "baye", "--context", "--layout", "en"],
        vec![
            "--explain",
            "baye",
            "--layout",
            "en",
            "--context",
            "data",
            "--context",
            "other",
        ],
    ] {
        assert_eq!(preview(&args).status.code(), Some(2), "{args:?}");
    }
    for (context, expected) in [
        ("data", "base"),
        ("data\t", "base"),
        ("the data", "base"),
        ("we store all the data", "base"),
        ("data\n", "baye"),
        ("data\r\n", "baye"),
        ("data.", "baye"),
        ("data,", "baye"),
        ("data .", "baye"),
        ("data\nhello", "baye"),
        ("hello\ndata", "base"),
        ("", "baye"),
    ] {
        let output = preview(&["--explain", "baye", "--layout", "en", "--context", context]);
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            text.contains(&format!("Replacement: {expected:?}")),
            "context {context:?}: {text}"
        );
        assert!(text.contains(&format!("Context: {context:?}")), "{text}");
        assert!(text.contains("without live app checks"), "{text}");
        assert!(text.contains("No text is injected or learned"), "{text}");
    }
    // Unchanged homographs provide phrase context but cannot establish the
    // language on their own. Two unambiguous words still enable the switch.
    for (word, layout, context, expected) in [
        ("נשר", "he", "Burt burt", "נשר"),
        ("נשר", "he", "hello keyboard", "bar"),
        ("burt", "en", "נשר נשר", "burt"),
        ("burt", "en", "שלום עולם", "נורא"),
        ("burt", "en", "שלום נשר עולם", "נורא"),
        ("burt", "en", "שלום. עולם", "burt"),
    ] {
        let output = preview(&["--explain", word, "--layout", layout, "--context", context]);
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success());
        assert!(
            text.contains(&format!("Replacement: {expected:?}")),
            "{context:?}: {text}"
        );
    }
    for (word, layout, expected, context) in [
        ("akuo", "en", "שלום", "please keep writing in english"),
        ("יקךךם", "he", "hello", "אני רוצה להמשיך לכתוב בעברית"),
        (
            "thbyrbhy.",
            "en",
            "אינטרנט.",
            "please keep writing in english",
        ),
        ("רקבןקהק", "he", "receive", "אני רוצה להמשיך לכתוב בעברית"),
    ] {
        let output = preview(&["--explain", word, "--layout", layout, "--context", context]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.contains(&format!("Replacement: {expected:?}")),
            "context {context:?}: {text}"
        );
        assert!(
            text.contains("takes precedence over contextual intent"),
            "{text}"
        );
    }
    let output = preview(&["--explain", "baye", "--layout", "en"]);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success());
    assert!(text.contains("Replacement: \"baye\""), "{text}");
    assert!(
        text.contains("without prior words or live app checks"),
        "{text}"
    );
    assert!(!text.contains("Context:"), "{text}");
    let too_many = "data ".repeat(17);
    assert_eq!(
        preview(&[
            "--explain",
            "baye",
            "--layout",
            "en",
            "--context",
            &too_many
        ])
        .status
        .code(),
        Some(2)
    );
    #[cfg(unix)]
    {
        std::fs::write(config.join("config.toml"), "split = false\n").unwrap();
        for (word, layout) in [
            ("hellorecieve", "en"),
            ("helloakuo", "en"),
            ("שלוםמקלדתת", "he"),
        ] {
            let output = preview(&["--explain", word, "--layout", layout]);
            assert!(output.status.success());
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(text.contains(&format!("Replacement: {word:?}")), "{text}");
        }
        std::fs::write(config.join("config.toml"), "spell = false\n").unwrap();
        for word in ["teh", "recieve", "xocmputer", "computerx"] {
            let output = preview(&["--explain", word, "--layout", "en"]);
            assert!(output.status.success());
            assert!(
                String::from_utf8_lossy(&output.stdout).contains(&format!("Replacement: {word:?}"))
            );
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("English spelling is disabled")
            );
        }
        std::fs::remove_file(config.join("config.toml")).unwrap();
    }
    assert_eq!(
        preview(&["--explain", &"a".repeat(65), "--layout", "en"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        std::fs::read_dir(&config).unwrap().count(),
        2,
        "preview must not create state or personal data"
    );
    assert_eq!(
        std::fs::read_to_string(config.join("ignore.txt")).unwrap(),
        "keyboad\n"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cli_reports_version_help_and_bad_options() {
    for (arg, expected, code) in [
        (
            "--version",
            concat!("recast ", env!("CARGO_PKG_VERSION")),
            0,
        ),
        ("--help", "Usage: recast [OPTIONS]", 0),
        ("--not-an-option", "Unknown option:", 2),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_recast"))
            .arg(arg)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code));
        let text = if code == 0 {
            output.stdout
        } else {
            output.stderr
        };
        assert!(String::from_utf8_lossy(&text).contains(expected));
    }
}

#[test]
fn standalone_commands_reject_other_flags_in_either_order() {
    for (command, extra) in [
        ("--find-phrases", "--stop"),
        ("--review", "--stop"),
        ("--status", "--unknown-check"),
        ("--version", "--unknown-check"),
        ("-h", "--unknown-check"),
        ("--stop", "--status"),
        ("-s", "--foreground"),
    ] {
        for args in [[command, extra], [extra, command]] {
            let output = Command::new(env!("CARGO_BIN_EXE_recast"))
                .args(args)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(2), "{args:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains("without other options"));
        }
    }
}

#[test]
fn status_reports_numeric_fallbacks_and_application_exclusions() {
    let binary = isolated_binary("status");
    let status = || {
        let mut command = fixture_command(&binary, binary.parent().unwrap());
        command.arg("--status");
        command
    };
    for (action, instruction) in [
        ("left_ctrl", "Tap Right Ctrl once."),
        ("ctrl", "Tap Right Ctrl once and wait 500 ms."),
    ] {
        let output = status()
            .env("RECAST_ACTION_SHORTCUT", action)
            .env("RECAST_UNDO_SHORTCUT", "right_ctrl")
            .output()
            .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout
                .lines()
                .any(|line| line.contains("undo-only:") && line.ends_with(instruction)),
            "{stdout}"
        );
    }
    for value in ["4", "256", "-1", "l"] {
        let output = status()
            .env("RECAST_SPELL", "1")
            .env("RECAST_SPELL_DIST", value)
            .env("RECAST_COMPLETE_RANK", "4294967296")
            .env("RECAST_EXCLUDE_APPS", " Code.exe, com.apple.Terminal ")
            .output()
            .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stdout.contains("not the running daemon"), "{stdout}");
        assert!(stdout.contains("spelling             on"), "{stdout}");
        assert!(stdout.contains("max distance 3)"), "{stdout}");
        assert!(stdout.contains("max rank 100000)"), "{stdout}");
        assert!(stdout.contains("code.exe, com.apple.terminal"), "{stdout}");
        assert!(stderr.contains("RECAST_SPELL_DIST="), "{stderr}");
        assert!(stderr.contains("RECAST_COMPLETE_RANK="), "{stderr}");
    }
    let output = status()
        .env("RECAST_SPELL", "1")
        .env("RECAST_SPELL_DIST", "0")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("max distance 0)"), "{stdout}");
    assert!(stdout.contains("spelling             off"), "{stdout}");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("RECAST_SPELL_DIST="));
    for (action, completion, expected_action, expected_completion, complaint) in [
        (
            "left_shift",
            "right_ctrl",
            "double-tap Left Shift",
            "tap Right Ctrl",
            "",
        ),
        (
            "none",
            "none",
            "double-tap action disabled",
            "completion shortcut disabled",
            "",
        ),
        (
            "ctrl",
            "left_ctrl",
            "double-tap either Ctrl key",
            "completion shortcut disabled",
            "conflicts",
        ),
        (
            "invalid",
            "tab",
            "double-tap either Ctrl key",
            "tap Right Shift",
            "is invalid",
        ),
    ] {
        let output = status()
            .env("RECAST_ACTION_SHORTCUT", action)
            .env("RECAST_COMPLETION_SHORTCUT", completion)
            .env("RECAST_UNDO_SHORTCUT", "none")
            .output()
            .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stdout.contains(expected_action), "{stdout}");
        assert!(stdout.contains(expected_completion), "{stdout}");
        if !complaint.is_empty() {
            assert!(stderr.contains(complaint), "{stderr}");
        }
    }
    for (correction, expected, complaint) in [
        (
            "invalid",
            "tap Right Shift",
            "correction_shortcut is invalid — using right_shift.",
        ),
        (
            "left_shift",
            "correction shortcut disabled",
            "Correction shortcut conflicts",
        ),
    ] {
        let output = status()
            .env("RECAST_ACTION_SHORTCUT", "left_shift")
            .env("RECAST_COMPLETION_SHORTCUT", "none")
            .env("RECAST_CORRECTION_SHORTCUT", correction)
            .env("RECAST_UNDO_SHORTCUT", "none")
            .output()
            .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stdout.contains(expected), "{stdout}");
        assert!(stderr.contains(complaint), "{stderr}");
    }
    std::fs::remove_dir_all(binary.parent().unwrap()).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn unreadable_config_stops_startup_and_status_but_not_help() {
    let binary = isolated_binary("config");
    let dir = std::env::temp_dir().join(format!("recast-cli-config-read-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("recast/config.toml")).unwrap();
    for arg in ["--foreground", "--status", "--help"] {
        let output = Command::new(&binary)
            .env("XDG_CONFIG_HOME", &dir)
            .arg(arg)
            .output()
            .unwrap();
        if arg == "--help" {
            assert!(output.status.success());
        } else {
            assert_eq!(output.status.code(), Some(1));
            assert!(String::from_utf8_lossy(&output.stderr)
                .contains("refusing to discard configured settings"));
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(binary.parent().unwrap()).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn write_config_preserves_existing_files_and_symlink_targets() {
    let dir = std::env::temp_dir().join(format!("recast-cli-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let write = || {
        Command::new(env!("CARGO_BIN_EXE_recast"))
            .env("XDG_CONFIG_HOME", &dir)
            .arg("--write-config")
            .output()
            .unwrap()
    };
    assert!(write().status.success());
    let config = dir.join("recast/config.toml");
    assert!(std::fs::read_to_string(&config)
        .unwrap()
        .contains("#spell = true"));
    std::fs::write(&config, "spell = false\n").unwrap();
    assert!(!write().status.success());
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "spell = false\n");
    std::fs::remove_file(&config).unwrap();
    let absent = dir.join("absent.toml");
    std::os::unix::fs::symlink(&absent, &config).unwrap();
    assert!(!write().status.success());
    assert!(!absent.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn omega_holdout_v1() {
    check_omega_previews("v1", include_str!("data/omega-holdout-v1.tsv"), &[]);
}

#[test]
fn omega_holdout_v2() {
    check_omega_previews(
        "v2",
        include_str!("data/omega-holdout-v2.tsv"),
        &[("הספררים", "הספררים"), ("התכניית", "התכניית")],
    );
}

#[test]
fn omega_holdout_v3() {
    check_omega_previews(
        "v3",
        include_str!("data/omega-holdout-v3.tsv"),
        &[("משיממה", "משיממה"), ("מקששים", "מקששים")],
    );
}

// The fixture contains desired results. Record unresolved cases separately so
// a new false edit cannot hide behind an improvement elsewhere.
fn check_omega_previews(version: &str, cases: &str, known_misses: &[(&str, &str)]) {
    let dir = std::env::temp_dir().join(format!("recast-omega-{version}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut misses = Vec::new();
    let mut correct = 0;
    let mut false_edits = 0;
    let mut total = 0;
    for row in cases.lines() {
        if row.starts_with('#') || row.is_empty() {
            continue;
        }
        let fields: Vec<_> = row.split('\t').collect();
        let [layout, word, desired] = fields[..] else {
            panic!("bad row {row}")
        };
        // The physical W key produces geresh on macOS and ASCII apostrophe
        // on the other Hebrew layouts. Keep the same physical test input.
        let visible = if cfg!(target_os = "macos") && layout == "he" {
            word.replace('\'', "׳")
        } else {
            word.to_owned()
        };
        let output = fixture_command(env!("CARGO_BIN_EXE_recast"), &dir)
            .args(["--explain", &visible, "--layout", layout])
            .output()
            .unwrap();
        assert!(output.status.success(), "{word}: {:?}", output.stderr);
        let text = String::from_utf8(output.stdout).unwrap();
        let actual = text
            .lines()
            .find_map(|line| line.strip_prefix("Replacement: \""))
            .and_then(|word| word.strip_suffix('"'))
            .unwrap();
        total += 1;
        if actual != desired {
            false_edits += usize::from(actual != visible);
            misses.push((word, actual.to_owned()));
        } else {
            correct += usize::from(word != desired);
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
    eprintln!("{total} cases, {correct} correct edits, {false_edits} false edits, {} errors, weighted cost {}",
        misses.len(), misses.len() + 9 * false_edits);
    assert_eq!(total, 60);
    assert_eq!(
        misses,
        known_misses
            .iter()
            .map(|&(word, actual)| (word, actual.to_owned()))
            .collect::<Vec<_>>()
    );
}

#[cfg(unix)]
#[test]
fn personal_export_is_private_exclusive_and_limited_to_saved_files() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let dir = std::env::temp_dir().join(format!("recast-export-{}", std::process::id()));
    let personal = if cfg!(target_os = "macos") {
        dir.join("Library/Application Support/recast/personal")
    } else {
        dir.join("recast/personal")
    };
    let export = |dest: &std::path::Path, extra: &[&str]| {
        fixture_command(env!("CARGO_BIN_EXE_recast"), &dir)
            .arg("--export-personal-data")
            .arg(dest)
            .args(extra)
            .output()
            .unwrap()
    };
    std::fs::create_dir_all(&personal).unwrap();
    let dest = dir.join("private export");
    assert!(export(&dest, &[]).status.success());
    assert!(!dest.exists());
    let private = "sentinelquartz\t3\nשלום\t5\n";
    let saved = format!("\u{feff}{private}");
    std::fs::write(personal.join("freq.txt"), &saved).unwrap();
    std::fs::write(personal.join("freq.123.tmp"), private).unwrap();
    std::fs::write(personal.join("notes.txt"), private).unwrap();
    symlink(personal.join("notes.txt"), personal.join("profile.txt")).unwrap();
    assert!(!export(&dest, &[]).status.success());
    assert!(!dest.exists());
    let profile = personal.join("profile.txt");
    std::fs::remove_file(&profile).unwrap();
    nix::unistd::mkfifo(&profile, nix::sys::stat::Mode::S_IRWXU).unwrap();
    assert!(!export(&dest, &[]).status.success());
    assert!(!dest.exists());
    std::fs::remove_file(&profile).unwrap();
    std::fs::write(&profile, [0xff]).unwrap();
    assert!(!export(&dest, &[]).status.success());
    assert!(!dest.exists());
    std::fs::remove_file(&profile).unwrap();
    assert_eq!(export(&dest, &["--stop"]).status.code(), Some(2));
    assert!(!dest.exists());
    let result = export(&dest, &[]);
    assert!(result.status.success(), "{result:?}");
    assert!(!String::from_utf8_lossy(&result.stdout).contains("sentinelquartz"));
    assert!(result.stderr.is_empty());
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 1);
    let copy = dest.join("freq.txt");
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), private);
    for path in [&dest, &copy] {
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
    std::fs::write(&copy, "existing").unwrap();
    assert!(!export(&dest, &[]).status.success());
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "existing");
    assert_eq!(
        std::fs::read_to_string(personal.join("freq.txt")).unwrap(),
        saved
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rescue_reads_only_stdin_and_protects_saved_rules() {
    use std::io::Write;
    use std::process::Stdio;

    let home = tempfile::tempdir().unwrap();
    let config = if cfg!(target_os = "macos") {
        home.path().join("Library/Application Support/recast")
    } else {
        home.path().join("recast")
    };
    let review = home.path().join("review.tsv");
    let run_rescue = |flag: &str, input: &[u8]| {
        let mut child = fixture_command(env!("CARGO_BIN_EXE_recast"), home.path())
            .arg(flag)
            .args((flag == "--rescue-apply").then_some(&review))
            .env("RECAST_PERSONAL", "1")
            .env("RECAST_RULE_STATS", "1")
            .env("RECAST_SMART_SELECTION", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    };
    let rescue = |input: &[u8]| run_rescue("--rescue", input);
    let preview = run_rescue("--rescue-preview", "🙂 tbh akuo\r\nיקךךם".as_bytes());
    assert!(preview.status.success() && preview.stderr.is_empty());
    assert_eq!(
        String::from_utf8(preview.stdout).unwrap(),
        concat!(
            "line\tcolumn\tstart_byte\tend_byte\tfrom\tto\tevidence\n",
            "1\t3\t5\t8\ttbh\tאני\tneighbor\n",
            "1\t7\t9\t13\takuo\tשלום\tword\n",
            "2\t1\t15\t25\tיקךךם\thello\tword\n",
        )
    );
    let draft = "🙂 tbh akuo\r\nיקךךם".as_bytes();
    let report = String::from_utf8(run_rescue("--rescue-preview", draft).stdout).unwrap();
    let rows: Vec<_> = report.lines().collect();
    let apply = |saved: &str| {
        std::fs::write(&review, saved).unwrap();
        run_rescue("--rescue-apply", draft)
    };
    assert_eq!(apply(&report).stdout, rescue(draft).stdout);
    assert_eq!(apply(rows[0]).stdout, draft);
    let subset = format!("\u{feff}{}\r\n{}\r\n{}", rows[0], rows[2], rows[3]);
    let selected = apply(&subset);
    assert!(selected.status.success() && selected.stderr.is_empty());
    assert_eq!(selected.stdout, "🙂 tbh שלום\r\nhello".as_bytes());
    for invalid in [
        String::new(),
        report.replace("hello", "changed"),
        report.replace("15\t25", "14\t25"),
        format!("{report}{}", rows[3]),
        [rows[0], rows[3], rows[1]].join("\n"),
    ] {
        let failed = apply(&invalid);
        assert!(!failed.status.success() && failed.stdout.is_empty() && !failed.stderr.is_empty());
    }
    std::fs::remove_file(&review).unwrap();
    let input = "🙂 hello\t(akuo), guko!\r\nשלום יקךךם cshev";
    let result = rescue(input.as_bytes());
    assert!(result.status.success() && result.stderr.is_empty());
    assert_eq!(
        result.stdout,
        "🙂 hello\t(שלום), עולם!\r\nשלום hello בדיקה".as_bytes()
    );

    #[cfg(unix)]
    {
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("ignore.txt"), "akuo\n").unwrap();
        std::fs::write(config.join("learned.txt"), "guko\t10\n").unwrap();
        std::fs::write(config.join("abbrev.txt"), "cshev = expansion\n").unwrap();
        let result = rescue(input.as_bytes());
        assert!(result.status.success() && result.stderr.is_empty());
        assert_eq!(result.stdout, input.replace("יקךךם", "hello").as_bytes());
        assert!(!config.join("personal").exists());
    }
    let invalid = fixture_command(env!("CARGO_BIN_EXE_recast"), home.path())
        .args(["--rescue", "--write-config"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(!config.join("config.toml").exists());
    let limit = 64 * 1024;
    let exact = vec![b'a'; limit];
    assert_eq!(rescue(&exact).stdout, exact);
    for bytes in [
        b"secret\0".to_vec(),
        b"secret\xff".to_vec(),
        vec![b'x'; limit + 1],
        "tuvc ".repeat(8000).into_bytes(),
    ] {
        let result = rescue(&bytes);
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&result.stderr).contains("secret"));
    }
}

#[test]
fn spacing_previews_respect_limits_preferences_and_word_rules() {
    let dir = tempfile::tempdir().unwrap();
    let check = |word: &str, expected: &str, settings: &[(&str, &str)], reason: &str| {
        let layout = if word.is_ascii() { "en" } else { "he" };
        let output = fixture_command(env!("CARGO_BIN_EXE_recast"), dir.path())
            .envs(settings.iter().copied())
            .args(["--explain", word, "--layout", layout])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.contains(&format!("Replacement: {expected:?}")),
            "{text}"
        );
        assert!(text.contains(reason), "{text}");
        if word == expected {
            assert!(!text.contains("Restored"), "{text}");
        }
    };
    check(
        "(Goodmorning!)",
        "(Good morning!)",
        &[],
        "curated English phrase",
    );
    check("תודהרבה,", "תודה רבה,", &[], "curated Hebrew phrase");
    check("מהשלומך", "מהשלומך", &[], "מה שלומך");
    check("thisis", "thisis", &[], "this is");
    check(
        "forthefirsttime",
        "for the first time",
        &[],
        "measured English phrase",
    );
    check("בסופושלדבר", "בסופו של דבר", &[], "measured Hebrew phrase");
    check("akuoguko,", "שלום עולם,", &[], "alternate layout");
    check("עםםגצםרמןמע!", "good morning!", &[], "alternate layout");
    for word in ["goodmorning", "תודהרבה", "akuoguko"] {
        for (key, value, reason) in [
            ("RECAST_SPLIT", "0", "Fix merged words is off"),
            ("RECAST_SPELL", "false", "Automatic spelling is off"),
            ("RECAST_SPELL_DIST", "0", "Automatic spelling is off"),
            (
                "RECAST_SPELL_MIN",
                "15",
                "shorter than the spelling minimum",
            ),
            ("RECAST_SPELL_RANK", "1", "frequency check"),
        ] {
            check(word, word, &[(key, value)], reason);
        }
    }
    check(
        "howareyou",
        "howareyou",
        &[("RECAST_SPELL_DIST", "1")],
        "edit limit",
    );
    check(
        "howareyou",
        "how are you",
        &[("RECAST_SPELL_DIST", "2")],
        "missing spaces",
    );
    check(
        "forthefirsttime",
        "forthefirsttime",
        &[("RECAST_SPELL_DIST", "2")],
        "edit limit",
    );
    check(
        "akuoguko",
        "שלום עולם",
        &[("RECAST_PREFER", "english")],
        "Every word passed the language preference checks",
    );
    check("נקדארקעשרגד", "best regards", &[], "alternate layout");
    check(
        "נקדארקעשרגד",
        "נקדארקעשרגד",
        &[("RECAST_PREFER", "hebrew")],
        "Layout preserved by language preference",
    );
    #[cfg(unix)]
    {
        let config = if cfg!(target_os = "macos") {
            dir.path().join("Library/Application Support/recast")
        } else {
            dir.path().join("recast")
        };
        std::fs::create_dir_all(config.join("personal")).unwrap();
        std::fs::write(config.join("ignore.txt"), "GoodMorning\nשלוםעולם\n").unwrap();
        std::fs::write(config.join("learned.txt"), "תודהרבה\t20\n").unwrap();
        std::fs::write(config.join("abbrev.txt"), "bestregards = Thanks\n").unwrap();
        std::fs::write(config.join("personal/freq.txt"), "howareyou\t3\n").unwrap();
        for word in ["goodmorning", "תודהרבה", "akuoguko"] {
            check(word, word, &[], "saved rule");
        }
        check("bestregards", "Thanks", &[], "Configured abbreviation");
        check(
            "bestregards",
            "bestregards",
            &[("RECAST_COMPLETE", "0")],
            "saved rule",
        );
        check(
            "howareyou",
            "howareyou",
            &[("RECAST_PERSONAL", "1")],
            "personal word",
        );
    }
}

#[test]
fn completion_preview_uses_the_requested_position_layout_and_context() {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], settings: &[(&str, &str)]| {
        let result = fixture_command(env!("CARGO_BIN_EXE_recast"), home.path())
            .args(args)
            .env("RECAST_PERSONAL", "1")
            .env("RECAST_RULE_STATS", "1")
            .envs(settings.iter().copied())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    for (lang, prior, prefix, phrase) in [
        ("en", "looking", "for", "forward to it"),
        ("he", "יום", "הו", "הולדת שמח"),
    ] {
        let args = ["--complete", prefix, "--layout", lang, "--context", prior];
        let choices = run(&args, &[]);
        assert!(choices.contains(phrase), "{choices}");
        assert!(!run(&args, &[("RECAST_PHRASE_COMPLETION", "0")]).contains(phrase));
        assert!(!run(&args[..4], &[]).contains(phrase));
    }
    let good = ["--complete", "Good", "--layout", "en", "--after-space"];
    let before = run(&good[..4], &[]);
    let after = run(&good, &[]);
    assert!(before.contains("2. \"Good morning\" (English)"), "{before}");
    assert!(after.contains("1. \"Good morning\" (English)"), "{after}");
    assert!(after.contains("Original: \"Good\""));
    assert!(!after.contains("5. "));
    let plain = run(&good, &[("RECAST_PHRASE_COMPLETION", "0")]);
    assert!(!plain.contains("Good morning"));
    assert!(plain.contains(before.lines().nth(1).unwrap()));
    assert!(run(&good, &[("RECAST_COMPLETE", "0")]).contains("completion is off"));
    assert!(run(&good, &[("RECAST_COMPLETE_MIN", "7")]).contains("No suggestions"));
    for (word, lang, prior, expected) in [
        ("תודה", "he", "", "תודה רבה"),
        ("שבוע", "he", "סוף", "שבוע נעים"),
        ("(Good!),", "en", "", "(Good morning!),"),
        ("me", "en", "Please LET", "me know"),
    ] {
        let show = |context| {
            run(
                &[
                    "--complete",
                    word,
                    "--layout",
                    lang,
                    "--context",
                    context,
                    "--after-space",
                ],
                &[],
            )
        };
        let choices = show(prior);
        assert!(choices.contains(&format!("1. {expected:?}")), "{choices}");
        if !prior.is_empty() {
            assert!(!show(&format!("{prior}\n")).contains(expected));
        }
    }
    // These complete Hebrew words have no local word extensions. Keep the
    // leading alternate-layout word before Space and the phrase after it.
    for (word, phrase) in [("גם", "גם לך"), ("שם", "שם פרטי")] {
        let args = ["--complete", word, "--layout", "he", "--after-space"];
        let plain = run(&args[..4], &[("RECAST_PHRASE_COMPLETION", "0")]);
        let before = run(&args[..4], &[]);
        let after = run(&args, &[]);
        assert_eq!(plain.lines().nth(1), before.lines().nth(1));
        assert!(
            before.contains(&format!("2. {phrase:?} (Hebrew)")),
            "{before}"
        );
        assert!(
            after.contains(&format!("1. {phrase:?} (Hebrew)")),
            "{after}"
        );
    }
    let partial = run(&["--complete=keyb", "--layout", "en"], &[]);
    assert!(partial.contains("1. \"keyboard\"") && partial.contains("2. \"keyboard layout\""));
    assert!(run(&["--complete", "לקטנם", "--layout", "he"], &[]).contains("\"keyboard\" (English)"));
    #[cfg(unix)]
    {
        let dir = if cfg!(target_os = "macos") {
            home.path().join("Library/Application Support/recast")
        } else {
            home.path().join("recast")
        };
        assert!(!dir.join("personal").exists());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("phrases.txt"),
            "good morning team\nZyquora release notes\nיום הולדת נפלא",
        )
        .unwrap();
        assert!(run(&good, &[]).contains("1. \"Good morning team\""));
        assert!(
            run(&["--complete", "Zyq", "--layout", "en"], &[]).contains("Zyquora release notes")
        );
        assert!(run(
            &["--complete", "הו", "--layout", "he", "--context", "יום"],
            &[]
        )
        .contains("הולדת נפלא"));
        assert!(!run(&good, &[("RECAST_PHRASE_COMPLETION", "0")]).contains("morning team"));
        for (key, layout, expected) in [
            ("gmt", "en", "good morning team"),
            ("(ZRN!)", "en", "(Zyquora release notes!)"),
            ("יהנ", "he", "יום הולדת נפלא"),
        ] {
            let args = ["--complete", key, "--layout", layout];
            let choices = run(&args, &[]);
            assert!(choices.contains(expected), "{choices}");
            assert!(!run(&args, &[("RECAST_PHRASE_COMPLETION", "0")]).contains(expected));
        }
        std::fs::write(
            dir.join("abbrev.txt"),
            "good = custom answer\ngmt = custom time\n",
        )
        .unwrap();
        let initials = run(&["--complete", "gmt", "--layout", "en"], &[]);
        assert!(
            initials.contains("custom time") && !initials.contains("morning team"),
            "{initials}"
        );
        let custom = run(&good, &[]);
        assert!(custom.contains("1. \"Custom answer\""), "{custom}");
        assert!(!custom.contains("Good morning"));
        assert!(!dir.join("personal").exists());
    }
}

#[test]
fn completion_preview_rejects_ambiguous_or_unsupported_requests() {
    let home = tempfile::tempdir().unwrap();
    for args in [
        &["--complete"][..],
        &["--complete=good", "--layout", "fr"],
        &["--complete=good", "--layout", "en", "--explain", "good"],
        &["--complete", "good morning", "--layout", "en"],
        &["--complete", "🙂", "--layout", "he"],
        &[
            "--complete",
            "good",
            "--layout",
            "en",
            "--after-space",
            "--after-space",
        ],
        &["--explain", "good", "--layout", "en", "--after-space"],
        &["--complete", "good", "--layout", "en", "--stop"],
    ] {
        let result = fixture_command(env!("CARGO_BIN_EXE_recast"), home.path())
            .args(args)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2), "{args:?}");
        assert!(result.stdout.is_empty());
    }
}

#[test]
fn phrase_discovery_is_read_only_and_rejects_bad_input_before_output() {
    use std::io::Write;
    use std::process::Stdio;

    let home = tempfile::tempdir().unwrap();
    let run = |input: &[u8]| {
        let mut child = fixture_command(env!("CARGO_BIN_EXE_recast"), home.path())
            .arg("--find-phrases")
            .env("RECAST_PERSONAL", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    };
    let out = run("Release notes ready. Release notes ready. Private content.".as_bytes());
    assert!(out.status.success() && out.stderr.is_empty());
    assert_eq!(
        out.stdout,
        "# 2 occurrences · initials rnr\nRelease notes ready\n".as_bytes()
    );
    let empty = run(b"Nothing repeated.");
    assert!(empty.status.success() && empty.stdout.is_empty());
    for input in [vec![0xff], vec![0], vec![b'x'; 65537]] {
        let failure = run(&input);
        assert!(!failure.status.success() && failure.stdout.is_empty());
    }
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
fn draft_review_round_trip_skips_rules_and_never_writes_source_or_learning() {
    use std::io::Write;
    use std::process::Stdio;

    let home = tempfile::tempdir().unwrap();
    let report = home.path().join("review.tsv");
    let run = |flag: &str, input: &[u8]| {
        let mut child = fixture_command(env!("CARGO_BIN_EXE_recast"), home.path())
            .arg(flag)
            .args((flag == "--review-apply").then_some(&report))
            .env("RECAST_PERSONAL", "1")
            .env("RECAST_RULE_STATS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    };
    let draft = "🙂 (akuo)\t“recieve!”\r\ngoodmorning. שלחתי לך קישיר.".as_bytes();
    let result = run("--review", draft);
    assert!(result.status.success() && result.stderr.is_empty());
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
    let rows = String::from_utf8(result.stdout).unwrap();
    assert_eq!(rows.lines().count(), 5, "{rows}");
    std::fs::write(&report, &rows).unwrap();
    let applied = run("--review-apply", draft);
    assert!(applied.status.success() && applied.stderr.is_empty());
    assert_eq!(
        applied.stdout,
        "🙂 (שלום)\t“receive!”\r\ngood morning. שלחתי לך קישור.".as_bytes()
    );
    let subset = rows
        .lines()
        .filter(|s| !s.ends_with("spelling"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&report, subset).unwrap();
    assert_eq!(
        run("--review-apply", draft).stdout,
        "🙂 (שלום)\t“recieve!”\r\ngood morning. שלחתי לך קישיר.".as_bytes()
    );
    std::fs::write(&report, rows.replace("receive", "forged")).unwrap();
    let failed = run("--review-apply", draft);
    assert!(!failed.status.success() && failed.stdout.is_empty());
    for input in [vec![0xff], vec![0], vec![b'x'; 65537]] {
        let failed = run("--review", &input);
        assert!(!failed.status.success() && failed.stdout.is_empty());
    }
    #[cfg(unix)]
    {
        let dir = if cfg!(target_os = "macos") {
            home.path().join("Library/Application Support/recast")
        } else {
            home.path().join("recast")
        };
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ignore.txt"), "akuo\n").unwrap();
        std::fs::write(dir.join("abbrev.txt"), "recieve = private expansion\n").unwrap();
        std::fs::write(dir.join("config.toml"), "split = false\nspell = false\n").unwrap();
        let protected = run("--review", draft);
        assert!(protected.status.success());
        assert_eq!(
            String::from_utf8(protected.stdout).unwrap().lines().count(),
            1
        );
        std::fs::write(&report, &rows).unwrap();
        let stale = run("--review-apply", draft);
        assert!(!stale.status.success() && stale.stdout.is_empty());
        assert!(!dir.join("personal").exists());
    }
}
