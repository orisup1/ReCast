//! Capture, injection, and the shared machinery between them.
//!
//! `engine` holds the listener state machine, written once and generic over the
//! [`engine::Platform`] each OS implements. The three OS modules hold only what
//! is genuinely their own: how keystrokes arrive, how a replacement is put on
//! screen, and how the process starts up.
//!
//! `textkeys` is the part macOS and Windows share — both capture `rdev::Key`
//! and both insert corrections as text — so that the answers they give the
//! engine are single-sourced even though the two remain separate platforms with
//! separate injection.

pub mod engine;

/// Quartz carries at most 20 UTF-16 units per keyboard event.
/// Keep surrogate pairs together and give each payload its own press/release pair.
#[cfg(any(target_os = "macos", test))]
fn unicode_text_events(text: &str, mut emit: impl FnMut(&[u16], bool) -> Option<()>) -> Option<()> {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let mut remaining = utf16.as_slice();
    while !remaining.is_empty() {
        let mut count = remaining.len().min(20);
        if count < remaining.len() && (0xd800..=0xdbff).contains(&remaining[count - 1]) {
            count -= 1;
        }
        let (chunk, tail) = remaining.split_at(count);
        for down in [true, false] {
            emit(chunk, down)?;
        }
        remaining = tail;
    }
    Some(())
}

#[cfg(test)]
#[test]
fn quartz_text_events_preserve_long_strings_and_surrogate_boundaries() {
    for text in [
        String::new(),
        "short text".into(),
        "x".repeat(20),
        "x".repeat(21),
        "an abbreviation that expands beyond one keyboard event".into(),
        "שלום עולם ".repeat(8),
        format!("{}🙂z", "x".repeat(19)),
        "🙂".repeat(21),
    ] {
        let mut events = Vec::new();
        unicode_text_events(&text, |units, down| {
            events.push((units.to_vec(), down));
            Some(())
        })
        .unwrap();
        assert_eq!(events.len() % 2, 0);
        for pair in events.as_chunks::<2>().0 {
            assert!(pair[0].1);
            assert!(!pair[1].1);
            assert_eq!(pair[0].0, pair[1].0);
            assert!(!pair[0].0.is_empty());
            assert!(pair[0].0.len() <= 20);
            String::from_utf16(&pair[0].0).expect("a payload must not split a surrogate pair");
        }
        // Model Quartz's bounded event payload for both press-only and release-only consumers.
        for down in [true, false] {
            let received: Vec<u16> = events
                .iter()
                .filter(|(_, pressed)| *pressed == down)
                .flat_map(|(units, _)| units.iter().take(20).copied())
                .collect();
            assert_eq!(String::from_utf16(&received).unwrap(), text);
        }
    }
}

/// Start workers only after Linux has forked: other threads do not survive fork.
fn start_background_tasks(control: &std::sync::Arc<crate::types::AppControl>) {
    crate::complete::spawn_watcher();
    crate::layout::spawn_watcher();
    crate::personal::init();
    crate::status::start(std::sync::Arc::clone(control));
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod textkeys;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
mod wayland_input;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod tray;

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod log_viewer;

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod word_rules;

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) mod desktop;

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod preferences;

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod history;

#[cfg(any(target_os = "macos", target_os = "windows", test))]
mod tray_icon;

/// Friendly label plus the exact identifier used by the exclusion engine.
pub fn active_application() -> Option<(String, String)> {
    #[cfg(target_os = "macos")]
    {
        use cocoa::base::{id, nil};
        use cocoa::foundation::NSAutoreleasePool;
        use objc::{class, msg_send, sel, sel_impl};
        unsafe {
            let pool = NSAutoreleasePool::new(nil);
            let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
            let app: id = msg_send![workspace, frontmostApplication];
            let result = (|| {
                if app == nil {
                    return None;
                }
                let pid: i32 = msg_send![app, processIdentifier];
                if pid == std::process::id() as i32 {
                    return None;
                }
                let name: id = msg_send![app, localizedName];
                let bundle: id = msg_send![app, bundleIdentifier];
                let string = |value: id| -> Option<String> {
                    if value == nil {
                        return None;
                    }
                    let ptr: *const std::os::raw::c_char = msg_send![value, UTF8String];
                    if ptr.is_null() {
                        return None;
                    }
                    std::ffi::CStr::from_ptr(ptr)
                        .to_str()
                        .ok()
                        .map(str::to_string)
                };
                Some((string(name)?, string(bundle)?))
            })();
            let _: () = msg_send![pool, drain];
            result
        }
    }
    #[cfg(target_os = "windows")]
    {
        use engine::Platform;
        let focus = windows::Windows::focus()?;
        let mut pid = 0;
        unsafe {
            winapi::um::winuser::GetWindowThreadProcessId(focus as _, &mut pid);
        }
        if pid == std::process::id() {
            return None;
        }
        let id = windows::Windows::app_id(&focus)?;
        Some((id.trim_end_matches(".exe").to_string(), id))
    }
    #[cfg(target_os = "linux")]
    {
        if !crate::layout::focus_supported() {
            return None;
        }
        let id = crate::layout::focused_target()?.app?;
        if id.eq_ignore_ascii_case("recast") {
            return None;
        }
        Some((id.clone(), id))
    }
}

/// Shared status wording for live controls. It never reads the focused text.
pub fn status(control: &crate::types::AppControl) -> String {
    status_with_application(control).0
}

pub(crate) fn status_with_application(
    control: &crate::types::AppControl,
) -> (String, Option<String>) {
    let application = active_application();
    #[cfg(target_os = "macos")]
    return status_for::<macos::Mac>(control, application.as_ref());
    #[cfg(target_os = "windows")]
    return status_for::<windows::Windows>(control, application.as_ref());
    #[cfg(target_os = "linux")]
    return status_for::<linux::Linux>(control, application.as_ref());
}

fn status_for<P: engine::Platform>(
    control: &crate::types::AppControl,
    frontmost: Option<&(String, String)>,
) -> (String, Option<String>) {
    let focus = P::focus();
    let focused_app = focus.as_ref().and_then(P::app_id);
    let own_focus = focus.as_ref().is_some_and(P::is_own_focus);
    // An open menu can leave the frontmost app known without text focus.
    // Use that identity for display without clearing an app pause.
    let fallback_app = frontmost
        .filter(|_| focus.is_none())
        .map(|(_, id)| id.as_str());
    let mode = control
        .effective_app_mode(focused_app.as_deref(), own_focus)
        .or_else(|| fallback_app.and_then(|id| control.app_mode(Some(id))));
    let app_id = focused_app.as_deref().or(fallback_app);
    let app_name = frontmost
        .filter(|(_, id)| app_id.is_some_and(|app| app.eq_ignore_ascii_case(id)))
        .map(|(name, _)| name.as_str())
        .or(app_id);
    let summary = status_summary::<P>(
        control,
        mode,
        P::requires_focus() && !focus.as_ref().is_some_and(P::has_text_focus),
        app_name,
    );
    let app = focused_app.or_else(|| fallback_app.map(str::to_owned));
    (summary, app.filter(|_| !own_focus))
}

fn status_summary<P: engine::Platform>(
    control: &crate::types::AppControl,
    mode: Option<crate::config::AppMode>,
    waiting_for_focus: bool,
    app_name: Option<&str>,
) -> String {
    if !control.is_switched_on() {
        return "Disabled until you enable it — choose Enable correction in Settings or the tray. This setting survives restarts.".into();
    }
    if control
        .word_rules_open
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return "Paused while editing word rules — save or cancel the editor to resume.".into();
    }
    if let Some(left) = control.pause_remaining() {
        return format!(
            "Paused · {} min remaining — choose Resume to continue now.",
            left.as_secs() / 60 + 1
        );
    }
    if !control
        .listener_ready
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return "Keyboard listener unavailable — check permissions and connected keyboards, then reopen ReCast if needed.".into();
    }
    if !P::input_allowed() {
        return P::input_block_reason().into();
    }
    if let Some(id) = control.paused_app() {
        return format!("Paused in {id} — switch to another application or choose Resume in {id}.");
    }
    if waiting_for_focus && app_name.is_none() {
        return "Text focus unavailable — click a text field. If this persists, check ReCast's Accessibility permission. Correction waits for identifiable focus.".into();
    }
    let Some(mode) = mode else {
        return "Cannot identify this application — check application-detection support. Configured app restrictions stay enforced.".into();
    };
    let state = if waiting_for_focus {
        "Enabled"
    } else {
        "Active"
    };
    let active = app_name.map_or_else(|| state.to_string(), |name| format!("{state} in {name}"));
    let summary = match mode {
        crate::config::AppMode::Off => {
            return format!("Paused in {} — choose Full correction, Layout only, or Manual only in this application's mode menu.", app_name.unwrap_or("this application"))
        }
        _ if P::current_layout().is_none() => return "Keyboard layout unavailable — enable English and Hebrew keyboards and check the layout backend.".into(),
        crate::config::AppMode::LayoutOnly => {
            format!("{active} · Layout only — spelling, abbreviations, and completion are off.")
        }
        crate::config::AppMode::ManualOnly => format!("{active} · Manual correction only — use a typing shortcut, or choose Full correction in the application mode menu."),
        crate::config::AppMode::Full => format!("{active} · Full correction — correction follows your enabled settings."),
    };
    if waiting_for_focus {
        format!("{summary} Waiting for the application to expose a focused text field.")
    } else {
        summary
    }
}

#[cfg(target_os = "windows")]
mod windows_selection;
