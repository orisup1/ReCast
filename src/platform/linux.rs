use super::engine::{self, Engine, Injection, Plan, Platform};
use crate::dictionary::Dict;
use crate::keymap::{
    english_char_to_evkey_shifted, evkey_to_english_char, evkey_to_english_char_shifted,
    evkey_to_hebrew_char,
};
use crate::types::{AppControl, Language};
use evdev::{
    raw_stream::{self, RawDevice},
    uinput::VirtualDevice,
    AttributeSet, EventSummary, InputEvent, KeyCode, LedCode, SynchronizationCode,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::Duration;
type Typed = engine::Typed<KeyCode>;

pub struct Linux;

static FEEDBACK_ACTIVE: AtomicBool = AtomicBool::new(false);

pub struct Injector {
    device: Mutex<VirtualDevice>,
    started: AtomicBool,
    capturing: AtomicUsize,
    locked_mods: AtomicU32,
    locks_known: AtomicBool,
    route: Mutex<InjectionRoute>,
}

#[derive(Clone)]
enum InjectionRoute {
    Keycodes { source: Option<Language> },
    Native(String),
    Wayland { source: Language, target: Language },
}

struct InputActivityGuard<'a>(&'a AtomicUsize);
impl<'a> InputActivityGuard<'a> {
    fn new(active: &'a AtomicUsize) -> Self {
        active.fetch_add(1, Ordering::AcqRel);
        Self(active)
    }
}
impl Drop for InputActivityGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Keep literal text alongside physical keys: verified undo may restore one
/// layout while preserving a suffix typed under the other.
#[derive(Clone)]
pub struct Retype {
    keys: Vec<(KeyCode, bool)>,
    text: String,
}

impl Retype {
    // Preparation and delivery must agree about which physical keys will be pressed.
    fn replay_keys(&self, expected: &str, erase: usize) -> Option<(usize, &[(KeyCode, bool)])> {
        let (remaining, _) = super::replay_tail(expected, erase, &self.text)?;
        Some((remaining, self.keys.get(erase - remaining..)?))
    }
}

/// Release a reader's ownership even when it unwinds before normal disconnect.
pub(super) struct InputDeviceGuard<P: Platform> {
    engine: Arc<Engine<P>>,
    device: usize,
}

impl<P: Platform> InputDeviceGuard<P> {
    pub(super) fn new(engine: &Arc<Engine<P>>, device: usize) -> Self {
        Self {
            engine: Arc::clone(engine),
            device,
        }
    }
}

impl<P: Platform> Drop for InputDeviceGuard<P> {
    fn drop(&mut self) {
        self.engine
            .input_device_removed(self.device, &HashSet::new());
    }
}

#[test]
fn physical_replay_uses_the_same_tail_as_literal_text() {
    for (before, after, lang, erase, inserted) in [
        ("keyb", "keyboard", Language::English, 0, "oard"),
        ("תודדה ", "תודה", Language::Hebrew, 3, "ה"),
        ("akuo ", "שלום", Language::Hebrew, 5, "שלום"),
    ] {
        let payload = Linux::retype_completion(after, lang).unwrap();
        let (count, keys) = payload.replay_keys(before, before.chars().count()).unwrap();
        assert_eq!(count, erase);
        assert_eq!(keys, Linux::retype_completion(inserted, lang).unwrap().keys);
    }
}

#[cfg(test)]
#[test]
fn completion_keys_match_the_active_language() {
    let keys = Linux::retype_completion("שלום", Language::Hebrew)
        .unwrap()
        .keys;
    let text: String = keys
        .iter()
        .filter_map(|(key, _)| evkey_to_hebrew_char(*key))
        .collect();
    assert_eq!(text, "שלום");
    assert!(keys.iter().all(|(_, shift)| !shift));
    let keys = Linux::retype_completion("Keyboard", Language::English)
        .unwrap()
        .keys;
    let text: String = keys
        .iter()
        .filter_map(|(key, shift)| {
            evkey_to_english_char_shifted(*key, *shift).map(|c| {
                if *shift {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
        })
        .collect();
    assert_eq!(text, "Keyboard");
    assert!(Linux::retype_completion("🙂", Language::Hebrew).is_none());
}

#[cfg(test)]
#[test]
fn native_undo_payload_keeps_suffix_literal_across_layouts() {
    let original: Vec<_> = "akuo"
        .chars()
        .map(|c| Typed {
            key: english_char_to_evkey_shifted(c).unwrap().0,
            shift: false,
        })
        .collect();
    let mut payload = Linux::retype_original(&original, Language::English);
    Linux::append_retype(
        &mut payload,
        Linux::retype_completion(" שלום", Language::Hebrew).unwrap(),
    );
    assert_eq!(payload.text, "akuo שלום");
    assert_eq!(Linux::retype_len(&payload), 9);
    assert_eq!(payload.keys.len(), 9);

    Linux::append_verified_text(&mut payload, " עוד text").unwrap();
    assert_eq!(payload.text, "akuo שלום עוד text");
    assert_eq!(payload.keys.len(), 9);
}

fn injection_shift(key: KeyCode, shift: bool, caps_lock: bool, lang: Option<Language>) -> bool {
    if lang == Some(Language::English)
        && Linux::english_char_plain(key).is_some_and(|c| c.is_ascii_alphabetic())
    {
        shift != caps_lock
    } else {
        shift
    }
}

#[cfg(test)]
#[test]
fn english_replay_preserves_requested_case_with_caps_lock_on_or_off() {
    for text in [
        "abcdefghijklmnopqrstuvwxyz",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "Mixed(cAsE)12![];",
    ] {
        for caps_lock in [false, true] {
            let keys = Linux::retype_completion(text, Language::English)
                .unwrap()
                .keys;
            let visible: String = keys
                .into_iter()
                .map(|(key, shift)| {
                    let physical_shift =
                        injection_shift(key, shift, caps_lock, Some(Language::English));
                    let c = Linux::english_char(key, physical_shift).unwrap();
                    if c.is_ascii_alphabetic() && (physical_shift != caps_lock) {
                        c.to_ascii_uppercase()
                    } else {
                        c
                    }
                })
                .collect();
            assert_eq!(visible, text);
        }
    }
}

#[cfg(test)]
impl Retype {
    pub fn iter(&self) -> std::slice::Iter<'_, (KeyCode, bool)> {
        self.keys.iter()
    }
}

impl Platform for Linux {
    type Key = KeyCode;
    type Retype = Retype;
    const VERIFIED_REPLACEMENT: bool = true;
    type Injector = Injector;
    type Focus = crate::layout::Focus;
    const SHIFT_LEFT: KeyCode = KeyCode::KEY_LEFTSHIFT;
    const SHIFT_RIGHT: KeyCode = KeyCode::KEY_RIGHTSHIFT;
    const CTRL_LEFT: KeyCode = KeyCode::KEY_LEFTCTRL;
    const CTRL_RIGHT: KeyCode = KeyCode::KEY_RIGHTCTRL;
    const CAPS_LOCK: KeyCode = KeyCode::KEY_CAPSLOCK;
    const BACKSPACE: KeyCode = KeyCode::KEY_BACKSPACE;
    const DEDUP_WINDOW: Option<Duration> = Some(Duration::from_millis(5));
    const ABORT_UNDO_IF_LAYOUT_REFUSED: bool = true;
    fn is_terminator(key: KeyCode) -> bool {
        matches!(
            key,
            KeyCode::KEY_SPACE | KeyCode::KEY_ENTER | KeyCode::KEY_KPENTER
        )
    }
    fn is_line_break(key: KeyCode) -> bool {
        matches!(key, KeyCode::KEY_ENTER | KeyCode::KEY_KPENTER)
    }
    fn is_reset(key: KeyCode) -> bool {
        use KeyCode as K;
        matches!(
            key,
            K::KEY_TAB
                | K::KEY_ESC
                | K::KEY_LEFT
                | K::KEY_RIGHT
                | K::KEY_UP
                | K::KEY_DOWN
                | K::KEY_HOME
                | K::KEY_END
                | K::KEY_PAGEUP
                | K::KEY_PAGEDOWN
                | K::KEY_INSERT
                | K::KEY_DELETE
        ) || Self::is_mouse_button(key)
    }
    fn is_mouse_button(key: KeyCode) -> bool {
        matches!(
            key,
            KeyCode::BTN_LEFT
                | KeyCode::BTN_RIGHT
                | KeyCode::BTN_MIDDLE
                | KeyCode::BTN_SIDE
                | KeyCode::BTN_EXTRA
                | KeyCode::BTN_FORWARD
                | KeyCode::BTN_BACK
                | KeyCode::BTN_TASK
        )
    }
    fn is_modifier(key: KeyCode) -> bool {
        use KeyCode as K;
        matches!(
            key,
            K::KEY_LEFTSHIFT
                | K::KEY_RIGHTSHIFT
                | K::KEY_LEFTCTRL
                | K::KEY_RIGHTCTRL
                | K::KEY_LEFTALT
                | K::KEY_RIGHTALT
                | K::KEY_LEFTMETA
                | K::KEY_RIGHTMETA
                | K::KEY_CAPSLOCK
        )
    }
    fn english_char(key: KeyCode, shift: bool) -> Option<char> {
        evkey_to_english_char_shifted(key, shift)
    }
    fn english_char_plain(key: KeyCode) -> Option<char> {
        evkey_to_english_char(key)
    }
    fn hebrew_char(key: KeyCode) -> Option<char> {
        evkey_to_hebrew_char(key)
    }
    fn retype_original(keys: &[Typed], lang: Language) -> Self::Retype {
        Retype {
            keys: keys.iter().map(|t| (t.key, t.shift)).collect(),
            text: engine::reading::<Self>(keys, lang),
        }
    }
    fn retype_text(text: &str) -> Option<Self::Retype> {
        Some(Retype {
            keys: text
                .chars()
                .map(english_char_to_evkey_shifted)
                .collect::<Option<_>>()?,
            text: text.to_owned(),
        })
    }
    fn retype_completion(text: &str, lang: Language) -> Option<Self::Retype> {
        if lang == Language::Hebrew {
            let mut retype =
                Self::retype_text(&crate::keymap::hebrew_text_to_physical_english(text)?)?;
            retype.text = text.to_owned();
            Some(retype)
        } else {
            Self::retype_text(text)
        }
    }
    fn retype_len(retype: &Self::Retype) -> usize {
        retype.text.chars().count()
    }
    fn append_retype(retype: &mut Self::Retype, tail: Self::Retype) {
        retype.keys.extend(tail.keys);
        retype.text.push_str(&tail.text);
    }
    fn append_verified_text(retype: &mut Self::Retype, text: &str) -> Option<()> {
        retype.text.push_str(text);
        Some(())
    }
    fn buffer_after(retype: &Self::Retype, _: Language) -> Vec<Typed> {
        retype
            .keys
            .rsplit(|(key, _)| {
                matches!(
                    *key,
                    KeyCode::KEY_SPACE | KeyCode::KEY_ENTER | KeyCode::KEY_TAB
                )
            })
            .next()
            .unwrap_or_default()
            .iter()
            .map(|&(key, shift)| Typed { key, shift })
            .collect()
    }
    fn capture_pending(injector: &Self::Injector) -> bool {
        injector.capturing.load(Ordering::Acquire) != 0
    }
    fn injection_started(injector: &Self::Injector) -> bool {
        injector.started.load(Ordering::Acquire)
    }
    fn injecting_flag(_: &Self::Injector) -> Option<&std::sync::atomic::AtomicBool> {
        None
    }
    fn show_feedback(focus: &Self::Focus, feedback: engine::Feedback) {
        let Some(control) = focus.control.as_deref().filter(|_| !focus.blocked) else {
            return;
        };
        let ranges: Vec<_> = feedback
            .ranges
            .iter()
            .map(|r| [r.start, r.length])
            .collect();
        let preview = feedback.preview.as_ref().map(|p| {
            serde_json::json!({
                "start": p.start, "expected": p.expected, "original": p.original,
            })
        });
        FEEDBACK_ACTIVE.store(true, Ordering::Release);
        crate::layout::desktop::notify(serde_json::json!({
            "action": "tint", "focus": control, "ranges": ranges,
            "undo": feedback.undo, "badge": feedback.badge(),
            "preview": preview, "duration": feedback.remaining().as_secs_f64(),
        }));
    }
    fn fade_feedback() {
        if FEEDBACK_ACTIVE.swap(false, Ordering::AcqRel) {
            crate::layout::desktop::notify(serde_json::json!({"action": "fade"}));
        }
    }
    fn focus() -> Option<Self::Focus> {
        crate::layout::focused_target()
    }
    fn input_allowed() -> bool {
        crate::layout::current_layout().is_some()
    }
    fn input_allowed_in(focus: Option<&Self::Focus>) -> bool {
        !focus.is_some_and(|f| f.blocked) && Self::input_allowed()
    }
    fn replacement_allowed() -> bool {
        crate::layout::fresh_layout().is_some()
    }
    fn input_block_reason(focus: Option<&Self::Focus>) -> &'static str {
        if focus.is_some_and(|field| field.blocked) {
            return "Protected text field — correction resumes in an ordinary editable field.";
        }
        "Keyboard mapping unavailable or unsupported — use standard US and Hebrew layouts; GNOME Wayland also needs the ReCast Shell extension."
    }
    fn selection(focus: &Self::Focus) -> Option<engine::Selection> {
        let target = focus.control.as_deref()?;
        if Self::focus().as_ref() != Some(focus) {
            return None;
        }
        let value = crate::layout::desktop::request(
            serde_json::json!({"action":"selection","focus":target}),
        )?;
        desktop_selection(value)
    }
    fn replace_selection(
        engine: &Engine<Self>,
        focus: &Self::Focus,
        expected: &engine::Selection,
        text: &str,
        generation: u64,
    ) -> Option<engine::Selection> {
        let target = focus.control.as_deref()?;
        if !engine.replacement_valid(generation) || Self::focus().as_ref() != Some(focus) {
            return None;
        }
        let value = crate::layout::desktop::request(
            serde_json::json!({"action":"replace", "focus":target,
            "expected":{"start":expected.start,"length":expected.length,"text":expected.text}, "text":text}),
        )?;
        desktop_selection(value)
    }
    fn app_id(focus: &Self::Focus) -> Option<String> {
        focus.app.clone()
    }
    fn requires_focus() -> bool {
        crate::layout::focus_supported()
    }
    fn is_own_focus(focus: &Self::Focus) -> bool {
        focus
            .app
            .as_deref()
            .is_some_and(|app| app.eq_ignore_ascii_case("recast"))
    }
    fn prepare_injection(
        engine: &Engine<Self>,
        plan: &Plan<Self>,
        generation: u64,
        target_layout: Option<Language>,
    ) -> bool {
        engine.injector.started.store(false, Ordering::Release);
        if plan.terminator.is_some_and(Self::is_line_break) {
            return false;
        }
        if !engine.wait_for_capture(generation, crate::timing::injection().held_release_timeout) {
            return false;
        }
        let Some(focus) = engine.replacement_focus(generation) else {
            return false;
        };
        let control = focus.as_ref().and_then(|f| f.control.as_deref());
        if let Some(target) = crate::layout::desktop::replacement_target(control) {
            let crate::layout::desktop::ReplacementTarget::Native(target) = target else {
                return false;
            };
            // Native text edits do not press Space or replacement letters.
            // Pin this choice before switching layouts: if the control later
            // refuses the edit, it must never fall back to unprepared keycodes.
            *crate::types::lock_forgiving(&engine.injector.route) = InjectionRoute::Native(target);
            let buffered = engine.buffered();
            return plan.preserves_buffered_layout(
                &buffered,
                Self::current_layout(),
                target_layout,
            ) && engine.replacement_valid(generation);
        }
        if plan.verify.is_some() {
            return false;
        }
        let caps = crate::types::lock_forgiving(&engine.state).caps_lock;
        let observed_caps = engine.injector.locked_mods.load(Ordering::Acquire) & 2 != 0;
        let caps_match = if engine.injector.locks_known.load(Ordering::Acquire) {
            caps == observed_caps
        } else {
            !caps
        };
        if caps_match && super::wayland_input::available() {
            let Some(source) = Self::current_layout() else {
                return false;
            };
            let target = target_layout.unwrap_or(source);
            if !plan.preserves_buffered_layout(&engine.buffered(), Some(source), Some(target)) {
                return false;
            }
            *crate::types::lock_forgiving(&engine.injector.route) =
                InjectionRoute::Wayland { source, target };
            return engine.replacement_valid(generation);
        }
        let gaps = crate::timing::injection();
        let Some((_, replay)) = plan.retype.replay_keys(&plan.expected, plan.erase) else {
            return false;
        };
        let mut keys: Vec<_> = replay.iter().map(|(key, _)| *key).collect();
        keys.extend([Self::SHIFT_LEFT, Self::SHIFT_RIGHT, Self::BACKSPACE]);
        engine.wait_for_release(&keys, gaps.held_release_timeout);
        let terminators: Vec<_> = plan.terminator.into_iter().collect();
        engine.wait_for_release(&terminators, gaps.terminator_release_timeout);
        keys.extend(terminators);
        let Some(buffered) = engine.replay_snapshot(&keys, generation, gaps.held_release_timeout)
        else {
            return false;
        };
        // These keys already reached the app under the old layout. Switching
        // now and replaying their positions would silently change the suffix.
        let source = Self::current_layout();
        if !plan.preserves_buffered_layout(&buffered, source, target_layout) {
            return false;
        }
        *crate::types::lock_forgiving(&engine.injector.route) = InjectionRoute::Keycodes { source };
        engine.replacement_valid(generation)
    }
    fn inject(
        engine: &Engine<Self>,
        plan: Plan<Self>,
        generation: u64,
    ) -> Option<Injection<KeyCode>> {
        inject(engine, plan, generation)
    }
}
/// Every device ReCast listens on: keyboards, plus mice so that a click can
/// reset the in-progress word buffer (parity with the macOS / Windows
/// `ButtonPress` handler). Its own injector is skipped.
///
/// Enumeration only returns devices that evdev can open.
fn input_devices() -> impl Iterator<Item = (PathBuf, RawDevice)> {
    raw_stream::enumerate().filter(|(_, dev)| {
        dev.name() != Some("recast-injector")
            && (is_keyboard(dev)
                || dev
                    .supported_keys()
                    .is_some_and(|keys| keys.iter().any(Linux::is_mouse_button)))
    })
}

fn is_keyboard(dev: &RawDevice) -> bool {
    dev.supported_keys()
        .is_some_and(|k| k.contains(KeyCode::KEY_A))
}

#[cfg(test)]
#[test]
fn mouse_buttons_including_navigation_reset_the_typing_context() {
    for button in [
        KeyCode::BTN_LEFT,
        KeyCode::BTN_RIGHT,
        KeyCode::BTN_MIDDLE,
        KeyCode::BTN_SIDE,
        KeyCode::BTN_EXTRA,
        KeyCode::BTN_FORWARD,
        KeyCode::BTN_BACK,
        KeyCode::BTN_TASK,
    ] {
        assert!(Linux::is_mouse_button(button), "{button:?}");
        assert!(Linux::is_reset(button), "{button:?}");
    }
    for key in [KeyCode::BTN_SOUTH, KeyCode::KEY_LEFT, KeyCode::KEY_A] {
        assert!(!Linux::is_mouse_button(key), "{key:?}");
    }
}

/// Prepare the actual injector before replacing another copy or detaching.
/// Opening /dev/uinput alone does not guarantee that device setup will work.
pub fn preflight() -> Result<VirtualDevice, String> {
    let builder = VirtualDevice::builder().map_err(|e| {
        format!(
            "Cannot open /dev/uinput ({e}) — ReCast needs it to type corrections back.\n\
             Hint: load the module and give yourself access:\n\
             \x20 sudo modprobe uinput\n\
             \x20 echo 'KERNEL==\"uinput\", GROUP=\"input\", MODE=\"0660\"' \
             | sudo tee /etc/udev/rules.d/99-recast.rules\n\
             \x20 sudo udevadm control --reload-rules && sudo udevadm trigger"
        )
    })?;

    // Capture.
    if !input_devices().any(|(_, dev)| is_keyboard(&dev)) {
        return Err(
            "No readable keyboard — ReCast cannot see what you type.\n\
             Connect a keyboard and check that your user can read it.\n\
             To join the input group, run sudo usermod -aG input $USER, then log out and back in."
                .to_string(),
        );
    }

    let mut all_keys = AttributeSet::<KeyCode>::new();
    for code in 0u16..=249 {
        all_keys.insert(KeyCode::new(code));
    }
    builder
        .name("recast-injector")
        .with_keys(&all_keys)
        .map_err(|e| format!("Failed to configure injector device: {e}"))?
        .build()
        .map_err(|e| format!("Failed to build injector device: {e}"))
}

/// Full Linux startup. Owns everything that used to live in `main`'s Linux
/// `cfg` block: pick a foreground UI (control window or TUI) with the listener
/// on a background thread, or daemonize and run the listener headless. Keeping
/// it here means changes to the Linux launch path can't touch macOS or Windows.
pub fn start(
    en: Dict,
    he: Dict,
    control: Arc<AppControl>,
    with_gui: bool,
    with_window: bool,
    with_foreground: bool,
    injector: VirtualDevice,
) {
    // Under systemd (Type=simple), keep the PID the service manager tracks.
    // Fork before starting workers; otherwise their threads disappear and
    // their locks may remain held forever in the child.
    let under_systemd = std::env::var_os("INVOCATION_ID").is_some();
    if !with_window && !with_gui && !with_foreground && !under_systemd {
        crate::daemon::daemonize();
    }
    // The stop command targets the listener regardless of its interface.
    if let Err(e) = crate::daemon::write_pidfile() {
        eprintln!("Failed to write pidfile: {e}");
        if !with_window && !with_gui {
            std::process::exit(1);
        }
    }
    super::start_background_tasks(&control);
    if !with_gui || with_window {
        crate::personal::flush_on_stop();
    }

    if !with_window && !with_gui {
        run(en, he, control, injector);
    }
    let listener_control = Arc::clone(&control);
    thread::spawn(move || run(en, he, listener_control, injector));
    if with_window {
        if let Err(e) = crate::gui::run(control) {
            eprintln!("GUI error: {e}");
            std::process::exit(1);
        }
    } else if let Err(e) = crate::tui::run_tui(control) {
        eprintln!("TUI error: {e}");
        std::process::exit(1);
    }
}

fn run(en_dict: Dict, he_dict: Dict, control: Arc<AppControl>, injector: VirtualDevice) -> ! {
    // Discover optional compositor input while uinput settles, off capture.
    let _ = super::wayland_input::available();
    // Allow time for the OS/compositor to detect the new injection device.
    crate::timing::pause(crate::timing::injection().device_settle);
    let injector = Injector {
        device: Mutex::new(injector),
        started: AtomicBool::new(false),
        capturing: AtomicUsize::new(0),
        locked_mods: AtomicU32::new(0),
        locks_known: AtomicBool::new(false),
        route: Mutex::new(InjectionRoute::Keycodes { source: None }),
    };

    // Start accessibility discovery before the first correction without putting
    // a helper round trip on each captured key in compositor-aware sessions.
    let _ = crate::layout::desktop::focus();
    let engine = Engine::<Linux>::new(en_dict, he_dict, control, injector);
    let mut readers = HashMap::new();
    let active_keyboards = Arc::new(AtomicUsize::new(0));
    // Reopened devices get new identities, distinct from any retiring reader.
    let mut next_device = 0usize;
    loop {
        let paths = input_devices().map(|(path, _)| path).collect();
        refresh_readers(&mut readers, paths, |path_clone| {
            let device = next_device;
            next_device = next_device.wrapping_add(1);
            let engine = Arc::clone(&engine);
            let active_keyboards = Arc::clone(&active_keyboards);
            thread::spawn(move || {
                let mut dev = match RawDevice::open(&path_clone) {
                    Ok(d) => d,
                    Err(e) => {
                        eprintln!("Could not open {path_clone:?}: {e}");
                        eprintln!(
                            "Hint: Are you in the 'input' group? \
                         Run 'sudo usermod -aG input $USER' and log out/in."
                        );
                        return;
                    }
                };
                let mut held = match dev.get_key_state() {
                    Ok(keys) => keys.iter().collect(),
                    Err(error) => {
                        engine.forget_everything();
                        eprintln!("Could not read key state for {path_clone:?}: {error}");
                        return;
                    }
                };
                engine.input_device_added(device, &held);
                let _device_guard = InputDeviceGuard::new(&engine, device);
                if dev
                    .supported_leds()
                    .is_some_and(|leds| leds.contains(LedCode::LED_CAPSL))
                {
                    if let Ok(leds) = dev.get_led_state() {
                        let locks = if leds.contains(LedCode::LED_CAPSL) {
                            2
                        } else {
                            0
                        } | if leds.contains(LedCode::LED_NUML) {
                            16
                        } else {
                            0
                        };
                        let mask = 2 | if dev
                            .supported_leds()
                            .is_some_and(|set| set.contains(LedCode::LED_NUML))
                        {
                            16
                        } else {
                            0
                        };
                        // `try_update` is unavailable on older Rust toolchains.
                        #[allow(deprecated)]
                        let _ = engine.injector.locked_mods.fetch_update(
                            Ordering::AcqRel,
                            Ordering::Acquire,
                            |current| Some((current & !mask) | (locks & mask)),
                        );
                        engine.injector.locks_known.store(true, Ordering::Release);
                        engine.caps_lock_changed(leds.contains(LedCode::LED_CAPSL));
                    }
                }
                // Retry transient failures, but retire disconnected readers at once.
                const GIVE_UP_AFTER: u32 = 10;
                let mut failures = 0u32;
                let _keyboard =
                    is_keyboard(&dev).then(|| InputActivityGuard::new(&active_keyboards));
                let mut events = Vec::new();
                let mut capture_guard = None;

                loop {
                    match dev.fetch_events() {
                        Ok(ev) => {
                            failures = 0;
                            events.extend(ev);
                        }
                        Err(e) => {
                            if e.kind() == std::io::ErrorKind::Interrupted {
                                continue;
                            }
                            failures += 1;
                            eprintln!("Error reading {:?}: {}", path_clone, e);
                            if e.raw_os_error() == Some(nix::libc::ENODEV)
                                || failures >= GIVE_UP_AFTER
                            {
                                break;
                            }
                            thread::sleep(Duration::from_millis(500));
                            continue;
                        }
                    }

                    update_capture_guard(&engine.injector.capturing, &mut capture_guard, &events);
                    let Some(complete) = completed_capture_events(&events) else {
                        // Reopening drops the damaged stream and seeds physical state
                        // without interpreting synchronization events as typed text.
                        engine.forget_everything();
                        eprintln!("Dropped input events on {path_clone:?}; reopening reader");
                        break;
                    };
                    for event in events.drain(..complete) {
                        let timestamp = event.timestamp();
                        match event.destructure() {
                            EventSummary::Key(_, keycode, value) => {
                                capture_key_event(&mut held, keycode, value, |key, pressed| {
                                    if pressed && value == 2 {
                                        engine.key_repeat_at(device, key, timestamp);
                                    } else if pressed {
                                        engine.key_press_at(device, key, timestamp);
                                    } else {
                                        engine.key_release_at(device, key, timestamp);
                                    }
                                });
                            }
                            EventSummary::Led(
                                _,
                                led @ (LedCode::LED_CAPSL | LedCode::LED_NUML),
                                value,
                            ) => {
                                let mask = if led == LedCode::LED_CAPSL { 2 } else { 16 };
                                if value != 0 {
                                    engine.injector.locked_mods.fetch_or(mask, Ordering::AcqRel);
                                } else {
                                    engine
                                        .injector
                                        .locked_mods
                                        .fetch_and(!mask, Ordering::AcqRel);
                                }
                                if led == LedCode::LED_CAPSL {
                                    engine.injector.locks_known.store(true, Ordering::Release);
                                    engine.caps_lock_changed(value != 0);
                                }
                            }
                            _ => {}
                        }
                    }
                    // A split report can leave a press pending across reads.
                    update_capture_guard(&engine.injector.capturing, &mut capture_guard, &events);
                }
            })
        });
        engine.control.listener_ready.store(
            active_keyboards.load(Ordering::Acquire) != 0,
            Ordering::Relaxed,
        );
        // One-second discovery polling also retries permission races;
        // use a udev monitor if idle wakeups or reconnect latency matter.
        thread::sleep(Duration::from_secs(1));
    }
}

fn update_capture_guard<'a>(
    capturing: &'a AtomicUsize,
    guard: &mut Option<InputActivityGuard<'a>>,
    events: &[InputEvent],
) {
    if events.iter().any(|event| match event.destructure() {
        // Releases cannot add to the visible suffix or interrupt a replay.
        EventSummary::Key(_, _, value) => value != 0,
        EventSummary::Led(..)
        | EventSummary::Synchronization(_, SynchronizationCode::SYN_DROPPED, _) => true,
        _ => false,
    }) {
        guard.get_or_insert_with(|| InputActivityGuard::new(capturing));
    } else {
        *guard = None;
    }
}

/// Keep partial reports for the next read and discard any batch with an overrun.
fn completed_capture_events(events: &[InputEvent]) -> Option<usize> {
    let mut complete = 0;
    for (index, event) in events.iter().enumerate() {
        match event.destructure() {
            EventSummary::Synchronization(_, SynchronizationCode::SYN_REPORT, _) => {
                complete = index + 1;
            }
            EventSummary::Synchronization(_, SynchronizationCode::SYN_DROPPED, _) => return None,
            _ => {}
        }
    }
    Some(complete)
}

#[cfg(test)]
#[test]
fn captured_input_discards_overruns_and_keeps_partial_reports() {
    use evdev::EventType;
    let press = InputEvent::new(EventType::KEY.0, KeyCode::KEY_A.0, 1);
    let report = InputEvent::new(
        EventType::SYNCHRONIZATION.0,
        SynchronizationCode::SYN_REPORT.0,
        0,
    );
    let dropped = InputEvent::new(
        EventType::SYNCHRONIZATION.0,
        SynchronizationCode::SYN_DROPPED.0,
        0,
    );
    assert_eq!(completed_capture_events(&[press]), Some(0));
    assert_eq!(completed_capture_events(&[press, report, press]), Some(2));
    assert_eq!(
        completed_capture_events(&[press, report, press, report]),
        Some(4)
    );
    assert_eq!(completed_capture_events(&[press, report, dropped]), None);
    assert_eq!(completed_capture_events(&[dropped, press, report]), None);

    let capturing = AtomicUsize::new(0);
    let mut guard = None;
    let mut events = vec![press, report, press];
    update_capture_guard(&capturing, &mut guard, &events);
    events.drain(..completed_capture_events(&events).unwrap());
    update_capture_guard(&capturing, &mut guard, &events);
    assert_eq!(capturing.load(Ordering::Acquire), 1);
    events.push(report);
    update_capture_guard(&capturing, &mut guard, &events);
    assert_eq!(capturing.load(Ordering::Acquire), 1);
    events.drain(..completed_capture_events(&events).unwrap());
    update_capture_guard(&capturing, &mut guard, &events);
    assert_eq!(capturing.load(Ordering::Acquire), 0);

    let release = InputEvent::new(EventType::KEY.0, KeyCode::KEY_A.0, 0);
    update_capture_guard(&capturing, &mut guard, &[release]);
    assert_eq!(capturing.load(Ordering::Acquire), 0);
    update_capture_guard(&capturing, &mut guard, &[dropped]);
    assert_eq!(capturing.load(Ordering::Acquire), 1);
    drop(guard);
    assert_eq!(capturing.load(Ordering::Acquire), 0);
}

fn capture_key_event(
    held: &mut HashSet<KeyCode>,
    key: KeyCode,
    value: i32,
    dispatch: impl FnOnce(KeyCode, bool),
) {
    match value {
        // A repeat changes the application's text just like another press.
        // The reader distinguishes repeats from duplicate device reports;
        // modifier-gesture guards still observe the repeated press.
        1 | 2 => {
            held.insert(key);
            dispatch(key, true);
        }
        0 => {
            held.remove(&key);
            dispatch(key, false);
        }
        _ => {}
    }
}

#[cfg(test)]
#[test]
fn native_repeats_preserve_text_and_physical_key_state() {
    let mut held = HashSet::new();
    let mut events = Vec::new();
    let mut text = String::new();
    for key in [
        KeyCode::KEY_A,
        KeyCode::KEY_BACKSPACE,
        KeyCode::KEY_RIGHTSHIFT,
    ] {
        for value in [1, 2, 2, 0, -1, 3] {
            capture_key_event(&mut held, key, value, |key, pressed| {
                events.push((key, pressed));
                if pressed {
                    if key == KeyCode::KEY_BACKSPACE {
                        text.pop();
                    } else if let Some(c) = Linux::english_char_plain(key) {
                        text.push(c);
                    }
                }
            });
            assert_eq!(held.contains(&key), matches!(value, 1 | 2));
        }
        if key == KeyCode::KEY_A {
            assert_eq!(text, "aaa");
        } else {
            assert!(text.is_empty());
        }
    }
    assert_eq!(events.len(), 12);
    for group in events.as_chunks::<4>().0 {
        assert_eq!(
            group.iter().map(|(_, down)| *down).collect::<Vec<_>>(),
            [true, true, true, false]
        );
    }
    assert!(held.is_empty());
}

fn refresh_readers(
    readers: &mut HashMap<PathBuf, thread::JoinHandle<()>>,
    paths: Vec<PathBuf>,
    mut start: impl FnMut(PathBuf) -> thread::JoinHandle<()>,
) {
    let finished: Vec<_> = readers
        .iter()
        .filter(|(_, reader)| reader.is_finished())
        .map(|(path, _)| path.clone())
        .collect();
    for path in finished {
        if let Some(reader) = readers.remove(&path) {
            let _ = reader.join();
        }
    }
    for path in paths {
        readers.entry(path.clone()).or_insert_with(|| start(path));
    }
}

#[cfg(test)]
#[test]
fn readers_survive_hotplug_without_duplicates() {
    let path = PathBuf::from("event-test");
    let mut readers = HashMap::new();
    let active_keyboards = Arc::new(AtomicUsize::new(0));
    let (ready, started) = std::sync::mpsc::channel();
    refresh_readers(&mut readers, vec![path.clone()], |_| {
        let active_keyboards = Arc::clone(&active_keyboards);
        let ready = ready.clone();
        thread::spawn(move || {
            let _keyboard = InputActivityGuard::new(&active_keyboards);
            ready.send(()).unwrap();
            thread::park_timeout(Duration::from_secs(2));
        })
    });
    started.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(active_keyboards.load(Ordering::Acquire), 1);
    refresh_readers(&mut readers, vec![path.clone()], |_| {
        panic!("duplicate reader")
    });
    assert_eq!(readers.len(), 1);
    readers[&path].thread().unpark();
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while !readers[&path].is_finished() {
        assert!(std::time::Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    refresh_readers(&mut readers, vec![], |_| panic!("no device attached"));
    assert!(readers.is_empty());
    assert_eq!(active_keyboards.load(Ordering::Acquire), 0);
    refresh_readers(&mut readers, vec![path.clone()], |_| thread::spawn(|| {}));
    readers.remove(&path).unwrap().join().unwrap();
}

fn release_injected(held: &[u16], emit: &mut impl FnMut(&[evdev::InputEvent]) -> Option<()>) {
    use evdev::{EventType, InputEvent};
    let releases: Vec<_> = held
        .iter()
        .rev()
        .flat_map(|&key| {
            [
                InputEvent::new(EventType::KEY.0, key, 0),
                InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0),
            ]
        })
        .collect();
    if !releases.is_empty() {
        let _ = emit(&releases);
    }
}

fn emit_paced(
    evs: &[evdev::InputEvent],
    gap: Duration,
    mut valid: impl FnMut() -> bool,
    mut emit: impl FnMut(&[evdev::InputEvent]) -> Option<()>,
) -> Option<()> {
    use evdev::EventType;
    let mut held = Vec::new();
    let mut chunks = evs.chunks(crate::timing::EVENTS_PER_WRITE).peekable();
    while let Some(chunk) = chunks.next() {
        if !valid() {
            // A chunk may end inside a shifted character. On an interrupted
            // batch, emit only releases for keys this injector still owns.
            release_injected(&held, &mut emit);
            return None;
        }
        if emit(chunk).is_none() {
            // An I/O error may leave only part of this chunk delivered. Release
            // every key that could have gone down, including previous holds.
            for event in chunk {
                if event.event_type() == EventType::KEY
                    && event.value() != 0
                    && !held.contains(&event.code())
                {
                    held.push(event.code());
                }
            }
            release_injected(&held, &mut emit);
            return None;
        }
        // Process transitions in order: a key may be released and re-pressed
        // within one chunk, with its final release in the following chunk.
        for event in chunk {
            if event.event_type() == EventType::KEY {
                if event.value() == 0 {
                    held.retain(|&key| key != event.code());
                } else if !held.contains(&event.code()) {
                    held.push(event.code());
                }
            }
        }
        if chunks.peek().is_some() {
            crate::timing::pause(gap);
        }
    }
    Some(())
}

fn inject(
    engine: &Engine<Linux>,
    plan: Plan<Linux>,
    generation: u64,
) -> Option<Injection<KeyCode>> {
    let verified = matches!(
        &*crate::types::lock_forgiving(&engine.injector.route),
        InjectionRoute::Native(_)
    );
    let mut buffered_len = 0;
    for _ in 0..3 {
        let attempt = Plan {
            erase: plan.erase,
            retype: plan.retype.clone(),
            terminator: plan.terminator,
            expected: plan.expected.clone(),
            verify: plan.verify,
        };
        if let Some(buffered) = inject_once(engine, attempt, generation) {
            return Some(buffered);
        }
        if Linux::injection_started(&engine.injector) || !engine.replacement_valid(generation) {
            return None;
        }
        if !engine.wait_for_capture(generation, crate::timing::injection().held_release_timeout) {
            return None;
        }
        let buffered = engine.buffered();
        if buffered.len() <= buffered_len
            || (!verified
                && buffered.iter().any(|typed| {
                    !Linux::is_terminator(typed.key) || Linux::is_line_break(typed.key)
                }))
        {
            return None;
        }
        // Capture can advance before the first write. Native edits can retry
        // with an exact longer suffix, while keycode routes can only retry spaces.
        buffered_len = buffered.len();
        if !verified {
            let keys: Vec<_> = buffered.iter().map(|typed| typed.key).collect();
            engine.wait_for_release(&keys, crate::timing::injection().held_release_timeout);
        }
    }
    None
}

fn inject_once(
    engine: &Engine<Linux>,
    plan: Plan<Linux>,
    generation: u64,
) -> Option<Injection<KeyCode>> {
    use evdev::{EventType, InputEvent, KeyCode as KC, SynchronizationCode};
    let Plan {
        erase,
        retype,
        terminator,
        expected,
        verify,
    } = plan;
    if terminator.is_some_and(Linux::is_line_break) {
        return None;
    }
    // Native edits preserve literal text across layouts. Never fall back after a helper request could have edited.
    let route = crate::types::lock_forgiving(&engine.injector.route).clone();
    if let InjectionRoute::Wayland { source, target } = route {
        if verify.is_some()
            || !engine.replacement_valid(generation)
            || Linux::current_layout() != Some(target)
        {
            return None;
        }
        let buffered = engine.buffered();
        if source != target
            && buffered
                .iter()
                .any(|typed| !Linux::is_terminator(typed.key))
        {
            return None;
        }
        let suffix = engine::reading::<Linux>(&buffered, target);
        let (erase, tail) = super::replay_tail(&expected, erase, &retype.text)?;
        let text = format!(
            "{}{}{suffix}",
            tail,
            if terminator.is_some() { " " } else { "" }
        );
        let held = crate::types::lock_forgiving(&engine.state)
            .held_keys
            .iter()
            .map(|key| key.0)
            .collect();
        super::wayland_input::inject(
            erase + buffered.len(),
            &text,
            &held,
            engine.injector.locked_mods.load(Ordering::Acquire),
            || {
                engine.replacement_valid(generation)
                    && Linux::current_layout() == Some(target)
                    && engine.buffer_matches(generation, &buffered)
                    && !Linux::capture_pending(&engine.injector)
            },
            || engine.injector.started.store(true, Ordering::Release),
        )?;
        return Some(Injection::Queued(buffered));
    }
    if let InjectionRoute::Native(target) = route {
        let buffered = engine.buffered();
        let source = verify.or_else(Linux::current_layout)?;
        let suffix = engine::reading::<Linux>(&buffered, source);
        if !engine.replacement_valid(generation)
            || Linux::capture_pending(&engine.injector)
            || !engine.buffer_matches(generation, &buffered)
        {
            return None;
        }
        engine.injector.started.store(true, Ordering::Release);
        let response = crate::layout::desktop::request(serde_json::json!({
            "action": "replace_suffix", "focus": target,
            "expected": format!("{expected}{suffix}"),
            "text": format!("{}{}{suffix}", retype.text, if terminator.is_some() { " " } else { "" }),
        }))?;
        match response["status"].as_str()? {
            "applied" => {
                let start = response["start"]
                    .as_u64()
                    .and_then(|n| isize::try_from(n).ok());
                return Some(Injection::Verified(buffered, start));
            }
            "unsupported" => {
                engine.injector.started.store(false, Ordering::Release);
                // Preparation deliberately skipped physical release waits.
                return None;
            }
            "unchanged" => {
                engine.injector.started.store(false, Ordering::Release);
                return None;
            }
            _ => return None,
        }
    } else if verify.is_some() {
        return None;
    }
    let (erase, retype) = retype.replay_keys(&expected, erase)?;
    let syn = || {
        InputEvent::new(
            EventType::SYNCHRONIZATION.0,
            SynchronizationCode::SYN_REPORT.0,
            0,
        )
    };

    let gaps = crate::timing::injection();
    // Preparation ran before the layout switch. Recheck without waiting after
    // it: late typing must not stretch a layout-only transition into a long wait.
    let mut retyped_keys: Vec<_> = retype.iter().map(|(key, _)| *key).collect();
    retyped_keys.extend([KC::KEY_LEFTSHIFT, KC::KEY_RIGHTSHIFT, KC::KEY_BACKSPACE]);
    retyped_keys.extend(terminator);
    let buffered = engine.replay_snapshot(&retyped_keys, generation, Duration::ZERO)?;
    if !engine.replacement_valid(generation) {
        return None;
    }
    let caps_lock = crate::types::lock_forgiving(&engine.state).caps_lock;
    let active_layout = crate::layout::current_layout()?;
    let InjectionRoute::Keycodes { source } = route else {
        return None;
    };
    if source != Some(active_layout)
        && buffered
            .iter()
            .any(|typed| !Linux::is_terminator(typed.key))
    {
        return None;
    }
    if !crate::layout::prepare_injector(active_layout) {
        return None;
    }

    // Build the whole erase+retype sequence before emitting bounded writes.
    // Each key is press / SYN / release / SYN so the compositor sees distinct
    // keystroke frames. Revalidate focus and physical input between writes.
    let delete_count = erase + buffered.len();
    let total_keys = delete_count + retype.len() * 3 + 1 + buffered.len();
    let mut evs: Vec<InputEvent> = Vec::with_capacity(total_keys * 4);

    // A capital is Left Shift held around the letter — the only way to type one
    // through a device that speaks key positions.
    let mut push_char = |kc: KC, shift: bool| {
        let shift = injection_shift(kc, shift, caps_lock, Some(active_layout));
        if shift {
            evs.push(InputEvent::new(EventType::KEY.0, KC::KEY_LEFTSHIFT.0, 1));
            evs.push(syn());
        }
        evs.push(InputEvent::new(EventType::KEY.0, kc.0, 1));
        evs.push(syn());
        evs.push(InputEvent::new(EventType::KEY.0, kc.0, 0));
        evs.push(syn());
        if shift {
            evs.push(InputEvent::new(EventType::KEY.0, KC::KEY_LEFTSHIFT.0, 0));
            evs.push(syn());
        }
    };

    // 2. Erase the changed tail and any buffered keys.
    for _ in 0..delete_count {
        push_char(KC::KEY_BACKSPACE, false);
    }
    // 3. Type the replacement tail.
    for (key, shift) in retype {
        push_char(*key, *shift);
    }
    // 4. Restore the terminating Space when present.
    if let Some(terminator) = terminator {
        push_char(terminator, false);
    }
    // 5. Retype buffered keys.
    for t in &buffered {
        push_char(t.key, t.shift);
    }

    emit_paced(
        &evs,
        gaps.batch_gap,
        || {
            crate::layout::current_layout() == Some(active_layout)
                && engine.replay_valid(&retyped_keys, generation, &buffered)
        },
        |chunk| {
            engine.injector.started.store(true, Ordering::Release);
            engine.injector.device.lock().ok()?.emit(chunk).ok()
        },
    )?;

    Some(Injection::Queued(buffered))
}

fn desktop_selection(value: serde_json::Value) -> Option<engine::Selection> {
    let start = isize::try_from(value["start"].as_i64()?).ok()?;
    let length = isize::try_from(value["length"].as_i64()?).ok()?;
    let text = value["text"].as_str()?;
    (start >= 0
        && length > 0
        && text.len() <= engine::MAX_SELECTION_BYTES
        && text.chars().count() == length as usize)
        .then(|| engine::Selection {
            start,
            length,
            text: text.into(),
        })
}

#[cfg(test)]
mod injection_tests {
    use super::*;
    use evdev::{EventType, InputEvent};

    fn frame(events: &mut Vec<InputEvent>, key: KeyCode, down: bool) {
        events.push(InputEvent::new(EventType::KEY.0, key.0, i32::from(down)));
        events.push(InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0));
    }

    fn split_shifted_sequence() -> Vec<InputEvent> {
        let mut events = Vec::new();
        for _ in 0..5 {
            frame(&mut events, KeyCode::KEY_BACKSPACE, true);
            frame(&mut events, KeyCode::KEY_BACKSPACE, false);
        }
        for key in [KeyCode::KEY_A, KeyCode::KEY_B] {
            frame(&mut events, KeyCode::KEY_LEFTSHIFT, true);
            frame(&mut events, key, true);
            frame(&mut events, key, false);
            frame(&mut events, KeyCode::KEY_LEFTSHIFT, false);
        }
        frame(&mut events, KeyCode::KEY_C, true);
        frame(&mut events, KeyCode::KEY_C, false);
        events
    }

    #[test]
    fn cancellation_between_writes_releases_held_keys_without_typing_more() {
        let events = split_shifted_sequence();
        let writes = Mutex::new(Vec::new());
        let mut checks = 0;
        assert!(emit_paced(
            &events,
            Duration::ZERO,
            || {
                // Validation may acquire other locks; no emit lock may be held.
                assert!(writes.try_lock().is_ok());
                checks += 1;
                checks == 1
            },
            |chunk| {
                writes.lock().unwrap().push(chunk.to_vec());
                Some(())
            },
        )
        .is_none());
        let writes = writes.into_inner().unwrap();
        assert_eq!(checks, 2);
        assert_eq!(writes[0], events[..crate::timing::EVENTS_PER_WRITE]);
        // Shift went down, up, then down again within the first write. Both it
        // and the letter straddle the boundary and must be released on abort.
        let cleanup: Vec<_> = writes[1]
            .iter()
            .filter(|event| event.event_type() == EventType::KEY)
            .map(|event| (event.code(), event.value()))
            .collect();
        assert_eq!(
            cleanup,
            [(KeyCode::KEY_B.0, 0), (KeyCode::KEY_LEFTSHIFT.0, 0)]
        );
        assert_eq!(writes.len(), 2);
    }

    #[test]
    fn cancelled_batch_before_first_write_emits_nothing() {
        assert!(emit_paced(
            &split_shifted_sequence(),
            Duration::ZERO,
            || false,
            |_| panic!("cancelled replacement emitted input"),
        )
        .is_none());
    }

    #[test]
    fn failed_write_releases_every_key_that_may_have_gone_down() {
        let mut writes = Vec::new();
        assert!(emit_paced(
            &split_shifted_sequence(),
            Duration::ZERO,
            || true,
            |chunk| {
                writes.push(chunk.to_vec());
                (writes.len() > 1).then_some(())
            },
        )
        .is_none());
        assert_eq!(writes.len(), 2);
        let cleanup: Vec<_> = writes[1]
            .iter()
            .filter(|event| event.event_type() == EventType::KEY)
            .map(|event| {
                assert_eq!(event.value(), 0);
                event.code()
            })
            .collect();
        for key in [
            KeyCode::KEY_BACKSPACE,
            KeyCode::KEY_LEFTSHIFT,
            KeyCode::KEY_A,
            KeyCode::KEY_B,
        ] {
            assert!(cleanup.contains(&key.0));
        }
    }

    #[test]
    fn valid_batch_preserves_all_events_and_checks_each_write() {
        let events = split_shifted_sequence();
        let mut emitted = Vec::new();
        let mut checks = 0;
        assert!(emit_paced(
            &events,
            Duration::ZERO,
            || {
                checks += 1;
                true
            },
            |chunk| {
                emitted.extend_from_slice(chunk);
                Some(())
            },
        )
        .is_some());
        assert_eq!(events, emitted);
        assert_eq!(
            checks,
            events.len().div_ceil(crate::timing::EVENTS_PER_WRITE)
        );
    }
}
