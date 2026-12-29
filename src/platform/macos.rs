use super::engine::{self, Engine, Injection, Plan, Platform};
use super::textkeys;
use crate::dictionary::Dict;
use crate::types::{AppControl, Language};
use rdev::Key;
use std::collections::HashSet;
use std::os::raw::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};
type Typed = engine::Typed<Key>;

const T3_BUNDLE_ID: &str = "com.t3tools.t3code";

// AppKit uses different NSTextAlignment values on Intel and Apple Silicon.
const TEXT_CENTER: isize = if cfg!(target_arch = "aarch64") { 1 } else { 2 };

pub struct Mac;
impl Platform for Mac {
    const VERIFIED_REPLACEMENT: bool = true;
    const RECHECK_BUFFERED_EDITS: bool = true;
    type Key = Key;
    type Retype = String;
    type Injector = AtomicBool;
    type Focus = Focus;
    const PREVIEW_ALTERNATIVES: bool = true;
    fn show_preview(
        engine: Arc<Engine<Self>>,
        generation: u64,
        choices: engine::Preview,
        reuse_anchor: bool,
    ) {
        candidate_strip::show(engine, generation, choices, reuse_anchor);
    }
    fn show_feedback(focus: &Focus, feedback: engine::Feedback) {
        correction_tint::show(focus, feedback);
    }
    fn fade_feedback() {
        correction_tint::fade();
    }
    fn hide_preview() {
        candidate_strip::hide();
    }
    const REQUIRES_FOCUS: bool = true;
    const QUEUE_UNDO_DURING_REPLACEMENT: bool = true;
    const SHIFT_LEFT: Key = textkeys::SHIFT_LEFT;
    const SHIFT_RIGHT: Key = textkeys::SHIFT_RIGHT;
    const CTRL_LEFT: Key = textkeys::CTRL_LEFT;
    const CTRL_RIGHT: Key = textkeys::CTRL_RIGHT;
    const CAPS_LOCK: Key = textkeys::CAPS_LOCK;
    const BACKSPACE: Key = textkeys::BACKSPACE;
    fn is_terminator(key: Key) -> bool {
        textkeys::is_terminator(key)
    }
    fn is_line_break(key: Key) -> bool {
        key == Key::Return
    }
    fn is_reset(key: Key) -> bool {
        textkeys::is_reset(key)
    }
    fn is_modifier(key: Key) -> bool {
        textkeys::is_modifier(key)
    }
    fn english_char(key: Key, shift: bool) -> Option<char> {
        textkeys::english_char(key, shift)
    }
    fn english_char_plain(key: Key) -> Option<char> {
        textkeys::english_char_plain(key)
    }
    fn hebrew_char(key: Key) -> Option<char> {
        textkeys::hebrew_char(key)
    }
    fn retype_original(keys: &[Typed], lang: Language) -> String {
        engine::reading::<Self>(keys, lang)
    }
    fn retype_text(text: &str) -> Option<String> {
        textkeys::retype_text(text)
    }
    fn retype_len(text: &String) -> usize {
        textkeys::retype_len(text)
    }
    fn append_retype(text: &mut String, tail: String) {
        text.push_str(&tail);
    }
    fn buffer_after(text: &String, lang: Language) -> Vec<Typed> {
        textkeys::buffer_after(text, lang)
    }
    fn injecting_flag(injector: &AtomicBool) -> Option<&AtomicBool> {
        Some(injector)
    }
    fn injection_started(injector: &AtomicBool) -> bool {
        injector.load(Ordering::Relaxed)
    }
    fn prepare_injection(
        engine: &Engine<Self>,
        plan: &Plan<Self>,
        generation: u64,
        target_layout: Option<Language>,
    ) -> bool {
        // Physical keys must not straddle a layout switch. For same-layout
        // edits they can still reach the editor during accessibility queries.
        if target_layout.is_none() {
            return true;
        }
        if begin_injection(engine, generation, None).is_none() {
            return false;
        }
        plan.preserves_buffered_layout(&engine.buffered(), Self::current_layout(), target_layout)
    }
    fn injection_finished() {
        // Reserved before editing starts, so releasing input cannot fail to allocate.
        let mut input = crate::types::lock_forgiving(deferred_input());
        input.reserved = false;
        if let Some(marker) = &input.finish {
            unsafe { CGEventPost(KCG_HID_EVENT_TAP, marker.event) };
            // A marker can be lost during an app switch or Secure Input.
            // Start recovery only after the worker has finished every write.
            let ticket = input.input.ticket;
            dispatch::Queue::main().exec_after(Duration::from_millis(250), move || {
                let mut input = crate::types::lock_forgiving(deferred_input());
                if input.input.mark_overdue(ticket) && !secure_input_active() {
                    if let Some(marker) = &input.finish {
                        unsafe { CGEventPost(KCG_HID_EVENT_TAP, marker.event) };
                    }
                }
            });
        }
    }
    fn input_replay_pending(_: &AtomicBool) -> bool {
        let input = crate::types::lock_forgiving(deferred_input());
        input.input.active || input.replaying
    }
    fn capture_pending(injector: &AtomicBool) -> bool {
        Self::input_replay_pending(injector)
    }
    fn input_allowed() -> bool {
        use objc::{class, msg_send, sel, sel_impl};
        static SUPPORTED: AtomicBool = AtomicBool::new(false);
        let main: bool = unsafe { msg_send![class!(NSThread), isMainThread] };
        if main {
            SUPPORTED.store(mapping_supported(), Ordering::Release);
        }
        !secure_input_active() && SUPPORTED.load(Ordering::Acquire)
    }
    fn replacement_allowed() -> bool {
        !secure_input_active() && mapping_supported()
    }
    fn input_block_reason(_focus: Option<&Self::Focus>) -> &'static str {
        if secure_input_active() {
            "Secure Input — correction resumes when secure entry ends."
        } else {
            "Unsupported keyboard mapping — choose a compatible US/ABC and Hebrew keyboard. Correction waits for matching physical keys."
        }
    }
    fn is_own_focus(focus: &Focus) -> bool {
        let mut pid = 0;
        unsafe { AXUIElementGetPid(focus.0, &mut pid) == 0 && pid == std::process::id() as i32 }
    }
    fn focus() -> Option<Focus> {
        editor_focus(
            focused_target,
            || system_focus_attribute("AXFocusedApplication"),
            enable_editor_accessibility,
        )
    }
    fn focus_for_replacement(target: &Focus) -> Option<Focus> {
        // A direct hit needs no AXRole, ancestor walk or accessibility setup.
        // A browser can focus a new leaf inside the same editor. Resolve that
        // specific observation rather than querying again and losing a switch.
        let observed = system_focus_attribute("AXFocusedUIElement");
        recheck_editor(target, observed, |leaf| {
            let mut first = Some(leaf);
            editor_focus(
                || first.take().map_or_else(focused_target, resolve_target),
                || system_focus_attribute("AXFocusedApplication"),
                enable_editor_accessibility,
            )
        })
    }
    fn has_text_focus(focus: &Focus) -> bool {
        selected_range(focus).is_some()
    }
    fn app_id(focus: &Focus) -> Option<String> {
        use cocoa::base::{id, nil};
        use cocoa::foundation::NSAutoreleasePool;
        use objc::{class, msg_send, sel, sel_impl};
        unsafe {
            let mut pid = 0;
            if AXUIElementGetPid(focus.0, &mut pid) != 0 {
                return None;
            }
            let pool = NSAutoreleasePool::new(nil);
            let app: id = msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid];
            let bundle: id = if app == nil {
                nil
            } else {
                msg_send![app, bundleIdentifier]
            };
            let result = if bundle == nil {
                None
            } else {
                let text: *const std::os::raw::c_char = msg_send![bundle, UTF8String];
                if text.is_null() {
                    None
                } else {
                    std::ffi::CStr::from_ptr(text)
                        .to_str()
                        .ok()
                        .map(str::to_string)
                }
            };
            let _: () = msg_send![pool, drain];
            result
        }
    }
    fn selection(focus: &Focus) -> Option<engine::Selection> {
        selected_text(focus)
    }
    fn replace_selection(
        engine: &Engine<Self>,
        focus: &Focus,
        expected: &engine::Selection,
        text: &str,
        generation: u64,
    ) -> Option<engine::Selection> {
        replace_selected_text(engine, focus, expected, text, generation)
    }
    fn input_empty(_: &AtomicBool) -> bool {
        use core_foundation::{base::TCFType, string::CFString};
        use core_foundation_sys::{base::CFGetTypeID, string::*};
        let Some(focus) = focused_target() else {
            return false;
        };
        unsafe {
            AXUIElementSetMessagingTimeout(focus.0, 0.05);
            let attribute = CFString::new("AXValue");
            let mut value = std::ptr::null();
            if AXUIElementCopyAttributeValue(focus.0, attribute.as_concrete_TypeRef(), &mut value)
                != 0
                || value.is_null()
            {
                return false;
            }
            let empty =
                CFGetTypeID(value) == CFStringGetTypeID() && CFStringGetLength(value.cast()) == 0;
            CFRelease(value);
            empty
        }
    }
    fn inject(engine: &Engine<Self>, plan: Plan<Self>, generation: u64) -> Option<Injection<Key>> {
        correction_tint::begin_edit();
        inject(engine, plan, generation)
    }
}
// ─────────────────────────────────────────────────────────────────────────────
// CoreGraphics / CoreFoundation FFI for direct CGEventTap on the main run loop.
//
// We can't use rdev::listen on macOS: it calls CFRunLoopRun() on the calling
// thread and adds the tap source to CFRunLoopGetCurrent(). When invoked from a
// background thread (because the tray owns the main thread), the tap runs on a
// run loop the OS doesn't expect, and on recent macOS versions the process is
// terminated after ~2s.
//
// Instead we attach the tap source to CFRunLoopGetMain() and let tao's NSApp
// event loop drive it. The callback fires on the main thread alongside menu
// events. No CFRunLoopRun needed here.
// ─────────────────────────────────────────────────────────────────────────────

type CFMachPortRef = *mut c_void;
type CFRunLoopSourceRef = *mut c_void;
type CFRunLoopRef = *mut c_void;
type CFRunLoopMode = *const c_void;
type CGEventTapProxy = *mut c_void;
type CGEventRef = *mut c_void;
type CGEventSourceRef = *mut c_void;
type CFIndex = isize;

const KCG_HID_EVENT_TAP: u32 = 0;
const KCG_SESSION_EVENT_TAP: u32 = 1;
const KCG_HEAD_INSERT_EVENT_TAP: u32 = 0;
// Active taps use Accessibility authorization. Listen-only taps use Input
// Monitoring. Physical events are deferred briefly while a replacement lands.
const KCG_EVENT_TAP_OPTION_DEFAULT: u32 = 0;

const KCG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const KCG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const KCG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const KCG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
const KCG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const KCG_EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
const KCG_EVENT_KEY_DOWN: u32 = 10;
const KCG_EVENT_KEY_UP: u32 = 11;
/// Modifier keys — Shift, Ctrl, Caps Lock — are *not* delivered as key-down and
/// key-up on macOS. They arrive only as this event type, which is why it has to
/// be in the mask: without it the word buffer never learns that a shift was
/// held, and neither of the tap gestures (Right Shift to complete, Ctrl twice
/// to undo) can fire at all.
const KCG_EVENT_FLAGS_CHANGED: u32 = 12;
const KCG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
const KCG_EVENT_OTHER_MOUSE_UP: u32 = 26;
const KCG_EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;

/// Caps Lock's flag. Unlike the others it is a latch: the bit *is* the state,
/// rather than saying whether a key is being held.
const FLAG_ALPHA_SHIFT: u64 = 0x0001_0000;
const FLAG_SHIFT: u64 = 0x0002_0000;
const SHORTCUT_FLAGS: u64 = 0x009c_0000; // Ctrl, Option, Command, Fn

// Sent by the OS (not the user) when it forcibly disables our tap: either a
// callback ran too long (`ByTimeout`) or a security / user-input event tripped
// it (`ByUserInput`). A disabled tap delivers no further keystrokes, so the
// callback must re-enable the tap when it sees these types.
const KCG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const KCG_EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;

const EVENT_MASK: u64 = (1u64 << KCG_EVENT_LEFT_MOUSE_DOWN)
    | (1u64 << KCG_EVENT_LEFT_MOUSE_UP)
    | (1u64 << KCG_EVENT_RIGHT_MOUSE_DOWN)
    | (1u64 << KCG_EVENT_RIGHT_MOUSE_UP)
    | (1u64 << KCG_EVENT_LEFT_MOUSE_DRAGGED)
    | (1u64 << KCG_EVENT_RIGHT_MOUSE_DRAGGED)
    | (1u64 << KCG_EVENT_KEY_DOWN)
    | (1u64 << KCG_EVENT_KEY_UP)
    | (1u64 << KCG_EVENT_FLAGS_CHANGED)
    | (1u64 << KCG_EVENT_OTHER_MOUSE_DOWN)
    | (1u64 << KCG_EVENT_OTHER_MOUSE_UP)
    | (1u64 << KCG_EVENT_OTHER_MOUSE_DRAGGED);

const KCG_KEYBOARD_EVENT_KEYCODE: u32 = 9;
const EVENT_USER_DATA: u32 = 42;
const RECAST_EVENT: i64 = 0x5245_4341_5354;
const FINISH_EVENT: i64 = 0x5245_0000_0000_0000;
const FINISH_MASK: i64 = !0xffff_ffff;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: unsafe extern "C" fn(CGEventTapProxy, u32, CGEventRef, *mut c_void) -> CGEventRef,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventGetTimestamp(event: CGEventRef) -> u64;
    #[cfg(test)]
    fn CGEventGetType(event: CGEventRef) -> u32;
    fn CGEventCreateCopy(event: CGEventRef) -> CGEventRef;
    fn CGEventTapPostEvent(proxy: CGEventTapProxy, event: CGEventRef);
    /// Which modifiers are down *after* the event. A `flagsChanged` event says
    /// which key changed but not in which direction, so this is what turns it
    /// back into a press or a release.
    fn CGEventGetFlags(event: CGEventRef) -> u64;
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);

    // Text injection (see `text_events`). A keyboard event carrying a Unicode
    // string inserts the whole string at once, independent of the active
    // layout — the OS treats it as typed text rather than key positions.
    fn CGEventCreateKeyboardEvent(
        source: CGEventSourceRef,
        virtual_key: u16,
        key_down: bool,
    ) -> CGEventRef;
    fn CGEventKeyboardSetUnicodeString(
        event: CGEventRef,
        string_length: usize,
        unicode_string: *const u16,
    );
    #[cfg(test)]
    fn CGEventKeyboardGetUnicodeString(
        event: CGEventRef,
        max_length: usize,
        actual_length: *mut usize,
        text: *mut u16,
    );
    fn CGEventPost(tap: u32, event: CGEventRef);
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    /// Whether some application has turned on secure event input — what a
    /// password field does while it has focus. Returns a Carbon `Boolean`
    /// (an unsigned char), so it is taken as `u8` rather than `bool`: any
    /// non-zero value is true, and only 0 and 1 would be sound as a Rust bool.
    fn IsSecureEventInputEnabled() -> u8;
}

/// Whether a password field (or anything else asking for secure input) has
/// focus right now.
///
/// While it does, ReCast stops looking at the keyboard entirely: the buffer is
/// dropped, nothing is checked, nothing is corrected. macOS already withholds
/// the characters, but "we couldn't have read it anyway" is a weaker promise
/// than not being in the loop at all — and the
/// visible half matters too, since a correction firing inside a password field
/// would rewrite a password on the strength of a dictionary lookup.
///
/// Cheap enough to ask per keystroke: it reads a process-wide flag the window
/// server keeps, with no round trip.
fn secure_input_active() -> bool {
    unsafe { IsSecureEventInputEnabled() != 0 }
}

/// Read-only permission check for the explicitly started live log.
pub fn accessibility_granted() -> bool {
    unsafe { AXIsProcessTrusted() != 0 }
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFMachPortCreateRunLoopSource(
        allocator: *mut c_void,
        port: CFMachPortRef,
        order: CFIndex,
    ) -> CFRunLoopSourceRef;
    fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFRunLoopMode);
    fn CFRunLoopGetMain() -> CFRunLoopRef;
    fn CFRelease(cf: *const c_void);
    static kCFRunLoopCommonModes: CFRunLoopMode;
}

fn mapping_supported() -> bool {
    crate::layout::mapping_matches(|code, shift, language| {
        let key = key_from_code(code);
        match language {
            Language::English => {
                Mac::english_char(key, shift)
                    .map(|c| if shift { c.to_ascii_uppercase() } else { c })
            }
            // Shifted Hebrew letters are handled separately by capture; verify the base map.
            Language::Hebrew if !shift => Mac::hebrew_char(key),
            Language::Hebrew => None,
        }
    })
}

// macOS virtual keycodes → rdev::Key. Mirrors rdev's private mapping (we can't
// access it from outside the crate) so the existing keymap.rs lookups keep
// working unchanged.
fn key_from_code(code: u16) -> Key {
    match code {
        0 => Key::KeyA,
        1 => Key::KeyS,
        2 => Key::KeyD,
        3 => Key::KeyF,
        4 => Key::KeyH,
        5 => Key::KeyG,
        6 => Key::KeyZ,
        7 => Key::KeyX,
        8 => Key::KeyC,
        9 => Key::KeyV,
        11 => Key::KeyB,
        12 => Key::KeyQ,
        13 => Key::KeyW,
        14 => Key::KeyE,
        15 => Key::KeyR,
        16 => Key::KeyY,
        17 => Key::KeyT,
        18 => Key::Num1,
        19 => Key::Num2,
        20 => Key::Num3,
        21 => Key::Num4,
        22 => Key::Num6,
        23 => Key::Num5,
        24 => Key::Equal,
        25 => Key::Num9,
        26 => Key::Num7,
        27 => Key::Minus,
        28 => Key::Num8,
        29 => Key::Num0,
        30 => Key::RightBracket,
        31 => Key::KeyO,
        32 => Key::KeyU,
        33 => Key::LeftBracket,
        34 => Key::KeyI,
        35 => Key::KeyP,
        36 | 76 => Key::Return,
        37 => Key::KeyL,
        38 => Key::KeyJ,
        39 => Key::Quote,
        40 => Key::KeyK,
        41 => Key::SemiColon,
        42 => Key::BackSlash,
        43 => Key::Comma,
        44 => Key::Slash,
        45 => Key::KeyN,
        46 => Key::KeyM,
        47 => Key::Dot,
        48 => Key::Tab,
        49 => Key::Space,
        50 => Key::BackQuote,
        51 => Key::Backspace,
        53 => Key::Escape,
        54 => Key::MetaRight,
        55 => Key::MetaLeft,
        56 => Key::ShiftLeft,
        57 => Key::CapsLock,
        58 => Key::Alt,
        59 => Key::ControlLeft,
        60 => Key::ShiftRight,
        61 => Key::AltGr,
        62 => Key::ControlRight,
        63 => Key::Function,
        96 => Key::F5,
        97 => Key::F6,
        98 => Key::F7,
        99 => Key::F3,
        100 => Key::F8,
        101 => Key::F9,
        103 => Key::F11,
        109 => Key::F10,
        111 => Key::F12,
        114 => Key::Insert,
        115 => Key::Home,
        116 => Key::PageUp,
        117 => Key::Delete,
        118 => Key::F4,
        119 => Key::End,
        120 => Key::F2,
        121 => Key::PageDown,
        122 => Key::F1,
        123 => Key::LeftArrow,
        124 => Key::RightArrow,
        125 => Key::DownArrow,
        126 => Key::UpArrow,
        other => Key::Unknown(other as u32),
    }
}

static CTX: OnceLock<Arc<Engine<Mac>>> = OnceLock::new();

#[test]
fn navigation_keycodes_reset_text() {
    for code in [114, 115, 116, 117, 119, 121, 123, 124, 125, 126] {
        assert!(textkeys::is_reset(key_from_code(code)), "keycode {code}");
    }
}

#[test]
fn return_and_keypad_enter_share_submission_semantics() {
    for code in [36, 76] {
        let key = key_from_code(code);
        assert!(Mac::is_terminator(key), "keycode {code}");
        assert!(Mac::is_line_break(key), "keycode {code}");
        assert!(!preview_acceptance_key(key, 0), "keycode {code}");
    }
}

#[test]
fn modifier_keycodes_preserve_sides_and_native_flags() {
    for (code, key, flag) in [
        (56, Key::ShiftLeft, 0x0000_0002),
        (60, Key::ShiftRight, 0x0000_0004),
        (59, Key::ControlLeft, 0x0000_0001),
        (62, Key::ControlRight, 0x0000_2000),
        (58, Key::Alt, 0x0000_0020),
        (61, Key::AltGr, 0x0000_0040),
        (55, Key::MetaLeft, 0x0000_0008),
        (54, Key::MetaRight, 0x0000_0010),
    ] {
        assert_eq!(key_from_code(code), key, "keycode {code}");
        assert!(Mac::is_modifier(key), "keycode {code}");
        assert_eq!(device_flag(key), Some(flag), "keycode {code}");
    }
}

/// Raw handle to our tap, stored so the callback can re-enable it if the OS
/// disables it. `CFMachPortRef` is a thread-safe Core Foundation type.
struct TapPort(CFMachPortRef);
unsafe impl Send for TapPort {}
unsafe impl Sync for TapPort {}
static TAP_PORT: OnceLock<TapPort> = OnceLock::new();

struct DeferredEvent {
    kind: u32,
    event: CGEventRef,
}
impl DeferredEvent {
    unsafe fn capture(kind: u32, original: CGEventRef) -> Self {
        let mut event = CGEventCreateCopy(original);
        if event.is_null() {
            // Suppressed originals have no downstream writer.
            event = core_foundation_sys::base::CFRetain(original.cast()).cast_mut();
        }
        Self { kind, event }
    }
}
// Copies are owned here and read only on the main thread; workers only post markers.
unsafe impl Send for DeferredEvent {}
impl Drop for DeferredEvent {
    fn drop(&mut self) {
        unsafe { CFRelease(self.event.cast()) };
    }
}

struct DeferredInput<T> {
    ticket: u32,
    active: bool,
    overdue: bool,
    events: Vec<T>,
}
impl<T> Default for DeferredInput<T> {
    fn default() -> Self {
        Self {
            ticket: 0,
            active: false,
            overdue: false,
            events: Vec::new(),
        }
    }
}
impl<T> DeferredInput<T> {
    fn next_ticket(&self) -> u32 {
        self.ticket.wrapping_add(1).max(1)
    }
    fn begin(&mut self) -> u32 {
        self.ticket = self.next_ticket();
        self.active = true;
        self.overdue = false;
        self.ticket
    }
    fn mark_overdue(&mut self, ticket: u32) -> bool {
        if !self.active || self.ticket != ticket {
            return false;
        }
        self.overdue = true;
        true
    }
    fn finish(&mut self, ticket: u32) -> Option<Vec<T>> {
        if !self.active || ticket != self.ticket {
            return None;
        }
        self.active = false;
        self.overdue = false;
        Some(std::mem::take(&mut self.events))
    }
}
#[derive(Default)]
struct NativeDeferredInput {
    input: DeferredInput<DeferredEvent>,
    finish: Option<DeferredEvent>,
    // A posted finish marker can still be in flight after the worker ends.
    // Only the current replacement can reuse a reservation.
    reserved: bool,
    replaying: bool,
}
fn deferred_input() -> &'static Mutex<NativeDeferredInput> {
    static INPUT: OnceLock<Mutex<NativeDeferredInput>> = OnceLock::new();
    INPUT.get_or_init(|| Mutex::new(NativeDeferredInput::default()))
}

fn begin_injection(
    engine: &Engine<Mac>,
    generation: u64,
    expected: Option<&[Typed]>,
) -> Option<()> {
    // Layout changes and preview acceptance already reserved their marker.
    let reserved = crate::types::lock_forgiving(deferred_input()).reserved;
    if reserved {
        return engine.can_defer_input(generation, expected).then_some(());
    }
    // A slow AX focus reply must not block the event tap. Serialize just
    // the local cancellation check and the handoff with physical capture.
    if !engine.replacement_valid(generation) {
        return None;
    }
    dispatch::Queue::main().exec_sync(|| arm_deferred_input(engine, generation, expected, None))
}

/// Main thread only. Retain any acceptance event queued before the worker starts.
fn arm_deferred_input(
    engine: &Engine<Mac>,
    generation: u64,
    expected: Option<&[Typed]>,
    acceptance: Option<DeferredEvent>,
) -> Option<()> {
    if secure_input_active() {
        return None;
    }
    engine.reserve_input(generation, expected, || {
        let mut input = crate::types::lock_forgiving(deferred_input());
        let tag = FINISH_EVENT | i64::from(input.input.next_ticket());
        let event = keyboard_event_with_tag(0, false, false, tag)?;
        input.input.begin();
        input.input.events.extend(acceptance);
        input.reserved = true;
        input.finish = Some(DeferredEvent { kind: 0, event });
        Some(())
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplayContext {
    Gestures,
    Typing,
    Unknown,
}

fn replay_context(events: impl Iterator<Item = (u32, Key, u64)>) -> ReplayContext {
    let mut held = HashSet::new();
    let mut typing = false;
    let mut non_shift_modifier = false;
    for (kind, key, flags) in events {
        match kind {
            KCG_EVENT_FLAGS_CHANGED if Mac::is_modifier(key) => {
                non_shift_modifier |= key != Key::ShiftLeft && key != Key::ShiftRight;
                if let Some(bit) = device_flag(key) {
                    if flags & bit != 0 {
                        held.insert(key);
                    } else {
                        held.remove(&key);
                    }
                }
            }
            KCG_EVENT_KEY_UP => {}
            KCG_EVENT_KEY_DOWN
                if key == Key::Space && flags & (SHORTCUT_FLAGS | FLAG_ALPHA_SHIFT) == 0 => {}
            // After release, the engine can apply an ordinary deletion to
            // the verified word or suffix just like a live Backspace.
            KCG_EVENT_KEY_DOWN
                if key == Key::Backspace && flags & (SHORTCUT_FLAGS | FLAG_SHIFT) == 0 =>
            {
                typing = true;
            }
            KCG_EVENT_KEY_DOWN
                if flags & SHORTCUT_FLAGS == 0
                    && (Mac::english_char_plain(key).is_some()
                        || Mac::hebrew_char(key).is_some()) =>
            {
                typing = true;
            }
            _ => return ReplayContext::Unknown,
        }
    }
    if typing && !non_shift_modifier {
        ReplayContext::Typing
    } else if !typing && held.is_empty() {
        ReplayContext::Gestures
    } else {
        ReplayContext::Unknown
    }
}

fn replay_capture_start(
    events: impl ExactSizeIterator<Item = (u32, Key, u64)> + DoubleEndedIterator + Clone,
) -> Option<usize> {
    if replay_context(events.clone()) != ReplayContext::Unknown {
        return Some(0);
    }
    // An edit or submission can leave a later, independent word in the same batch.
    let boundary = events.clone().rposition(|(kind, key, flags)| match kind {
        KCG_EVENT_LEFT_MOUSE_UP | KCG_EVENT_RIGHT_MOUSE_UP | KCG_EVENT_OTHER_MOUSE_UP => true,
        KCG_EVENT_KEY_DOWN => Mac::is_line_break(key) && flags & SHORTCUT_FLAGS == 0,
        _ => false,
    })?;
    (replay_context(events.skip(boundary + 1)) != ReplayContext::Unknown).then_some(boundary)
}

unsafe fn replay_deferred(
    ctx: &Arc<Engine<Mac>>,
    proxy: CGEventTapProxy,
    events: Vec<DeferredEvent>,
) {
    let capture_start = replay_capture_start(events.iter().map(|event| {
        let key = key_from_code(
            CGEventGetIntegerValueField(event.event, KCG_KEYBOARD_EVENT_KEYCODE) as u16,
        );
        (event.kind, key, CGEventGetFlags(event.event))
    }));
    if capture_start != Some(0) {
        ctx.forget_everything();
    }
    for (index, event) in events.into_iter().enumerate() {
        if capture_start.is_some_and(|start| index >= start) {
            if capture_start == Some(index)
                && matches!(
                    event.kind,
                    KCG_EVENT_LEFT_MOUSE_UP | KCG_EVENT_RIGHT_MOUSE_UP | KCG_EVENT_OTHER_MOUSE_UP
                )
            {
                correction_tint::hide();
                ctx.mouse_click();
            }
            capture_event(ctx, event.kind, event.event);
        } else {
            let key = key_from_code(CGEventGetIntegerValueField(
                event.event,
                KCG_KEYBOARD_EVENT_KEYCODE,
            ) as u16);
            let mut state = crate::types::lock_forgiving(&ctx.state);
            match event.kind {
                KCG_EVENT_KEY_DOWN => {
                    state.held_keys.insert(key);
                }
                KCG_EVENT_KEY_UP => {
                    state.held_keys.remove(&key);
                }
                KCG_EVENT_FLAGS_CHANGED if key == Key::CapsLock => {
                    state.caps_lock = CGEventGetFlags(event.event) & FLAG_ALPHA_SHIFT != 0;
                    crate::layout::invalidate();
                }
                KCG_EVENT_FLAGS_CHANGED if key == Key::Function => crate::layout::invalidate(),
                KCG_EVENT_FLAGS_CHANGED => {
                    if let Some(bit) = device_flag(key) {
                        if CGEventGetFlags(event.event) & bit != 0 {
                            state.held_keys.insert(key);
                        } else {
                            state.held_keys.remove(&key);
                        }
                        crate::layout::invalidate();
                    }
                }
                _ => {}
            }
            state.completion_down = None;
            state.action_down = None;
        }
        // Posts downstream before the next physical event; copies keep flags and releases.
        CGEventTapPostEvent(proxy, event.event);
    }
}

unsafe extern "C" fn tap_callback(
    proxy: CGEventTapProxy,
    event_type: u32,
    cg_event: CGEventRef,
    _user_info: *mut c_void,
) -> CGEventRef {
    // The OS disables the tap on a callback timeout or certain input events.
    // Once disabled it delivers nothing further, so re-enable it immediately —
    // otherwise the app silently stops seeing the keyboard while the tray keeps
    // running. Handled before anything else, independent of CTX / injecting.
    if event_type == KCG_EVENT_TAP_DISABLED_BY_TIMEOUT
        || event_type == KCG_EVENT_TAP_DISABLED_BY_USER_INPUT
    {
        if let Some(port) = TAP_PORT.get() {
            CGEventTapEnable(port.0, true);
        }
        if let Some(ctx) = CTX.get() {
            ctx.forget_everything();
            {
                // Releases can pass while the tap is disabled. The next
                // ordinary key event will resynchronize physical modifiers.
                let mut state = crate::types::lock_forgiving(&ctx.state);
                state.held_keys.clear();
                state.layout_hotkey = false;
            }
            crate::layout::invalidate();
            if !crate::types::lock_forgiving(&ctx.state).is_replacing {
                // A finish posted while the tap was disabled may have been missed.
                Mac::injection_finished();
            }
        }
        return cg_event;
    }

    let ctx = match CTX.get() {
        Some(c) => c,
        None => return cg_event,
    };

    let marker = CGEventGetIntegerValueField(cg_event, EVENT_USER_DATA);
    let finish = marker & FINISH_MASK == FINISH_EVENT;
    if marker == RECAST_EVENT {
        return cg_event;
    }

    // Neither capture nor replay input into secure entry. The first ordinary
    // event after secure entry can release an overdue batch.
    if secure_input_active() {
        ctx.forget_everything();
        return if finish {
            std::ptr::null_mut()
        } else {
            cg_event
        };
    }

    let pending = {
        let mut input = crate::types::lock_forgiving(deferred_input());
        if finish || input.input.overdue {
            let ticket = if finish {
                marker as u32
            } else {
                input.input.ticket
            };
            let events = input.input.finish(ticket);
            if events.is_some() {
                input.finish.take();
                input.reserved = false;
                input.replaying = true;
            }
            events
        } else if input.input.active {
            input
                .input
                .events
                .push(DeferredEvent::capture(event_type, cg_event));
            return std::ptr::null_mut();
        } else {
            None
        }
    };
    if let Some(events) = pending {
        replay_deferred(ctx, proxy, events);
        crate::types::lock_forgiving(deferred_input()).replaying = false;
        ctx.resume_after_replacement();
    }
    // Even stale markers must never reach the application as keyboard input.
    if finish {
        return std::ptr::null_mut();
    }

    if event_type == KCG_EVENT_KEY_DOWN && ctx.has_ready_preview() {
        let key =
            key_from_code(CGEventGetIntegerValueField(cg_event, KCG_KEYBOARD_EVENT_KEYCODE) as u16);
        let flags = CGEventGetFlags(cg_event);
        if preview_acceptance_key(key, flags) {
            // Resynchronize before accepting, as we do for a live key. A
            // missed modifier transition invalidates the preview.
            if !sync_key_flags(ctx, key, flags) {
                return cg_event;
            }
            if let Some(generation) = ctx.commit_preview() {
                // Keep the accepting character out of the replacement. A
                // completion can now append at the caret even on Space.
                let first = DeferredEvent::capture(event_type, cg_event);
                if arm_deferred_input(ctx, generation, None, Some(first)).is_some() {
                    return std::ptr::null_mut();
                }
                ctx.forget_everything();
            }
        }
    }
    capture_event(ctx, event_type, cg_event);
    cg_event
}

fn preview_acceptance_key(key: Key, flags: u64) -> bool {
    key != Key::Return
        && !(key == Key::Space && flags & FLAG_SHIFT != 0)
        && flags & SHORTCUT_FLAGS == 0
        && (Mac::is_terminator(key)
            || Mac::english_char_plain(key).is_some()
            || Mac::hebrew_char(key).is_some())
}

fn sync_key_flags(ctx: &Engine<Mac>, key: Key, flags: u64) -> bool {
    ctx.caps_lock_changed(flags & FLAG_ALPHA_SHIFT != 0);
    if Mac::is_modifier(key) {
        return true;
    }
    // Other software can post aggregate flags without identifying a side.
    // Keep tracked holds but discard text that cannot be interpreted safely.
    let Some(modifiers) = modifier_snapshot(flags) else {
        ctx.forget_everything();
        return false;
    };
    ctx.sync_modifiers(modifiers);
    true
}

unsafe fn capture_event(ctx: &Arc<Engine<Mac>>, event_type: u32, cg_event: CGEventRef) {
    let timestamp = SystemTime::UNIX_EPOCH + Duration::from_nanos(CGEventGetTimestamp(cg_event));
    match event_type {
        KCG_EVENT_KEY_DOWN => {
            let flags = CGEventGetFlags(cg_event);
            let code = CGEventGetIntegerValueField(cg_event, KCG_KEYBOARD_EVENT_KEYCODE) as u16;
            let key = key_from_code(code);
            if Mac::is_reset(key) || matches!(key, Key::Backspace | Key::Return) {
                correction_tint::hide();
            }
            if !sync_key_flags(ctx, key, flags) {
                return;
            }
            ctx.key_event(key, true, timestamp);
        }
        KCG_EVENT_KEY_UP => {
            let code = CGEventGetIntegerValueField(cg_event, KCG_KEYBOARD_EVENT_KEYCODE) as u16;
            ctx.key_event(key_from_code(code), false, timestamp);
        }
        KCG_EVENT_FLAGS_CHANGED => {
            let code = CGEventGetIntegerValueField(cg_event, KCG_KEYBOARD_EVENT_KEYCODE) as u16;
            handle_flags_changed(
                ctx,
                key_from_code(code),
                CGEventGetFlags(cg_event),
                timestamp,
            );
        }
        KCG_EVENT_LEFT_MOUSE_DOWN
        | KCG_EVENT_RIGHT_MOUSE_DOWN
        | KCG_EVENT_OTHER_MOUSE_DOWN
        | KCG_EVENT_LEFT_MOUSE_DRAGGED
        | KCG_EVENT_RIGHT_MOUSE_DRAGGED
        | KCG_EVENT_OTHER_MOUSE_DRAGGED => {
            correction_tint::hide();
            ctx.mouse_click();
        }
        _ => {}
    }
}

/// A modifier changed state. macOS never delivers these as key-down / key-up
/// (see [`KCG_EVENT_FLAGS_CHANGED`]), and the event says which key changed but
/// not in which direction — the flags say which modifiers are down afterwards,
/// so the direction is read back off them.
///
/// The documented `kCGEventFlagMask*` constants say "a shift is down" without
/// saying which one, so the *device-dependent* bits are what distinguish left
/// from right — and this whole feature is built on telling them apart.
fn handle_flags_changed(ctx: &Arc<Engine<Mac>>, key: Key, flags: u64, timestamp: SystemTime) {
    if key == Key::Function {
        // Globe/Fn can switch input sources or open the Character Viewer.
        ctx.forget_everything();
        crate::layout::invalidate();
        return;
    }
    if key == Key::CapsLock {
        // A latch rather than a held key: the flag is the state itself.
        ctx.caps_lock_changed(flags & FLAG_ALPHA_SHIFT != 0);
        crate::layout::invalidate();
        return;
    }
    let Some(bit) = device_flag(key) else {
        return;
    };
    ctx.key_event(key, flags & bit != 0, timestamp);
}

/// The device-dependent flag bit for one side of a modifier pair, for the
/// modifiers this program cares about.
fn device_flag(key: Key) -> Option<u64> {
    Some(match key {
        Key::ControlLeft => 0x0000_0001,
        Key::ShiftLeft => 0x0000_0002,
        Key::ShiftRight => 0x0000_0004,
        Key::ControlRight => 0x0000_2000,
        Key::Alt => 0x0000_0020,
        Key::AltGr => 0x0000_0040,
        Key::MetaLeft => 0x0000_0008,
        Key::MetaRight => 0x0000_0010,
        _ => return None,
    })
}

/// Ordinary key events carry modifier state even after capture missed a release.
/// Aggregate-only synthetic flags cannot identify which physical side is held.
fn modifier_snapshot(flags: u64) -> Option<[(Key, bool); 8]> {
    let pairs = [
        (Key::ShiftLeft, Key::ShiftRight, FLAG_SHIFT),
        (Key::ControlLeft, Key::ControlRight, 0x0004_0000),
        (Key::Alt, Key::AltGr, 0x0008_0000),
        (Key::MetaLeft, Key::MetaRight, 0x0010_0000),
    ];
    let mut snapshot = [(Key::ShiftLeft, false); 8];
    for (index, (left, right, aggregate)) in pairs.into_iter().enumerate() {
        let left_down = flags & device_flag(left)? != 0;
        let right_down = flags & device_flag(right)? != 0;
        if flags & aggregate != 0 && !left_down && !right_down {
            return None;
        }
        snapshot[index * 2] = (left, left_down);
        snapshot[index * 2 + 1] = (right, right_down);
    }
    Some(snapshot)
}

pub struct EventTapHandle {
    tap: CFMachPortRef,
    source: CFRunLoopSourceRef,
}

// CFMachPort / CFRunLoopSource are thread-safe Core Foundation types — fine to
// hold the raw pointer across threads.
unsafe impl Send for EventTapHandle {}
unsafe impl Sync for EventTapHandle {}

impl Drop for EventTapHandle {
    fn drop(&mut self) {
        unsafe {
            CGEventTapEnable(self.tap, false);
            CFRelease(self.source as _);
            CFRelease(self.tap as _);
        }
    }
}

/// Full macOS startup. Owns everything that used to live in `main`'s macOS
/// `cfg` block: install the keyboard event tap on the main run loop, then hand
/// the main thread to the menubar tray. Keeping it here means changes to the
/// macOS launch path can't touch the Linux or Windows paths.
pub fn start(en: Dict, he: Dict, control: Arc<AppControl>, with_gui: bool) {
    // The event tap must live on the main run loop (see `setup_event_tap`), so
    // a main-thread TUI can't coexist with it — the tray is the UI here.
    if with_gui {
        eprintln!("--gui is not supported on macOS; running with the menubar tray instead.");
    }
    // Bind the tap to a named local so it stays alive for the whole session;
    // dropping it would disable and release the tap.
    let Some(_tap) = setup_event_tap(en, he, Arc::clone(&control)) else {
        crate::notify::dialog("ReCast could not start", "Keyboard capture could not start. If you just granted Accessibility access, quit and reopen ReCast. If an older ReCast entry is already enabled, remove that entry and add this copy again in Privacy & Security → Accessibility.", &["Quit"]);
        std::process::exit(1);
    };
    if let Err(error) = crate::daemon::write_pidfile() {
        eprintln!("Failed to write pidfile: {error}");
    }
    super::start_background_tasks(&control);
    crate::personal::flush_on_stop();
    crate::platform::tray::run(control);
    candidate_strip::shutdown();
    correction_tint::hide();
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SetupAction {
    Start,
    Check,
    Accessibility,
    Keyboards,
    Reveal,
    Quit,
}

impl SetupAction {
    fn label(self) -> &'static str {
        match self {
            Self::Start => "Start ReCast",
            Self::Check => "Check again",
            Self::Accessibility => "Open Accessibility",
            Self::Keyboards => "Open Keyboard Settings",
            Self::Reveal => "Show ReCast in Finder",
            Self::Quit => "Quit",
        }
    }

    fn settings_url(self, modern: bool) -> Option<&'static str> {
        match (self, modern) {
            (Self::Accessibility, true) => Some("x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Accessibility"),
            (Self::Accessibility, false) => Some("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"),
            (Self::Keyboards, true) => Some("x-apple.systempreferences:com.apple.Keyboard-Settings.extension?inputSources"),
            (Self::Keyboards, false) => Some("x-apple.systempreferences:com.apple.preference.keyboard?InputSources"),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SetupStep {
    Accessibility,
    Keyboards,
    Ready,
}

impl SetupStep {
    fn current(accessibility: bool, english: bool, hebrew: bool) -> Self {
        if !accessibility {
            Self::Accessibility
        } else if !english || !hebrew {
            Self::Keyboards
        } else {
            Self::Ready
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Accessibility => "Set up ReCast: Accessibility",
            Self::Keyboards => "Set up ReCast: Keyboards",
            Self::Ready => "ReCast is ready",
        }
    }

    fn actions(self, can_reveal: bool) -> Vec<SetupAction> {
        match self {
            Self::Accessibility => {
                let mut actions = vec![SetupAction::Accessibility, SetupAction::Check];
                if can_reveal {
                    actions.push(SetupAction::Reveal);
                }
                actions.push(SetupAction::Quit);
                actions
            }
            Self::Keyboards => vec![
                SetupAction::Keyboards,
                SetupAction::Check,
                SetupAction::Quit,
            ],
            Self::Ready => vec![SetupAction::Start, SetupAction::Quit],
        }
    }
}

fn application_bundle(executable: &std::path::Path) -> Option<&std::path::Path> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app")
        .then_some(bundle)
}

fn request_accessibility() -> bool {
    use core_foundation::{
        base::TCFType, boolean::CFBoolean, dictionary::CFDictionary, string::CFString,
    };
    let options = CFDictionary::from_CFType_pairs(&[(
        unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) },
        CFBoolean::true_value(),
    )]);
    unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) != 0 }
}

pub(crate) fn open_setup_settings() -> Result<(), String> {
    let action = if accessibility_granted() {
        SetupAction::Keyboards
    } else {
        SetupAction::Accessibility
    };
    let modern = std::path::Path::new("/System/Applications/System Settings.app").exists();
    let status = std::process::Command::new("open")
        .arg(action.settings_url(modern).unwrap())
        .status()
        .map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err("Open System Settings > Privacy & Security > Accessibility or Keyboard > Input Sources.".into())
    }
}

/// Native setup stays available while the user switches to System Settings.
pub fn setup_guidance() -> bool {
    use crate::notify::DialogDestination;
    let marker = crate::complete::user_path("setup-complete");
    let mut first = marker.as_ref().is_none_or(|p| !p.exists());
    let executable = std::env::current_exe().ok();
    let bundle = executable.as_deref().and_then(application_bundle);
    let permission_target = bundle.or(executable.as_deref());
    let modern = std::path::Path::new("/System/Applications/System Settings.app").exists();
    let mut destination = None;
    loop {
        let accessibility = unsafe { AXIsProcessTrusted() != 0 };
        let (english, hebrew) = crate::layout::enabled_languages();
        // The active session tap and event posting both use Accessibility.
        let step = SetupStep::current(accessibility, english, hebrew);
        if step == SetupStep::Ready && !first {
            return true;
        }
        let instruction = match step {
            SetupStep::Accessibility => "Step 1 of 2: Enable ReCast in Privacy & Security → Accessibility. Return here and choose Check again. If macOS asks, quit and reopen ReCast.",
            SetupStep::Keyboards => match (english, hebrew) {
                (false, false) => "Step 2 of 2: Open Keyboard → Text Input → Edit and add English and Hebrew. Return here and choose Check again.",
                (false, true) => "Step 2 of 2: Open Keyboard → Text Input → Edit and add English. Return here and choose Check again.",
                _ => "Step 2 of 2: Open Keyboard → Text Input → Edit and add Hebrew. Return here and choose Check again.",
            },
            SetupStep::Ready => "Start ReCast to try correction, undo, and completion in a local practice field. Close practice to skip; reopen it from Help anytime.",
        };
        let state = |ok| if ok { "Ready" } else { "Needed" };
        let mut body = format!(
            "ReCast corrects typing locally on this Mac.\n\nAccessibility: {}\nEnglish keyboard: {}\nHebrew keyboard: {}\n\n{}",
            state(accessibility), state(english), state(hebrew), instruction
        );
        if step == SetupStep::Accessibility {
            if let Some(path) = permission_target {
                body.push_str(&format!(
                    "\n\nIf it is missing, click +, press Cmd+Shift+G, and add this copy:\n{}",
                    path.display()
                ));
            }
            if bundle.is_none() {
                body.push_str("\n\nA terminal launch may appear under the terminal's name. To grant access to ReCast.app, install the app bundle and open it from Finder.");
            }
        }
        let actions = step.actions(permission_target.is_some());
        let buttons: Vec<&str> = actions.iter().map(|action| action.label()).collect();
        let choice = crate::notify::dialog_with_destination(
            step.title(),
            &body,
            &buttons,
            destination.take(),
        );
        let action = actions.get(choice).copied().unwrap_or(SetupAction::Quit);
        match action {
            SetupAction::Start => {
                if let Some(path) = &marker {
                    let _ = crate::settings::write_atomic(path, "Setup completed\n");
                }
                return true;
            }
            SetupAction::Check => {
                first = true;
            }
            SetupAction::Accessibility => {
                request_accessibility();
                destination = action.settings_url(modern).map(DialogDestination::Settings);
            }
            SetupAction::Keyboards => {
                destination = action.settings_url(modern).map(DialogDestination::Settings);
            }
            SetupAction::Reveal => {
                if let Some(path) = permission_target {
                    destination = Some(DialogDestination::Reveal(path));
                } else {
                    crate::notify::dialog(
                        "Cannot locate ReCast",
                        "Quit and reopen ReCast from Finder, then try again.",
                        &["OK"],
                    );
                }
            }
            SetupAction::Quit => match crate::daemon::stop_launch_agent(std::process::id()) {
                Ok(_) => return false,
                Err(error) => {
                    crate::notify::dialog("Could not quit ReCast", &error.to_string(), &["OK"]);
                }
            },
        }
    }
}

/// Register a system-wide keyboard tap with the main run loop. Must be called
/// from the main thread before tao's `EventLoop::run` takes it over. The tap
/// callback fires from inside NSApp's event loop, so no separate thread is
/// needed for keyboard capture (and the OS doesn't kill us for running a tap
/// on the "wrong" run loop).
pub fn setup_event_tap(
    en_dict: Dict,
    he_dict: Dict,
    control: Arc<AppControl>,
) -> Option<EventTapHandle> {
    // Capture, focus checks, and injection all require Accessibility.
    if !request_accessibility() {
        eprintln!(
            "ReCast needs Accessibility access to correct words. Enable ReCast in \
             System Settings > Privacy & Security > Accessibility, then relaunch."
        );
        return None;
    }

    // Silent on the way up, like Linux and Windows: the banner has already
    // greeted a terminal launch, and under the LaunchAgent this would only
    // ever land in the LaunchAgent log.
    let ctx = Engine::<Mac>::new(en_dict, he_dict, control, AtomicBool::new(false));

    if CTX.set(ctx).is_err() {
        eprintln!("setup_event_tap called more than once");
        return None;
    }

    unsafe {
        let tap = CGEventTapCreate(
            KCG_SESSION_EVENT_TAP,
            KCG_HEAD_INSERT_EVENT_TAP,
            KCG_EVENT_TAP_OPTION_DEFAULT,
            EVENT_MASK,
            tap_callback,
            std::ptr::null_mut(),
        );
        if tap.is_null() {
            eprintln!(
                "Could not create event tap. Quit and reopen ReCast after granting \
                 Accessibility access. If an older entry is enabled, remove it and \
                 add this copy again in System Settings > Privacy & Security > Accessibility."
            );
            return None;
        }
        let source = CFMachPortCreateRunLoopSource(std::ptr::null_mut(), tap, 0);
        if source.is_null() {
            CFRelease(tap as _);
            eprintln!(
                "Could not attach ReCast's keyboard capture to the run loop. Relaunch ReCast."
            );
            return None;
        }
        // Remember the tap so the callback can re-enable it if macOS disables
        // it later. Set before the tap can fire (it's enabled just below).
        let _ = TAP_PORT.set(TapPort(tap));
        CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);
        CTX.get()
            .unwrap()
            .control
            .listener_ready
            .store(true, Ordering::Relaxed);
        Some(EventTapHandle { tap, source })
    }
}

fn keyboard_event(code: u16, down: bool, shift: bool) -> Option<CGEventRef> {
    keyboard_event_with_tag(code, down, shift, RECAST_EVENT)
}

fn keyboard_event_with_tag(code: u16, down: bool, shift: bool, tag: i64) -> Option<CGEventRef> {
    unsafe {
        let event = CGEventCreateKeyboardEvent(std::ptr::null_mut(), code, down);
        if event.is_null() {
            return None;
        }
        // Quartz ignores retagging an event; assign its final tag at construction.
        CGEventSetIntegerValueField(event, EVENT_USER_DATA, tag);
        // Do not inherit a physical Ctrl/Shift pressed during the correction.
        // Inherited flags can turn a backspace into a shortcut or select text.
        CGEventSetFlags(event, if shift { 0x0002_0000 } else { 0 });
        Some(event)
    }
}

// Allocate the entire fallback before selecting any text.
fn text_events(text: &str, one_character_per_key: bool) -> Option<Vec<DeferredEvent>> {
    let mut events = Vec::new();
    let mut emit = |utf16: &[u16], down| unsafe {
        let event = keyboard_event(0, down, false)?;
        CGEventKeyboardSetUnicodeString(event, utf16.len(), utf16.as_ptr());
        events.push(DeferredEvent {
            kind: if down {
                KCG_EVENT_KEY_DOWN
            } else {
                KCG_EVENT_KEY_UP
            },
            event,
        });
        Some(())
    };
    if one_character_per_key {
        for ch in text.chars() {
            let mut units = [0; 2];
            let scalar = ch.encode_utf16(&mut units);
            emit(scalar, true)?;
            emit(scalar, false)?;
        }
    } else {
        super::unicode_text_events(text, emit)?;
    }
    Some(events)
}

fn post_events(events: &[DeferredEvent]) {
    let timing = crate::timing::injection();
    for event in events {
        unsafe { CGEventPost(KCG_HID_EVENT_TAP, event.event) };
        crate::timing::pause(if event.kind == KCG_EVENT_KEY_DOWN {
            timing.press_gap
        } else {
            timing.inter_key_gap
        });
    }
}

// Live diagnostics contain only fixed stage labels, never app names or typed text.
static LAST_EDIT: Mutex<&str> = Mutex::new("no edit attempted");

pub(crate) fn last_edit_status() -> &'static str {
    *crate::types::lock_forgiving(&LAST_EDIT)
}

/// Text that has already reached the editor belongs to both sides of the
/// transaction. Later, deferred events belong to neither side.
struct WordEdit {
    expected: String,
    replacement: String,
    buffered: Vec<Typed>,
}

impl WordEdit {
    fn capture(plan: &Plan<Mac>, layout: Language, buffered: Vec<Typed>) -> Option<Self> {
        let suffix = engine::reading::<Mac>(&buffered, layout);
        if suffix.chars().count() != buffered.len() {
            return None;
        }
        let space = if plan.terminator.is_some() { " " } else { "" };
        Some(Self {
            expected: format!("{}{suffix}", plan.expected),
            replacement: format!("{}{space}{suffix}", plan.retype),
            buffered,
        })
    }
}

fn inject(engine: &Engine<Mac>, plan: Plan<Mac>, generation: u64) -> Option<Injection<Key>> {
    if plan.terminator == Some(Key::Return) || plan.expected.chars().count() != plan.erase {
        return None;
    }
    let focus = engine.replacement_focus(generation).flatten()?;
    let app = Mac::app_id(&focus);
    let layout = plan.verify.or_else(Mac::current_layout)?;
    let capture = || WordEdit::capture(&plan, layout, engine.buffered());
    let stage = std::cell::Cell::new("editor unavailable");
    let result = if app.as_deref() == Some("com.apple.Spotlight") {
        // Spotlight's inline completion can change with each keystroke.
        begin_injection(engine, generation, None)?;
        let edit = capture()?;
        stage.set("Spotlight query could not be verified");
        replace_spotlight_query(
            engine,
            &focus,
            &edit.expected,
            &edit.replacement,
            generation,
        )
        .map(|start| (edit.buffered, Some(start)))
    } else {
        replace_expected_suffix(engine, &focus, app.as_deref(), capture, generation, &stage)
    };
    *crate::types::lock_forgiving(&LAST_EDIT) = if result.is_some() {
        "replacement verified"
    } else {
        stage.get()
    };
    result.map(|(keys, start)| Injection::Verified(keys, start))
}

fn bounds_for_range(
    focus: &Focus,
    insertion: core_foundation_sys::base::CFRange,
) -> Option<cocoa::foundation::NSRect> {
    use cocoa::foundation::{NSPoint, NSRect, NSSize};
    use core_foundation::{base::TCFType, string::CFString};
    unsafe {
        let range = AXValueCreate(
            4,
            (&insertion as *const core_foundation_sys::base::CFRange).cast(),
        );
        if range.is_null() {
            return None;
        }
        let name = CFString::new("AXBoundsForRange");
        let mut value = std::ptr::null();
        let result = AXUIElementCopyParameterizedAttributeValue(
            focus.0,
            name.as_concrete_TypeRef().cast(),
            range,
            &mut value,
        );
        CFRelease(range);
        if result != 0 || value.is_null() {
            return None;
        }
        let mut rect = NSRect::new(NSPoint::new(0., 0.), NSSize::new(0., 0.));
        let valid = AXValueGetValue(value, 3, (&mut rect as *mut NSRect).cast()) != 0;
        CFRelease(value);
        (valid
            && rect.origin.x.is_finite()
            && rect.origin.y.is_finite()
            && rect.size.height > 0.
            && rect.size.height < 200.)
            .then_some(rect)
    }
}

/// An owned accessibility element; identity is compared with CFEqual, never by
/// pointer address (two queries can return different references to one field).
pub struct Focus(*const c_void);
// AXUIElement is an immutable Core Foundation reference. Only attribute reads
// are performed, and ownership stays with this reference until Drop.
unsafe impl Send for Focus {}
unsafe impl Sync for Focus {}
impl PartialEq for Focus {
    fn eq(&self, other: &Self) -> bool {
        unsafe { core_foundation_sys::base::CFEqual(self.0, other.0) != 0 }
    }
}
impl Drop for Focus {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_null() {
                CFRelease(self.0);
            }
        }
    }
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    static kAXTrustedCheckOptionPrompt: core_foundation_sys::string::CFStringRef;
    fn AXIsProcessTrustedWithOptions(
        options: core_foundation_sys::dictionary::CFDictionaryRef,
    ) -> u8;
    fn AXUIElementCreateApplication(pid: i32) -> *const c_void;
    fn AXUIElementGetTypeID() -> core_foundation_sys::base::CFTypeID;
    fn AXUIElementCreateSystemWide() -> *const c_void;
    fn AXUIElementGetPid(element: *const c_void, pid: *mut i32) -> i32;
    fn AXUIElementCopyAttributeNames(
        element: *const c_void,
        names: *mut core_foundation_sys::array::CFArrayRef,
    ) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: *const c_void,
        attribute: core_foundation_sys::string::CFStringRef,
        value: *mut *const c_void,
    ) -> i32;
    fn AXUIElementCopyParameterizedAttributeValue(
        element: *const c_void,
        name: *const c_void,
        parameter: *const c_void,
        result: *mut *const c_void,
    ) -> i32;
    fn AXUIElementSetMessagingTimeout(element: *const c_void, seconds: f32) -> i32;
    fn AXUIElementIsAttributeSettable(
        element: *const c_void,
        attribute: core_foundation_sys::string::CFStringRef,
        settable: *mut u8,
    ) -> i32;
    fn AXUIElementSetAttributeValue(
        element: *const c_void,
        attribute: core_foundation_sys::string::CFStringRef,
        value: *const c_void,
    ) -> i32;
    fn AXValueGetTypeID() -> core_foundation_sys::base::CFTypeID;
    fn AXValueGetValue(value: *const c_void, kind: u32, output: *mut c_void) -> u8;
    fn AXValueCreate(kind: u32, value: *const c_void) -> *const c_void;

}

fn ax_attribute(focus: &Focus, name: &str) -> Option<core_foundation::base::CFType> {
    read_ax_attribute(focus, name).ok()
}

const AX_ERROR_CANNOT_COMPLETE: i32 = -25204;
const AX_ERROR_FAILURE: i32 = -25200;

fn read_ax_attribute(focus: &Focus, name: &str) -> Result<core_foundation::base::CFType, i32> {
    use core_foundation::{
        base::{CFType, TCFType},
        string::CFString,
    };
    let name = CFString::new(name);
    let mut value = std::ptr::null();
    unsafe {
        AXUIElementSetMessagingTimeout(focus.0, 0.05);
        let status = AXUIElementCopyAttributeValue(focus.0, name.as_concrete_TypeRef(), &mut value);
        match status {
            0 if !value.is_null() => Ok(CFType::wrap_under_create_rule(value)),
            0 => Err(AX_ERROR_FAILURE),
            status => Err(status),
        }
    }
}

fn selected_text(focus: &Focus) -> Option<engine::Selection> {
    use core_foundation::string::CFString;
    read_selection(
        || selected_range(focus),
        || {
            let string = ax_attribute(focus, "AXSelectedText")?.downcast::<CFString>()?;
            (string.char_len() <= engine::MAX_SELECTION_BYTES as isize).then(|| string.to_string())
        },
    )
}

/// AX exposes the range and its text separately. A same-length selection
/// elsewhere must not inherit text read from the previous selection.
fn read_selection(
    mut range: impl FnMut() -> Option<core_foundation_sys::base::CFRange>,
    text: impl FnOnce() -> Option<String>,
) -> Option<engine::Selection> {
    let before = range()?;
    if !(1..=engine::MAX_SELECTION_BYTES as isize).contains(&before.length) {
        return None;
    }
    let text = text()?;
    let after = range()?;
    if text.len() > engine::MAX_SELECTION_BYTES
        || before.location != after.location
        || before.length != after.length
        || before.length as usize != text.encode_utf16().count()
    {
        return None;
    }
    Some(engine::Selection {
        start: before.location,
        length: before.length,
        text,
    })
}

#[test]
fn selection_reads_require_stable_utf16_offsets() {
    use core_foundation_sys::base::CFRange;
    let original = CFRange {
        location: 5,
        length: 6,
    };
    let text = || Some("שלום🙂".to_owned());
    assert_eq!(read_selection(|| Some(original), text).unwrap().start, 5);
    for changed in [
        None,
        Some(CFRange {
            location: 6,
            ..original
        }),
        Some(CFRange {
            length: 5,
            ..original
        }),
    ] {
        let mut ranges = [Some(original), changed].into_iter();
        assert!(read_selection(|| ranges.next().unwrap(), text).is_none());
    }
    for length in [0, engine::MAX_SELECTION_BYTES as isize + 1] {
        assert!(read_selection(
            || Some(CFRange { length, ..original }),
            || panic!("unexpected text read")
        )
        .is_none());
    }
}

fn replace_selected_text(
    engine: &Engine<Mac>,
    focus: &Focus,
    expected: &engine::Selection,
    text: &str,
    generation: u64,
) -> Option<engine::Selection> {
    use core_foundation::{
        base::{CFType, TCFType},
        string::CFString,
    };
    use core_foundation_sys::base::CFRange;
    begin_injection(engine, generation, None)?;
    let text_attribute = CFString::new("AXSelectedText");
    let range_attribute = CFString::new("AXSelectedTextRange");
    unsafe {
        for attribute in [&text_attribute, &range_attribute] {
            let mut writable = 0;
            if AXUIElementIsAttributeSettable(
                focus.0,
                attribute.as_concrete_TypeRef(),
                &mut writable,
            ) != 0
                || writable == 0
            {
                return None;
            }
        }
        let range = CFRange {
            location: expected.start,
            length: text.encode_utf16().count() as isize,
        };
        let value = AXValueCreate(4, (&range as *const CFRange).cast());
        if value.is_null() {
            return None;
        }
        let value = CFType::wrap_under_create_rule(value);
        let replacement = CFString::new(text);
        let end = range.location.checked_add(range.length)?;
        if Mac::selection(focus).as_ref() != Some(expected)
            || !engine.replacement_valid_for(generation, focus)
            || selected_range(focus).is_none_or(|current| {
                current.location != expected.start || current.length != expected.length
            })
        {
            return None;
        }
        // Write just the selection. Unsupported controls are left unchanged;
        // never fall back to replacing the entire document.
        engine.injector.store(true, Ordering::Relaxed);
        if AXUIElementSetAttributeValue(
            focus.0,
            text_attribute.as_concrete_TypeRef(),
            replacement.as_CFTypeRef(),
        ) != 0
        {
            return None;
        }
        if !engine.replacement_valid_for(generation, focus) {
            return None;
        }
        // Preserve a selection or caret moved by the user during the write.
        let current = selected_range(focus)?;
        if current.length == 0 {
            if current.location != end
                || AXUIElementSetAttributeValue(
                    focus.0,
                    range_attribute.as_concrete_TypeRef(),
                    value.as_CFTypeRef(),
                ) != 0
            {
                return None;
            }
        } else if current.location != range.location || current.length != range.length {
            return None;
        }
        let after = engine::Selection {
            start: range.location,
            length: range.length,
            text: text.to_owned(),
        };
        (Mac::selection(focus).as_ref() == Some(&after)).then_some(after)
    }
}

// A browser may expose only a window, or no element, before its renderer tree
// is enabled. Use the application only to negotiate access, never as the editor.
fn editor_focus<T>(
    mut field: impl FnMut() -> Option<T>,
    application: impl FnOnce() -> Option<T>,
    enable: impl FnOnce(&T, bool) -> bool,
) -> Option<T> {
    let initial = field();
    let app = if initial.is_none() {
        application()
    } else {
        None
    };
    if enable(initial.as_ref().or(app.as_ref())?, initial.is_none()) {
        return field();
    }
    initial
}

#[test]
fn browser_focus_is_requeried_and_never_falls_back_to_the_application() {
    for initial in [None, Some("window")] {
        for exposed in [None, Some("composer")] {
            let mut reads = [initial, exposed].into_iter();
            let field = editor_focus(
                || reads.next().unwrap(),
                || Some("app"),
                |target, missing| {
                    assert_eq!(missing, initial.is_none());
                    assert_eq!(*target, initial.unwrap_or("app"));
                    true
                },
            );
            assert_eq!(field, exposed);
        }
    }
    assert_eq!(editor_focus(|| None, || Some("app"), |_, _| false), None);
    assert_eq!(
        editor_focus(
            || Some("editor"),
            || panic!("already focused"),
            |_, _| false
        ),
        Some("editor")
    );
}

fn enable_editor_accessibility(element: &Focus, missing: bool) -> bool {
    use core_foundation::{base::TCFType, boolean::CFBoolean, string::CFString};
    use std::time::{Duration, Instant};
    static CHECKED: Mutex<(i32, Option<Instant>)> = Mutex::new((0, None));

    let mut pid = 0;
    unsafe {
        if AXUIElementGetPid(element.0, &mut pid) != 0 || pid <= 0 {
            return false;
        }
        {
            let mut checked = crate::types::lock_forgiving(&CHECKED);
            if checked.0 == pid && checked.1.map_or(!missing, |retry| Instant::now() < retry) {
                return false;
            }
            // A busy renderer must not add an AX timeout to every focus check.
            *checked = (pid, Some(Instant::now() + Duration::from_secs(1)));
        }
        let app = Focus(AXUIElementCreateApplication(pid));
        if app.0.is_null() {
            return false;
        }
        AXUIElementSetMessagingTimeout(app.0, 0.05);
        // Gecko activates its accessibility tree on an application role query.
        // Query the application even if the system already returned a window.
        let role = read_ax_attribute(&app, "AXRole");
        let manual = CFString::new("AXManualAccessibility");
        let mut writable = 0;
        let probe =
            AXUIElementIsAttributeSettable(app.0, manual.as_concrete_TypeRef(), &mut writable);
        // Some renderers accept the request before they advertise it. Try it
        // when focus or the caret is missing, regardless of bundle identifier.
        let advertised = probe == 0 && writable != 0;
        let request = advertised || missing || !Mac::has_text_focus(element);
        let status = request.then(|| {
            AXUIElementSetAttributeValue(
                app.0,
                manual.as_concrete_TypeRef(),
                CFBoolean::true_value().as_CFTypeRef(),
            )
        });
        let enabled = status == Some(0);
        // Cache definitive refusals on ordinary controls. Retry transient
        // failures and unresolved windows at most once per second.
        if !missing
            && (enabled
                || (!advertised
                    && role.is_ok()
                    && probe != AX_ERROR_CANNOT_COMPLETE
                    && status != Some(AX_ERROR_CANNOT_COMPLETE)))
        {
            *crate::types::lock_forgiving(&CHECKED) = (pid, None);
        }
        enabled || role.is_ok()
    }
}

// Browsers can put focus on a different text leaf as a rich editor
// re-renders. Track the enclosing editor so Space, shortcuts and the worker
// all compare the same target. Never search siblings or cross a web area.
fn enclosing_editor<T>(
    leaf: T,
    mut role: impl FnMut(&T) -> Option<String>,
    mut parent: impl FnMut(&T) -> Option<T>,
    mut owns_range: impl FnMut(&T) -> Option<bool>,
) -> T {
    let mut ancestor = None;
    for depth in 0..=4 {
        let node = ancestor.as_ref().unwrap_or(&leaf);
        match role(node).as_deref() {
            Some("AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox") => {
                return ancestor.unwrap_or(leaf);
            }
            Some("AXGroup" | "AXParagraph" | "AXStaticText" | "AXLink" | "AXHeading") => {
                match owns_range(node) {
                    Some(true) => return ancestor.unwrap_or(leaf),
                    Some(false) => {}
                    None => break,
                }
            }
            _ => break,
        }
        if depth == 4 {
            break;
        }
        let Some(next) = parent(node) else { break };
        ancestor = Some(next);
    }
    leaf
}

// A system-wide window or application is a placeholder, never an editor.
// Only ask the active application for a more specific target in that case
// or when macOS supplied no target. Never override a focused control.
fn resolve_focus<T: PartialEq>(
    system: Option<T>,
    mut role: impl FnMut(&T) -> Option<String>,
    mut application: impl FnMut() -> Option<T>,
    child: impl FnOnce(&T) -> Option<T>,
    same_process: impl Fn(&T, &T) -> bool,
) -> Option<(T, Option<String>)> {
    let placeholder = |role: &str| matches!(role, "AXApplication" | "AXWindow");
    if let Some(node) = system.as_ref() {
        let kind = role(node);
        if !kind.as_deref().is_some_and(placeholder) {
            return Some((system?, kind));
        }
    }
    let app = application()?;
    if system
        .as_ref()
        .is_some_and(|node| !same_process(node, &app))
    {
        return None;
    }
    let field = child(&app)?;
    if field == app || !same_process(&field, &app) {
        return None;
    }
    let kind = role(&field);
    if kind.as_deref().is_some_and(placeholder) || application()? != app {
        return None;
    }
    Some((field, kind))
}

fn focus_pid(node: &Focus) -> Option<i32> {
    let mut pid = 0;
    (unsafe { AXUIElementGetPid(node.0, &mut pid) } == 0 && pid > 0).then_some(pid)
}

fn focused_target() -> Option<Focus> {
    resolve_target(system_focus_attribute("AXFocusedUIElement"))
}

fn recheck_editor<T: PartialEq>(
    target: &T,
    observed: Option<T>,
    resolve: impl FnOnce(Option<T>) -> Option<T>,
) -> Option<T> {
    if observed.as_ref() == Some(target) {
        observed
    } else {
        resolve(observed)
    }
}

fn resolve_target(system: Option<Focus>) -> Option<Focus> {
    use core_foundation::string::CFString;
    let role = |node: &Focus| {
        Some(
            ax_attribute(node, "AXRole")?
                .downcast::<CFString>()?
                .to_string(),
        )
    };
    let (leaf, initial_role) = resolve_focus(
        system,
        role,
        || system_focus_attribute("AXFocusedApplication"),
        |app| focus_attribute(app, "AXFocusedUIElement"),
        |node, app| focus_pid(node).is_some_and(|pid| focus_pid(app) == Some(pid)),
    )?;
    let mut first = Some(initial_role);
    let started = std::time::Instant::now();
    let expired = || started.elapsed() >= Duration::from_millis(20);
    let pid = focus_pid(&leaf)?;
    let field = enclosing_editor(
        leaf,
        |node| {
            if expired() {
                return None;
            }
            first.take().unwrap_or_else(|| role(node))
        },
        |node| {
            if expired() {
                return None;
            }
            let parent = focus_attribute(node, "AXParent")?;
            (focus_pid(&parent) == Some(pid) && parent != *node).then_some(parent)
        },
        |node| {
            // An inconclusive metadata read must not redirect an edit.
            if expired() {
                return None;
            }
            ax_attribute_names(node).map(|names| {
                let range = CFString::new("AXSelectedTextRange");
                names.iter().any(|name| *name == range)
            })
        },
    );
    (!secure_input_active()).then_some(field)
}

fn ax_attribute_names(
    focus: &Focus,
) -> Option<core_foundation::array::CFArray<core_foundation::string::CFString>> {
    use core_foundation::{array::CFArray, base::TCFType};
    let mut names = std::ptr::null();
    unsafe {
        if AXUIElementCopyAttributeNames(focus.0, &mut names) != 0 || names.is_null() {
            return None;
        }
        Some(CFArray::wrap_under_create_rule(names))
    }
}

fn system_focus_attribute(attribute: &str) -> Option<Focus> {
    if secure_input_active() {
        return None;
    }
    let system = Focus(unsafe { AXUIElementCreateSystemWide() });
    if system.0.is_null() {
        return None;
    }
    focus_attribute(&system, attribute)
}

fn focus_attribute(parent: &Focus, attribute: &str) -> Option<Focus> {
    use core_foundation::base::TCFType;
    let element = ax_attribute(parent, attribute)?;
    unsafe {
        if element.type_of() != AXUIElementGetTypeID() {
            return None;
        }
        Some(Focus(core_foundation_sys::base::CFRetain(
            element.as_CFTypeRef(),
        )))
    }
}

#[cfg(test)]
mod setup_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn rechecking_focus_skips_metadata_only_for_the_same_element() {
        assert_eq!(
            recheck_editor(&1, Some(1), |_| panic!("redundant editor discovery")),
            Some(1)
        );
        for (leaf, editor) in [(Some(2), Some(1)), (Some(3), Some(3)), (None, None)] {
            assert_eq!(
                recheck_editor(&1, leaf, |observed| {
                    assert_eq!(observed, leaf);
                    editor
                }),
                editor
            );
        }
    }

    #[test]
    fn window_focus_uses_only_a_stable_applications_own_focused_child() {
        for initial in [None, Some("AXWindow"), Some("AXApplication")] {
            for (child, active, expected) in [
                ("AXTextArea", "AXApplication", Some("AXTextArea")),
                ("AXWindow", "AXApplication", None),
                ("AXApplication", "AXApplication", None),
                ("foreign", "AXApplication", None),
                ("AXTextField", "other app", None),
            ] {
                let mut apps = ["AXApplication", active].into_iter();
                let result = resolve_focus(
                    initial,
                    |node| Some(node.to_string()),
                    || apps.next(),
                    |_| Some(child),
                    |node, _| *node != "foreign",
                );
                assert_eq!(result.map(|(node, _)| node), expected);
            }
        }
        for kind in [Some("AXButton"), Some("AXTextField"), None] {
            let result = resolve_focus(
                Some("control"),
                |_| kind.map(str::to_owned),
                || panic!("must not redirect focus"),
                |_| unreachable!(),
                |_, _| unreachable!(),
            );
            assert_eq!(result.unwrap().0, "control");
        }
    }

    #[test]
    fn changing_browser_leaves_share_only_their_own_editor() {
        for leaf in ["first", "second"] {
            let target = enclosing_editor(
                leaf,
                |node| {
                    Some(match *node {
                        "paragraph" => "AXGroup".into(),
                        "editor" => "AXTextArea".into(),
                        _ => "AXStaticText".into(),
                    })
                },
                |node| match *node {
                    "paragraph" => Some("editor"),
                    _ => Some("paragraph"),
                },
                |_| Some(false),
            );
            assert_eq!(target, "editor");
        }
        for boundary in ["AXWebArea", "AXWindow", "AXApplication", "AXButton"] {
            let target = enclosing_editor(
                "leaf",
                |node| match *node {
                    "leaf" => Some("AXStaticText".into()),
                    _ => Some(boundary.into()),
                },
                |node| {
                    assert_eq!(*node, "leaf");
                    Some("boundary")
                },
                |_| Some(false),
            );
            assert_eq!(target, "leaf");
        }
        for metadata in [None, Some(true)] {
            let target = enclosing_editor(
                "leaf",
                |_| Some("AXGroup".into()),
                |node| {
                    assert_eq!(*node, "leaf");
                    Some("parent")
                },
                |node| {
                    if *node == "leaf" {
                        Some(false)
                    } else {
                        metadata
                    }
                },
            );
            assert_eq!(target, if metadata.is_some() { "parent" } else { "leaf" });
        }
    }

    #[test]
    fn tap_timeout_discards_keys_whose_releases_may_have_been_missed() {
        let engine = Engine::<Mac>::new(
            Dict::of(&["receive"]),
            Dict::of(&["שלום"]),
            Arc::new(AppControl::new_for_test()),
            AtomicBool::new(false),
        );
        {
            let mut state = crate::types::lock_forgiving(&engine.state);
            state.held_keys.extend([Key::Tab, Key::ControlLeft]);
            state.action_down = Some(std::time::SystemTime::now());
            state.layout_hotkey = true;
        }
        assert!(CTX.set(Arc::clone(&engine)).is_ok());
        unsafe {
            tap_callback(
                std::ptr::null_mut(),
                KCG_EVENT_TAP_DISABLED_BY_TIMEOUT,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
        }
        let state = crate::types::lock_forgiving(&engine.state);
        assert!(state.held_keys.is_empty());
        assert!(!state.layout_hotkey);
        assert!(state.action_down.is_none());
    }

    #[test]
    fn preview_acceptance_defers_space_and_letters_but_never_enter_or_shortcuts() {
        for key in [Key::Space, Key::KeyA, Key::Dot] {
            assert!(preview_acceptance_key(key, 0));
            assert_eq!(preview_acceptance_key(key, FLAG_SHIFT), key != Key::Space);
            for flags in [0x0004_0000, 0x0008_0000, 0x0010_0000, 0x0080_0000] {
                assert!(!preview_acceptance_key(key, flags));
            }
        }
        for key in [Key::Return, Key::Escape, Key::Backspace, Key::ShiftLeft] {
            assert!(!preview_acceptance_key(key, 0));
        }
    }

    #[test]
    fn modifier_snapshots_preserve_sides_and_reject_aggregate_only_flags() {
        let empty = modifier_snapshot(FLAG_ALPHA_SHIFT).unwrap();
        assert_eq!(modifier_snapshot(0), Some(empty));
        assert!(empty.iter().all(|(_, down)| !down));
        assert!(empty.iter().all(|(key, _)| *key != Key::CapsLock));
        for (left, right, aggregate) in [
            (Key::ShiftLeft, Key::ShiftRight, FLAG_SHIFT),
            (Key::ControlLeft, Key::ControlRight, 0x0004_0000),
            (Key::Alt, Key::AltGr, 0x0008_0000),
            (Key::MetaLeft, Key::MetaRight, 0x0010_0000),
        ] {
            assert!(modifier_snapshot(aggregate).is_none());
            for held in [left, right] {
                let snapshot = modifier_snapshot(aggregate | device_flag(held).unwrap()).unwrap();
                assert!(snapshot.contains(&(held, true)));
                assert_eq!(snapshot.iter().filter(|(_, down)| *down).count(), 1);
            }
            let snapshot = modifier_snapshot(
                aggregate | device_flag(left).unwrap() | device_flag(right).unwrap(),
            )
            .unwrap();
            assert!(snapshot.contains(&(left, true)));
            assert!(snapshot.contains(&(right, true)));
        }
    }

    #[test]
    fn globe_key_changes_discard_old_text_and_shortcut_taps() {
        let engine = Engine::<Mac>::new(
            Dict::of(&["receive"]),
            Dict::of(&["שלום"]),
            Arc::new(AppControl::new_for_test()),
            AtomicBool::new(false),
        );
        for flags in [0x0080_0000, 0] {
            {
                let mut state = crate::types::lock_forgiving(&engine.state);
                state.keys.push(Typed {
                    key: Key::KeyA,
                    shift: false,
                });
                state.last_action_tap = Some(std::time::SystemTime::now());
            }
            handle_flags_changed(&engine, key_from_code(63), flags, SystemTime::now());
            let state = crate::types::lock_forgiving(&engine.state);
            assert!(state.keys.is_empty());
            assert!(state.last_action_tap.is_none());
        }
    }

    #[test]
    fn a_click_during_preflight_cancels_the_event_tap_handoff() {
        let engine = Engine::<Mac>::new(
            Dict::of(&["receive"]),
            Dict::of(&["שלום"]),
            Arc::new(AppControl::new_for_test()),
            AtomicBool::new(false),
        );
        assert!(!engine.can_defer_input(0, None));
        crate::types::lock_forgiving(&engine.state).is_replacing = true;
        assert!(engine.can_defer_input(0, Some(&[])));
        let typed = Typed {
            key: Key::KeyN,
            shift: true,
        };
        crate::types::lock_forgiving(&engine.state)
            .buffered_keys
            .push(typed);
        assert!(!engine.can_defer_input(0, Some(&[])));
        assert!(engine.can_defer_input(0, Some(&[typed])));
        assert!(engine.can_defer_input(0, None));
        engine.mouse_click();
        assert!(!engine.can_defer_input(0, None));
        assert!(!engine.can_defer_input(1, None));
    }

    #[test]
    fn lost_finish_marker_releases_the_batch_once_and_never_interrupts_a_new_edit() {
        let mut input = DeferredInput::default();
        let ticket = input.begin();
        input.events.extend(["down", "up"]);
        assert!(!input.overdue);
        assert!(input.mark_overdue(ticket));
        assert!(input.overdue);
        assert_eq!(input.finish(input.ticket).unwrap(), ["down", "up"]);
        assert!(!input.overdue);
        assert!(input.finish(ticket).is_none());
        assert!(!input.mark_overdue(ticket));

        let old = input.begin();
        let new = input.begin();
        assert!(!input.mark_overdue(old));
        assert!(!input.overdue);
        assert!(input.finish(old).is_none());
        assert!(input.active);
        assert!(input.finish(new).is_some());
    }

    #[test]
    fn deferred_input_waits_for_the_latest_replacement_and_keeps_event_order() {
        let mut input = DeferredInput::<&str>::default();
        let first = input.begin();
        input.events.extend(["shift down", "key down", "key up"]);
        let second = input.begin();
        input.events.extend(["shift up", "mouse down", "mouse up"]);
        assert!(input.finish(first).is_none());
        assert!(input.active);
        assert_eq!(
            input.finish(second).unwrap(),
            [
                "shift down",
                "key down",
                "key up",
                "shift up",
                "mouse down",
                "mouse up"
            ]
        );
        assert!(!input.active);
        assert!(input.finish(second).is_none());
    }

    #[test]
    fn typing_during_each_erasure_waits_until_the_corrected_word_is_complete() {
        for arrival in 0..=8 {
            let mut input = DeferredInput::<char>::default();
            let ticket = input.begin();
            let mut screen = String::from("recieve ");
            for erased in 0..=8 {
                if erased == arrival {
                    input.events.extend("next".chars());
                }
                if erased < 8 {
                    screen.pop();
                }
            }
            screen.push_str("receive ");
            screen.extend(input.finish(ticket).unwrap());
            assert_eq!(screen, "receive next", "typing after {arrival} erasures");
        }
    }

    #[test]
    fn canceled_injection_releases_every_deferred_press_and_release() {
        let mut input = DeferredInput::<&str>::default();
        let ticket = input.begin();
        input
            .events
            .extend(["ctrl down", "v down", "v up", "ctrl up"]);
        assert_eq!(
            input.finish(ticket).unwrap(),
            ["ctrl down", "v down", "v up", "ctrl up"]
        );
        assert!(!input.active);
    }

    #[test]
    fn replay_tracks_plain_typing_and_shift_without_trusting_shortcuts_or_navigation() {
        let space = (KCG_EVENT_KEY_DOWN, Key::Space, 0);
        let shift = (KCG_EVENT_FLAGS_CHANGED, Key::ShiftLeft, 0x0002_0002);
        let letter = (KCG_EVENT_KEY_DOWN, Key::KeyA, 0x0002_0002);
        let release = (KCG_EVENT_KEY_UP, Key::KeyA, 0x0002_0002);
        assert_eq!(
            replay_context([space, release].into_iter()),
            ReplayContext::Gestures
        );
        assert_eq!(
            replay_context([space, shift, letter, release, space].into_iter()),
            ReplayContext::Typing
        );
        let backspace = (KCG_EVENT_KEY_DOWN, Key::Backspace, 0);
        assert_eq!(
            replay_capture_start([space, letter, release, backspace, letter].into_iter()),
            Some(0)
        );
        assert_eq!(
            replay_context([backspace].into_iter()),
            ReplayContext::Typing
        );
        for disruptive in [
            (KCG_EVENT_KEY_DOWN, Key::KeyV, 0x0010_0000),
            (KCG_EVENT_KEY_DOWN, Key::KeyA, 0x0008_0000),
            (KCG_EVENT_KEY_DOWN, Key::KeyA, 0x0080_0000),
            (KCG_EVENT_KEY_DOWN, Key::Return, 0),
            (KCG_EVENT_KEY_DOWN, Key::Backspace, FLAG_SHIFT),
            (KCG_EVENT_KEY_DOWN, Key::Backspace, 0x0008_0000),
            (KCG_EVENT_KEY_DOWN, Key::Backspace, 0x0010_0000),
            (KCG_EVENT_KEY_DOWN, Key::Backspace, 0x0080_0000),
            (KCG_EVENT_KEY_DOWN, Key::LeftArrow, 0),
            (KCG_EVENT_FLAGS_CHANGED, Key::CapsLock, FLAG_ALPHA_SHIFT),
            (KCG_EVENT_LEFT_MOUSE_DOWN, Key::KeyA, 0),
            (KCG_EVENT_LEFT_MOUSE_UP, Key::KeyA, 0),
            (KCG_EVENT_LEFT_MOUSE_DRAGGED, Key::KeyA, 0),
        ] {
            assert_eq!(
                replay_context([letter, disruptive].into_iter()),
                ReplayContext::Unknown,
                "{disruptive:?}"
            );
        }
    }

    #[test]
    fn deferred_releases_use_physical_hold_and_double_tap_limits() {
        let down = (KCG_EVENT_FLAGS_CHANGED, Key::ControlLeft, 0x0000_0001);
        let up = (KCG_EVENT_FLAGS_CHANGED, Key::ControlLeft, 0);
        assert_eq!(
            replay_context([down, up].into_iter()),
            ReplayContext::Gestures
        );
        assert_eq!(replay_context([up].into_iter()), ReplayContext::Gestures);
        assert_eq!(replay_context([down].into_iter()), ReplayContext::Unknown);

        let engine = Engine::<Mac>::new(
            Dict::of(&["receive"]),
            Dict::of(&["שלום"]),
            Arc::new(AppControl::new_for_test()),
            AtomicBool::new(false),
        );
        // Exercise the tracked-word gesture path without desktop focus queries.
        crate::types::lock_forgiving(&engine.state)
            .keys
            .push(Typed {
                key: Key::KeyA,
                shift: false,
            });
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        // A release may have been queued even though capture saw the press live.
        let dispatch = |(_, key, flags), when| handle_flags_changed(&engine, key, flags, when);
        dispatch(down, start);
        dispatch(up, start + engine::TAP_MAX + Duration::from_nanos(1));
        assert!(crate::types::lock_forgiving(&engine.state)
            .last_action_tap
            .is_none());

        let first = start + Duration::from_secs(1);
        dispatch(down, first - engine::TAP_MAX);
        dispatch(up, first);
        assert_eq!(
            crate::types::lock_forgiving(&engine.state).last_action_tap,
            Some(first)
        );
        let second = first + engine::DOUBLE_TAP_WINDOW + Duration::from_nanos(1);
        dispatch(down, second - engine::TAP_MAX);
        dispatch(up, second);
        assert_eq!(
            crate::types::lock_forgiving(&engine.state).last_action_tap,
            Some(second)
        );
    }

    #[test]
    fn deferred_typing_resumes_after_a_click_or_submission() {
        let letter = (KCG_EVENT_KEY_DOWN, Key::KeyA, 0);
        let space = (KCG_EVENT_KEY_DOWN, Key::Space, 0);
        let paste = (KCG_EVENT_KEY_DOWN, Key::KeyV, 0x0010_0000);
        assert_eq!(replay_capture_start([letter, space].into_iter()), Some(0));
        for boundary in [
            (KCG_EVENT_LEFT_MOUSE_UP, Key::KeyA, 0),
            (KCG_EVENT_KEY_DOWN, Key::Return, 0),
        ] {
            assert_eq!(
                replay_capture_start([paste, boundary, letter, space, letter].into_iter()),
                Some(1)
            );
            assert_eq!(
                replay_capture_start([letter, boundary, paste, letter].into_iter()),
                None
            );
        }
        assert_eq!(
            replay_capture_start(
                [
                    paste,
                    (KCG_EVENT_KEY_DOWN, Key::Return, 0x0010_0000),
                    letter
                ]
                .into_iter()
            ),
            None
        );
    }

    #[test]
    #[ignore = "requires an unsandboxed macOS WindowServer; constructs events without posting"]
    fn injected_events_have_only_the_requested_modifiers() {
        // Construct events without posting them or capturing any real typing.
        for code in [0, 36, 51, 123, 124] {
            for down in [false, true] {
                for shift in [false, true] {
                    let event = keyboard_event(code, down, shift).unwrap();
                    unsafe {
                        assert_eq!(CGEventGetFlags(event), if shift { 0x0002_0000 } else { 0 });
                        assert_eq!(
                            CGEventGetIntegerValueField(event, EVENT_USER_DATA),
                            RECAST_EVENT
                        );
                        CFRelease(event as _);
                    }
                }
            }
        }
        for text in ["receive ".to_owned(), "שלום 🙂 ".repeat(8)] {
            let events = text_events(&text, true).unwrap();
            assert_eq!(events.len(), 2 * text.chars().count());
            for kind in [KCG_EVENT_KEY_DOWN, KCG_EVENT_KEY_UP] {
                let mut received = Vec::new();
                for event in events.iter().filter(|event| event.kind == kind) {
                    let mut units = [0; 20];
                    let mut count = 0;
                    unsafe {
                        assert_eq!(CGEventGetFlags(event.event), 0);
                        assert_eq!(
                            CGEventGetIntegerValueField(event.event, EVENT_USER_DATA),
                            RECAST_EVENT
                        );
                        CGEventKeyboardGetUnicodeString(
                            event.event,
                            units.len(),
                            &mut count,
                            units.as_mut_ptr(),
                        );
                    }
                    received.extend_from_slice(&units[..count]);
                }
                assert_eq!(String::from_utf16(&received).unwrap(), text);
            }
        }
        for ticket in [1, u32::MAX] {
            let value = FINISH_EVENT | i64::from(ticket);
            let marker = keyboard_event_with_tag(0, false, false, value).unwrap();
            unsafe {
                assert_eq!(CGEventGetIntegerValueField(marker, EVENT_USER_DATA), value);
                assert_eq!(value & FINISH_MASK, FINISH_EVENT);
                assert_ne!(RECAST_EVENT & FINISH_MASK, FINISH_EVENT);
                assert_eq!(CGEventGetType(marker), KCG_EVENT_KEY_UP);
                CFRelease(marker.cast());
            }
        }
    }

    #[test]
    fn setup_guides_the_next_requirement_only() {
        for accessibility in [false, true] {
            for english in [false, true] {
                for hebrew in [false, true] {
                    let step = SetupStep::current(accessibility, english, hebrew);
                    let actions = step.actions(true);
                    if !accessibility {
                        assert_eq!(step, SetupStep::Accessibility);
                        assert_eq!(actions[0], SetupAction::Accessibility);
                        assert!(actions.contains(&SetupAction::Reveal));
                        assert!(!actions.contains(&SetupAction::Keyboards));
                    } else if !english || !hebrew {
                        assert_eq!(step, SetupStep::Keyboards);
                        assert_eq!(actions[0], SetupAction::Keyboards);
                        assert!(!actions.contains(&SetupAction::Accessibility));
                        assert!(!actions.contains(&SetupAction::Reveal));
                    } else {
                        assert_eq!(step, SetupStep::Ready);
                        assert_eq!(actions, [SetupAction::Start, SetupAction::Quit]);
                    }
                    assert_eq!(actions.last(), Some(&SetupAction::Quit));
                    assert_eq!(
                        actions.contains(&SetupAction::Start),
                        accessibility && english && hebrew
                    );
                }
            }
        }
        assert!(!SetupStep::Accessibility
            .actions(false)
            .contains(&SetupAction::Reveal));
    }

    #[test]
    fn permission_target_is_the_running_copy_not_another_installed_bundle() {
        for path in ["/Applications/ReCast.app", "/tmp/local build/ReCast.app"] {
            let executable = Path::new(path).join("Contents/MacOS/recast");
            assert_eq!(application_bundle(&executable), Some(Path::new(path)));
        }
        for path in [
            "/usr/local/bin/recast",
            "/tmp/ReCast.app/recast",
            "/tmp/ReCast.app/Contents/Helpers/recast",
        ] {
            assert_eq!(application_bundle(Path::new(path)), None);
        }
        let accessibility = SetupAction::Accessibility.settings_url(true).unwrap();
        let keyboards = SetupAction::Keyboards.settings_url(true).unwrap();
        assert!(accessibility.ends_with("PrivacySecurity.extension?Privacy_Accessibility"));
        assert!(keyboards.ends_with("Keyboard-Settings.extension?inputSources"));
        assert!(SetupAction::Accessibility
            .settings_url(false)
            .unwrap()
            .ends_with("security?Privacy_Accessibility"));
        assert!(SetupAction::Keyboards
            .settings_url(false)
            .unwrap()
            .ends_with("keyboard?InputSources"));
        assert!(SetupAction::Start.settings_url(true).is_none());
        assert!(SetupAction::Reveal.settings_url(true).is_none());
        assert!(SetupAction::Quit.settings_url(true).is_none());
    }
}

mod candidate_strip;
mod correction_tint;
mod spotlight;
use spotlight::{replace_expected_suffix, replace_spotlight_query, selected_range};
