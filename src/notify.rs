//! The one time ReCast interrupts you.
//!
//! Everything this program does happens inside other people's text fields, with
//! no window of its own, which makes its two gestures (double-tap Ctrl to undo or convert
//! a word, tap Right Shift to finish a word) invisible: they are in
//! the README, and the README is not where anyone is when their word is
//! silently rewritten for the first time. So the first correction — ever, not
//! per run — says so once, and then never again.
//!
//! Once is the whole design. A notification per correction would be worse than
//! no notification at all, and a hint the user has already read is noise, so
//! the marker file that records "they have seen this" lives in the config
//! directory and outlives the process.

use std::sync::atomic::{AtomicBool, Ordering};

pub fn shortcuts() -> String {
    let config = crate::config::Config::global();
    format!(
        "Keep typing normally. Space checks the word. Shift+Space keeps it as typed just this once. Mint marks a correction, amber marks undo, and EN or HE shows the new keyboard layout. Enter is never replayed.\n\nUndo a correction: {}. Extra spaces preserve undo. On supported macOS, Windows, and Linux AT-SPI fields, up to 32 following characters also survive undo. Enter, cursor movement, or changing fields ends it. Undo leaves the word alone for this session. Use Ignore word to save an exception.\n\nFix an unchanged word or selected text: {}. Converts the keyboard layout, including unknown words. Repeat to restore it. Selection rescue requires a supported editable field; Linux needs the automatically detected accessibility helper.\n\nSpelling alternatives: {} before or after Space.\nComplete a word: {} before or after Space.\nOn macOS, repeat to browse the caret strip; type or press Space to accept. Escape or Enter cancels. Windows/Linux replace directly as you cycle. Your original text is included; keep tapping for more choices.\n\nOptional undo-only key: {}. Configure in Settings > Shortcuts. A separate key acts immediately; sharing the double-tap key waits half a second.\n\nUse quick modifier taps. Holding a modifier or using a keyboard shortcut does not request correction. ReCast processes typing locally. Recent corrections stay in memory; word exceptions are saved locally.",
        config.undo_gesture(),
        config.action_gesture(),
        config.correction_gesture(),
        config.completion_gesture(),
        crate::practice::shortcut_label(&config.undo_shortcut),
    )
}

/// Explicitly requested help may use a dialog; typing notifications must not.
#[cfg(target_os = "macos")]
pub fn dialog(title: &str, body: &str, buttons: &[&str]) -> usize {
    dialog_with_destination(title, body, buttons, None)
}

#[cfg(target_os = "macos")]
pub enum DialogDestination<'a> {
    Settings(&'a str),
    Reveal(&'a std::path::Path),
}

/// Hand off focus only after the next setup dialog has appeared. Opening Settings
/// before runModal would immediately cover it with the new ReCast dialog.
#[cfg(target_os = "macos")]
pub fn dialog_with_destination(
    title: &str,
    body: &str,
    buttons: &[&str],
    destination: Option<DialogDestination<'_>>,
) -> usize {
    use cocoa::base::{id, nil, YES};
    use cocoa::foundation::{NSAutoreleasePool, NSString};
    use objc::{class, msg_send, sel, sel_impl};
    unsafe {
        let pool = NSAutoreleasePool::new(nil);
        let app: id = msg_send![class!(NSApplication), sharedApplication];
        let _: bool = msg_send![app, setActivationPolicy: 1isize];
        let _: () = msg_send![app, activateIgnoringOtherApps: YES];
        let alert: id = msg_send![class!(NSAlert), new];
        let heading = NSString::alloc(nil).init_str(title);
        let text = NSString::alloc(nil).init_str(body);
        let _: () = msg_send![alert, setMessageText: heading];
        let _: () = msg_send![alert, setInformativeText: text];
        for (index, button) in buttons.iter().enumerate() {
            let label = NSString::alloc(nil).init_str(button);
            let native_button: id = msg_send![alert, addButtonWithTitle: label];
            let _: () = msg_send![native_button, setTag: (1000 + index) as isize];
            if *button == "Quit" {
                let escape = NSString::alloc(nil).init_str("\u{1b}");
                let _: () = msg_send![native_button, setKeyEquivalent: escape];
                let _: () = msg_send![escape, release];
            }
            let _: () = msg_send![label, release];
        }
        if let Some(destination) = destination {
            let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
            let (selector, argument) = match destination {
                DialogDestination::Settings(url) => {
                    let text = NSString::alloc(nil).init_str(url);
                    let url: id = msg_send![class!(NSURL), URLWithString: text];
                    let _: () = msg_send![text, release];
                    (sel!(openURL:), url)
                }
                DialogDestination::Reveal(path) => {
                    let text = NSString::alloc(nil).init_str(&path.to_string_lossy());
                    let url: id = msg_send![class!(NSURL), fileURLWithPath: text];
                    let urls: id = msg_send![class!(NSArray), arrayWithObject: url];
                    let _: () = msg_send![text, release];
                    (sel!(activateFileViewerSelectingURLs:), urls)
                }
            };
            let mode = NSString::alloc(nil).init_str("NSModalPanelRunLoopMode");
            let modes: id = msg_send![class!(NSArray), arrayWithObject: mode];
            let _: () = msg_send![workspace, performSelector: selector withObject: argument afterDelay: 0.0f64 inModes: modes];
            let _: () = msg_send![mode, release];
        }
        let result: isize = msg_send![alert, runModal];
        let _: () = msg_send![heading, release];
        let _: () = msg_send![text, release];
        let _: () = msg_send![alert, release];
        let _: () = msg_send![pool, drain];
        result
            .checked_sub(1000)
            .and_then(|index| usize::try_from(index).ok())
            .unwrap_or(buttons.len())
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn show_shortcuts() {
    #[cfg(target_os = "macos")]
    dialog("Typing shortcuts", &shortcuts(), &["Done"]);
    #[cfg(target_os = "windows")]
    unsafe {
        use winapi::um::winuser::{MessageBoxW, MB_ICONINFORMATION, MB_OK};
        let title: Vec<u16> = "Typing shortcuts".encode_utf16().chain(Some(0)).collect();
        let body: Vec<u16> = shortcuts().encode_utf16().chain(Some(0)).collect();
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

/// Whether this run has already dealt with the hint — checked before the
/// filesystem is, so the steady state costs one relaxed atomic load per
/// correction rather than a `stat`.
static HANDLED: AtomicBool = AtomicBool::new(false);

/// Called on every correction; acts on the first one this user has ever had.
///
/// The work happens on a spawned thread because the caller is a keyboard event
/// callback: on macOS it runs inside the event tap, where blocking on a
/// subprocess would stall the keystroke itself and eventually have the OS
/// disable the tap out from under us.
/// Deliberately says nothing about *which* word. The user has just watched it
/// happen on screen, so the words add little — and a notification is a copy of
/// text that outlives the moment, sitting in a notification centre after the
/// window it came from is closed. On macOS a password field is already out of
/// reach (see `platform::macos::secure_input_active`), but there is no
/// equivalent signal on Linux or Windows, and this fires exactly once with no
/// way to know what it is about to quote.
pub fn first_correction_hint() {
    // The test suite records corrections by the dozen; none of them should
    // reach the user's desktop or write the marker into their config
    // directory, which would also cost them the hint for real.
    if cfg!(test) || HANDLED.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new().spawn(|| {
        if crate::prefs::welcomed() {
            return;
        }
        submit_notice(
            "ReCast just corrected a word",
            &format!(
                "Keep typing normally. To undo, {}. More options in Help > Typing shortcuts.",
                crate::practice::restore_instruction(&crate::config::Config::global())
            ),
            true,
        );
    });
}

/// Show a desktop notification. Best-effort on every platform: a missing
/// notification daemon is not a reason to do anything else differently.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn notify(title: &str, body: &str) {
    submit_notice(title, body, false);
}

fn submit_notice(title: &str, body: &str, welcome: bool) {
    #[cfg(target_os = "linux")]
    let result = std::process::Command::new("notify-send")
        .args(["-a", "ReCast", title, body])
        .status();
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("osascript")
        .args([
            "-e",
            "on run argv\n display notification (item 2 of argv) with title (item 1 of argv)\nend run",
            "--",
            title,
            body,
        ])
        .status();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if welcome && result.is_ok_and(|status| status.success()) {
        crate::prefs::mark_welcomed();
    }
    #[cfg(target_os = "windows")]
    {
        // The tray thread presents these without opening or focusing a window.
        if let Ok(mut pending) = WINDOWS_NOTICES.lock() {
            if pending.len() < 8 {
                pending.push_back(Notice {
                    title: title.to_owned(),
                    body: body.to_owned(),
                    welcome,
                });
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub struct Notice {
    pub title: String,
    pub body: String,
    pub welcome: bool,
}

#[cfg(target_os = "windows")]
pub static WINDOWS_NOTICES: std::sync::Mutex<std::collections::VecDeque<Notice>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[test]
fn welcome_marker_requires_an_accepted_notification() {
    const CHILD: &str = "RECAST_TEST_NOTIFY_EXIT";
    const TITLE: &str = r#"ReCast "test""#;
    const BODY: &str = "Open the file \"Work\\Notes\".\nThen try again.";
    if let Some(code) = std::env::var_os(CHILD) {
        assert!(!crate::prefs::welcomed());
        submit_notice(TITLE, BODY, true);
        assert_eq!(crate::prefs::welcomed(), code == "0");
        if code == "0" {
            std::fs::remove_dir_all(crate::complete::config_dir().unwrap()).unwrap();
        }
        return;
    }

    use std::os::unix::fs::PermissionsExt;
    let dir = crate::complete::config_dir().unwrap().join("notify-test");
    std::fs::create_dir_all(&dir).unwrap();
    let command = dir.join(if cfg!(target_os = "macos") {
        "osascript"
    } else {
        "notify-send"
    });
    std::fs::write(
        &command,
        format!(
            "#!/bin/sh\nwhile [ \"$#\" -gt 2 ]; do shift; done\n\
             [ \"$1\" = \"$RECAST_TEST_NOTICE_TITLE\" ] && [ \"$2\" = \"$RECAST_TEST_NOTICE_BODY\" ] || exit 2\n\
             exit \"${CHILD}\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o700)).unwrap();
    for code in ["1", "0"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "notify::welcome_marker_requires_an_accepted_notification",
            ])
            .env("PATH", &dir)
            .env(CHILD, code)
            .env("RECAST_TEST_NOTICE_TITLE", TITLE)
            .env("RECAST_TEST_NOTICE_BODY", BODY)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}
