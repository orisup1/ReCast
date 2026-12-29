use super::engine::{self, Engine, Injection, Plan, Platform};
use super::textkeys;
use crate::dictionary::Dict;
use crate::types::{AppControl, Language};
use rdev::Key;
use std::cell::RefCell;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};
use winapi::ctypes::c_int;
use winapi::shared::minwindef::{LPARAM, LRESULT, WPARAM};
use winapi::shared::windef::HHOOK;
use winapi::um::libloaderapi::GetModuleHandleW;
use winapi::um::sysinfoapi::GetTickCount64;
use winapi::um::winuser::{
    CallNextHookEx, DispatchMessageW, GetAsyncKeyState, GetKeyState, GetMessageW, SendInput,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HC_ACTION, INPUT, INPUT_KEYBOARD,
    KBDLLHOOKSTRUCT, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, LLKHF_EXTENDED,
    LLKHF_INJECTED, MSG, VK_BACK, VK_CAPITAL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN,
};
type Typed = engine::Typed<Key>;
const RECAST_EVENT: usize = 0x5243_5354;

thread_local! {
    // Low-level hooks run on the thread that installed them. Keeping the engine
    // here avoids a mutable global callback or extending its lifetime forever.
    static CAPTURE_ENGINE: RefCell<Option<Arc<Engine<Windows>>>> = const { RefCell::new(None) };
}

mod correction_tint;

pub struct Windows;

#[derive(Default)]
pub struct Injector {
    pub(super) injecting: AtomicBool,
    source_layout: Mutex<Option<Language>>,
}

impl Platform for Windows {
    const VERIFIED_REPLACEMENT: bool = true;
    type Key = Key;
    type Retype = String;
    type Injector = Injector;
    type Focus = Focus;
    const REQUIRES_FOCUS: bool = true;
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
    fn injecting_flag(injector: &Injector) -> Option<&AtomicBool> {
        Some(&injector.injecting)
    }
    fn injection_started(injector: &Injector) -> bool {
        injector.injecting.load(Ordering::Relaxed)
    }
    fn prepare_injection(
        engine: &Engine<Self>,
        plan: &Plan<Self>,
        _: u64,
        target: Option<Language>,
    ) -> bool {
        let source = Self::current_layout();
        *crate::types::lock_forgiving(&engine.injector.source_layout) = source;
        plan.preserves_buffered_layout(&engine.buffered(), source, target)
    }
    fn input_allowed() -> bool {
        Self::input_allowed_in(Self::focus().as_ref())
    }
    fn input_allowed_in(focus: Option<&Focus>) -> bool {
        focus
            .copied()
            .is_some_and(super::windows_selection::input_allowed)
    }
    fn input_block_reason(_focus: Option<&Self::Focus>) -> &'static str {
        "Protected or unavailable text field — correction resumes in an editable field."
    }
    fn focus() -> Option<Focus> {
        crate::layout::focused_target()
    }
    fn is_own_focus(focus: &Focus) -> bool {
        let mut pid = 0;
        unsafe {
            winapi::um::winuser::GetWindowThreadProcessId(*focus as _, &mut pid);
        }
        pid == std::process::id()
    }
    fn selection(focus: &Focus) -> Option<engine::Selection> {
        super::windows_selection::selection(*focus)
    }
    fn replace_selection(
        engine: &Engine<Self>,
        focus: &Focus,
        expected: &engine::Selection,
        text: &str,
        generation: u64,
    ) -> Option<engine::Selection> {
        super::windows_selection::replace(engine, *focus, expected, text, generation)
    }
    fn app_id(focus: &Focus) -> Option<String> {
        use winapi::um::{
            handleapi::CloseHandle, processthreadsapi::OpenProcess,
            winbase::QueryFullProcessImageNameW, winnt::PROCESS_QUERY_LIMITED_INFORMATION,
            winuser::GetWindowThreadProcessId,
        };
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(*focus as _, &mut pid);
            if pid == 0 {
                return None;
            }
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return None;
            }
            let query = |path: &mut [u16]| {
                let mut len = path.len() as u32;
                (QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) != 0)
                    .then_some(len as usize)
            };
            let mut short = [0u16; 512];
            let mut long;
            let path = if let Some(len) = query(&mut short) {
                Some(&short[..len])
            } else {
                long = vec![0u16; 32768];
                query(&mut long).map(|len| &long[..len])
            };
            CloseHandle(process);
            let name = path?.rsplit(|&unit| unit == u16::from(b'\\')).next()?;
            String::from_utf16(name).ok().filter(|s| !s.is_empty())
        }
    }
    fn inject(engine: &Engine<Self>, plan: Plan<Self>, generation: u64) -> Option<Injection<Key>> {
        correction_tint::cancel();
        inject(engine, plan, generation)
    }
    fn show_feedback(focus: &Focus, feedback: engine::Feedback) {
        correction_tint::show(*focus, feedback);
    }
    fn fade_feedback() {
        correction_tint::fade();
    }
}
pub fn attach_parent_console() {
    use std::iter::once;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use winapi::um::consoleapi::{GetConsoleMode, SetConsoleMode};
    use winapi::um::fileapi::{CreateFileW, OPEN_EXISTING};
    use winapi::um::handleapi::INVALID_HANDLE_VALUE;
    use winapi::um::processenv::{GetStdHandle, SetStdHandle};
    use winapi::um::winbase::{STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    use winapi::um::wincon::{
        AttachConsole, ATTACH_PARENT_PROCESS, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
    };
    use winapi::um::winnt::{FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_READ, GENERIC_WRITE};

    let wide = |s: &str| -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(once(0))
            .collect()
    };

    unsafe {
        // Preserve pipes/files supplied by a CLI caller before attaching.
        let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
        let stderr = GetStdHandle(STD_ERROR_HANDLE);
        let stdin = GetStdHandle(STD_INPUT_HANDLE);
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            // No parent console to attach to (Explorer / Scheduled Task launch),
            // or one is already attached (debug build): leave stdio as-is.
            return;
        }

        // Open the attached console's screen buffer and repoint stdout/stderr at
        // it; Rust's stdio reads the std handle on each write, so setting it here
        // (before any output) is enough for `println!` and `is_terminal()`.
        let conout = CreateFileW(
            wide("CONOUT$").as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null_mut(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        );
        if conout != INVALID_HANDLE_VALUE {
            for (kind, original) in [(STD_OUTPUT_HANDLE, stdout), (STD_ERROR_HANDLE, stderr)] {
                SetStdHandle(
                    kind,
                    if original.is_null() || original == INVALID_HANDLE_VALUE {
                        conout
                    } else {
                        original
                    },
                );
            }
            // Turn on ANSI escape interpretation so the banner's colors show as
            // colors rather than raw `\x1b[` gibberish.
            let mut mode = 0u32;
            if GetConsoleMode(conout, &mut mode) != 0 {
                SetConsoleMode(conout, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            }
        }

        let conin = CreateFileW(
            wide("CONIN$").as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null_mut(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        );
        if conin != INVALID_HANDLE_VALUE {
            SetStdHandle(
                STD_INPUT_HANDLE,
                if stdin.is_null() || stdin == INVALID_HANDLE_VALUE {
                    conin
                } else {
                    stdin
                },
            );
        }
    }
}

/// Full Windows startup. Owns everything that used to live in `main`'s Windows
/// `cfg` block: run the keyboard listener on a background thread and hand the
/// main thread to the tray (or the TUI with `--gui`). Keeping it here means
/// changes to the Windows launch path can't touch the Linux or macOS paths.
pub fn start(en: Dict, he: Dict, control: Arc<AppControl>, with_gui: bool) {
    super::start_background_tasks(&control);
    if with_gui {
        let listener_control = Arc::clone(&control);
        thread::spawn(move || {
            run(en, he, listener_control);
        });
        if let Err(e) = crate::tui::run_tui(control) {
            let _ = writeln!(std::io::stderr(), "TUI error: {e}");
            std::process::exit(1);
        }
        return;
    }
    // No daemonization on Windows: listener thread plus tray on the main thread.
    let listener_control = Arc::clone(&control);
    thread::spawn(move || {
        run(en, he, listener_control);
    });
    crate::platform::tray::run(control);
}

pub fn run(en_dict: Dict, he_dict: Dict, control: Arc<AppControl>) {
    let engine = Engine::<Windows>::new(en_dict, he_dict, control.clone(), Injector::default());
    if let Err(err) = listen(engine, &control) {
        let _ = writeln!(
            std::io::stderr(),
            "Error while listening for keyboard events: {err}"
        );
    }
}

struct Hook(HHOOK);
impl Drop for Hook {
    fn drop(&mut self) {
        unsafe { UnhookWindowsHookEx(self.0) };
    }
}

fn listen(engine: Arc<Engine<Windows>>, control: &AppControl) -> std::io::Result<()> {
    let module = unsafe { GetModuleHandleW(std::ptr::null()) };
    if module.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let install = |kind, callback| {
        let hook = unsafe { SetWindowsHookExW(kind, Some(callback), module, 0) };
        if hook.is_null() {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(Hook(hook))
        }
    };
    let _keyboard = install(
        WH_KEYBOARD_LL,
        keyboard_callback as unsafe extern "system" fn(_, _, _) -> _,
    )?;
    let _mouse = install(
        WH_MOUSE_LL,
        mouse_callback as unsafe extern "system" fn(_, _, _) -> _,
    )?;
    engine.caps_lock_changed(unsafe { GetKeyState(VK_CAPITAL) } & 1 != 0);
    engine.sync_modifiers(modifier_snapshot(|key| unsafe { GetAsyncKeyState(key) }));
    CAPTURE_ENGINE.with(|slot| *slot.borrow_mut() = Some(engine));
    control.listener_ready.store(true, Ordering::Relaxed);
    let result = loop {
        let mut message: MSG = unsafe { std::mem::zeroed() };
        match unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } {
            -1 => break Err(std::io::Error::last_os_error()),
            0 => break Ok(()),
            _ => unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            },
        }
    };
    control.listener_ready.store(false, Ordering::Relaxed);
    CAPTURE_ENGINE.with(|slot| slot.borrow_mut().take());
    result
}

/// Seed modifiers pressed before the hook existed without inventing tap events.
/// Query only at startup: a hook callback runs before its key's async state updates.
fn modifier_snapshot(mut state: impl FnMut(c_int) -> i16) -> [(Key, bool); 8] {
    [
        (Key::ShiftLeft, VK_LSHIFT),
        (Key::ShiftRight, VK_RSHIFT),
        (Key::ControlLeft, VK_LCONTROL),
        (Key::ControlRight, VK_RCONTROL),
        (Key::Alt, VK_LMENU),
        (Key::AltGr, VK_RMENU),
        (Key::MetaLeft, VK_LWIN),
        (Key::MetaRight, VK_RWIN),
    ]
    .map(|(key, vk)| (key, state(vk) < 0))
}

#[derive(Debug, PartialEq)]
enum CapturedKey {
    Press(Key),
    Release(Key),
    External,
}

fn decode_keyboard(message: WPARAM, event: &KBDLLHOOKSTRUCT) -> Option<CapturedKey> {
    let pressed = match message as u32 {
        WM_KEYDOWN | WM_SYSKEYDOWN => true,
        WM_KEYUP | WM_SYSKEYUP => false,
        _ => return None,
    };
    if event.flags & LLKHF_INJECTED != 0 {
        // Our events must be ignored even after the injection guard is cleared.
        // Other automation can edit text we did not observe as physical input.
        return (event.dwExtraInfo != RECAST_EVENT).then_some(CapturedKey::External);
    }
    let key = key_from_code(event.vkCode, event.scanCode, event.flags);
    Some(if pressed {
        CapturedKey::Press(key)
    } else {
        CapturedKey::Release(key)
    })
}

fn keyboard_timestamp(tick: u32, uptime: u64) -> SystemTime {
    // Locate the hook's wrapping 32-bit tick relative to the 64-bit uptime.
    let offset = i64::from(tick.wrapping_sub(uptime as u32) as i32);
    SystemTime::UNIX_EPOCH + Duration::from_millis(uptime.saturating_add_signed(offset))
}

unsafe extern "system" fn keyboard_callback(code: c_int, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION {
        let raw = &*(data as *const KBDLLHOOKSTRUCT);
        if let Some(event) = decode_keyboard(message, raw) {
            CAPTURE_ENGINE.with(|slot| {
                if let Some(engine) = slot.borrow().as_ref() {
                    let timestamp = keyboard_timestamp(raw.time, GetTickCount64());
                    match event {
                        CapturedKey::Press(key) => {
                            if Windows::is_reset(key) || matches!(key, Key::Backspace | Key::Return)
                            {
                                correction_tint::cancel();
                            }
                            if Windows::input_allowed() || Windows::is_modifier(key) {
                                engine.key_event(key, true, timestamp);
                            } else {
                                engine.forget_everything();
                            }
                        }
                        CapturedKey::Release(key) => engine.key_event(key, false, timestamp),
                        CapturedKey::External => engine.forget_everything(),
                    }
                }
            });
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, message, data)
}

unsafe extern "system" fn mouse_callback(code: c_int, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION
        && matches!(
            message as u32,
            WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN | WM_XBUTTONDOWN
        )
    {
        CAPTURE_ENGINE.with(|slot| {
            if let Some(engine) = slot.borrow().as_ref() {
                correction_tint::cancel();
                engine.mouse_click();
            }
        });
    }
    CallNextHookEx(std::ptr::null_mut(), code, message, data)
}

/// Preserve rdev's physical-key vocabulary without discarding native hook flags.
fn key_from_code(code: u32, scan: u32, flags: u32) -> Key {
    use Key as K;
    match code {
        0x10 => {
            if scan == 0x36 {
                K::ShiftRight
            } else {
                K::ShiftLeft
            }
        }
        0x11 => {
            if flags & LLKHF_EXTENDED != 0 {
                K::ControlRight
            } else {
                K::ControlLeft
            }
        }
        0x12 => {
            if flags & LLKHF_EXTENDED != 0 {
                K::AltGr
            } else {
                K::Alt
            }
        }
        0xa0 => K::ShiftLeft,
        0xa1 => K::ShiftRight,
        0xa2 => K::ControlLeft,
        0xa3 => K::ControlRight,
        0xa4 => K::Alt,
        0xa5 => K::AltGr,
        0x08 => K::Backspace,
        0x09 => K::Tab,
        0x0d => K::Return,
        0x13 => K::Pause,
        0x14 => K::CapsLock,
        0x1b => K::Escape,
        0x20 => K::Space,
        0x21 => K::PageUp,
        0x22 => K::PageDown,
        0x23 => K::End,
        0x24 => K::Home,
        0x25 => K::LeftArrow,
        0x26 => K::UpArrow,
        0x27 => K::RightArrow,
        0x28 => K::DownArrow,
        0x2c => K::PrintScreen,
        0x2d => K::Insert,
        0x2e => K::Delete,
        0x30 => K::Num0,
        0x31 => K::Num1,
        0x32 => K::Num2,
        0x33 => K::Num3,
        0x34 => K::Num4,
        0x35 => K::Num5,
        0x36 => K::Num6,
        0x37 => K::Num7,
        0x38 => K::Num8,
        0x39 => K::Num9,
        0x41 => K::KeyA,
        0x42 => K::KeyB,
        0x43 => K::KeyC,
        0x44 => K::KeyD,
        0x45 => K::KeyE,
        0x46 => K::KeyF,
        0x47 => K::KeyG,
        0x48 => K::KeyH,
        0x49 => K::KeyI,
        0x4a => K::KeyJ,
        0x4b => K::KeyK,
        0x4c => K::KeyL,
        0x4d => K::KeyM,
        0x4e => K::KeyN,
        0x4f => K::KeyO,
        0x50 => K::KeyP,
        0x51 => K::KeyQ,
        0x52 => K::KeyR,
        0x53 => K::KeyS,
        0x54 => K::KeyT,
        0x55 => K::KeyU,
        0x56 => K::KeyV,
        0x57 => K::KeyW,
        0x58 => K::KeyX,
        0x59 => K::KeyY,
        0x5a => K::KeyZ,
        0x5b => K::MetaLeft,
        0x5c => K::MetaRight,
        0x60 => K::Kp0,
        0x61 => K::Kp1,
        0x62 => K::Kp2,
        0x63 => K::Kp3,
        0x64 => K::Kp4,
        0x65 => K::Kp5,
        0x66 => K::Kp6,
        0x67 => K::Kp7,
        0x68 => K::Kp8,
        0x69 => K::Kp9,
        0x6a => K::KpMultiply,
        0x6b => K::KpPlus,
        0x6d => K::KpMinus,
        0x6e => K::KpDelete,
        0x6f => K::KpDivide,
        0x70 => K::F1,
        0x71 => K::F2,
        0x72 => K::F3,
        0x73 => K::F4,
        0x74 => K::F5,
        0x75 => K::F6,
        0x76 => K::F7,
        0x77 => K::F8,
        0x78 => K::F9,
        0x79 => K::F10,
        0x7a => K::F11,
        0x7b => K::F12,
        0x90 => K::NumLock,
        0x91 => K::ScrollLock,
        0xba => K::SemiColon,
        0xbb => K::Equal,
        0xbc => K::Comma,
        0xbd => K::Minus,
        0xbe => K::Dot,
        0xbf => K::Slash,
        0xc0 => K::BackQuote,
        0xdb => K::LeftBracket,
        0xdc => K::BackSlash,
        0xdd => K::RightBracket,
        0xde => K::Quote,
        0xe2 => K::IntlBackslash,
        _ => K::Unknown(code),
    }
}

fn key_input(vk: u16, unicode: Option<u16>, up: bool) -> INPUT {
    let mut input: INPUT = unsafe { std::mem::zeroed() };
    input.type_ = INPUT_KEYBOARD;
    let mut flags = if up { KEYEVENTF_KEYUP } else { 0 };
    let (vk, scan) = match unicode {
        Some(unit) => {
            flags |= KEYEVENTF_UNICODE;
            (0, unit)
        }
        None => (vk, 0),
    };
    unsafe {
        *input.u.ki_mut() = KEYBDINPUT {
            wVk: vk,
            wScan: scan,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: RECAST_EVENT,
        };
    }
    input
}

fn press(vk: u16, out: &mut Vec<INPUT>) {
    out.push(key_input(vk, None, false));
    out.push(key_input(vk, None, true));
}

fn type_text(text: &str, out: &mut Vec<INPUT>) {
    for unit in text.encode_utf16() {
        out.push(key_input(0, Some(unit), false));
        out.push(key_input(0, Some(unit), true));
    }
}

/// Hand the whole batch to the OS in one call.
fn send(inputs: &mut [INPUT]) -> Option<()> {
    if inputs.is_empty() {
        return Some(());
    }
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_mut_ptr(),
            std::mem::size_of::<INPUT>() as c_int,
        )
    };
    (sent as usize == inputs.len()).then_some(())
}

fn inject(
    engine: &Engine<Windows>,
    plan: Plan<Windows>,
    generation: u64,
) -> Option<Injection<Key>> {
    let focus = engine.replacement_focus(generation).flatten()?;
    let source = *crate::types::lock_forgiving(&engine.injector.source_layout);
    let mut buffered = engine.buffered();
    let layout = Windows::current_layout();
    if plan.terminator == Some(Key::Return)
        || !plan.preserves_buffered_layout(&buffered, source, layout)
    {
        return None;
    }
    if !super::windows_selection::keyboard_fallback_allowed(focus) {
        let read_layout = plan.verify.or(layout)?;
        for _ in 0..3 {
            let suffix = engine::reading::<Windows>(&buffered, read_layout);
            let replacement = format!(
                "{}{}{suffix}",
                plan.retype,
                if plan.terminator.is_some() { " " } else { "" }
            );
            let expected = format!("{}{suffix}", plan.expected);
            if let Some(start) = super::windows_selection::replace_expected_suffix(
                focus,
                &expected,
                &replacement,
                || {
                    engine.replacement_valid_for(generation, &focus)
                        && engine.buffer_matches(generation, &buffered)
                },
                || engine.injector.injecting.store(true, Ordering::Relaxed),
            ) {
                return Some(Injection::Verified(buffered, Some(start)));
            }
            if Windows::injection_started(&engine.injector) {
                return None;
            }
            let later = engine.buffered();
            // New typing can invalidate the first snapshot before the edit starts.
            if later.len() <= buffered.len()
                || !plan.preserves_buffered_layout(&later, source, layout)
            {
                return None;
            }
            buffered = later;
        }
        return None;
    }
    if plan.verify.is_some() {
        return None;
    }
    let suffix = if buffered.is_empty() {
        String::new()
    } else {
        engine::reading::<Windows>(&buffered, source?)
    };
    let (erase, text) = super::replay_tail(&plan.expected, plan.erase, &plan.retype)?;
    let mut inputs = replacement_inputs(erase, text, plan.terminator, &suffix);
    if !engine.replacement_valid_for(generation, &focus)
        // The OS may have a modifier down before capture has observed it.
        // Never send Backspace as part of another application's shortcut.
        || modifier_snapshot(|key| unsafe { GetAsyncKeyState(key) }).iter().any(|(_, held)| *held)
        || Windows::focus() != Some(focus)
        || !engine.buffer_matches(generation, &buffered)
    {
        return None;
    }
    // Deletion, replacement, and the deleted suffix must be submitted together.
    // A cancellation between separate sends could otherwise lose that suffix.
    engine.injector.injecting.store(true, Ordering::Relaxed);
    send(&mut inputs)?;

    crate::timing::pause(crate::timing::injection().settle);
    Some(Injection::Queued(buffered))
}

fn replacement_inputs(
    erase: usize,
    text: &str,
    terminator: Option<Key>,
    buffered: &str,
) -> Vec<INPUT> {
    let delete_count = erase + buffered.chars().count();
    let mut inputs = Vec::with_capacity((delete_count + text.len() + 1 + buffered.len()) * 2);
    for _ in 0..delete_count {
        press(VK_BACK as u16, &mut inputs);
    }
    type_text(text, &mut inputs);
    // Explicit offers already include any tracked trailing spaces.
    if terminator.is_some() {
        type_text(" ", &mut inputs);
    }
    // Literal replay preserves captured case even while Caps Lock or Shift is active.
    type_text(buffered, &mut inputs);
    inputs
}

type Focus = usize;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_keyboard_capture_keeps_physical_gesture_timing_across_rollover() {
        let boundary = u64::from(u32::MAX) + 1;
        let dispatch = boundary + 1_000;
        let timestamp =
            |tick: i64| keyboard_timestamp(boundary.saturating_add_signed(tick) as u32, dispatch);
        assert_eq!(
            timestamp(200).duration_since(timestamp(-200)).unwrap(),
            Duration::from_millis(400)
        );

        let engine = Engine::<Windows>::new(
            Dict::of(&["receive"]),
            Dict::of(&["שלום"]),
            Arc::new(AppControl::new_for_test()),
            Injector::default(),
        );
        engine.state.lock().unwrap().keys.push(Typed {
            key: Key::KeyA,
            shift: false,
        });
        let ctrl = Key::ControlLeft;
        engine.key_event(ctrl, true, timestamp(-200));
        engine.key_event(ctrl, false, timestamp(200));
        assert!(engine.state.lock().unwrap().last_action_tap.is_none());

        for (press, release) in [(220, 240), (790, 810)] {
            engine.key_event(ctrl, true, timestamp(press));
            engine.key_event(ctrl, false, timestamp(release));
            assert_eq!(
                engine.state.lock().unwrap().last_action_tap,
                Some(timestamp(release))
            );
        }
    }

    #[test]
    fn startup_modifier_snapshot_preserves_sides_and_ignores_recent_press_bits() {
        let expected = [
            (Key::ShiftLeft, VK_LSHIFT),
            (Key::ShiftRight, VK_RSHIFT),
            (Key::ControlLeft, VK_LCONTROL),
            (Key::ControlRight, VK_RCONTROL),
            (Key::Alt, VK_LMENU),
            (Key::AltGr, VK_RMENU),
            (Key::MetaLeft, VK_LWIN),
            (Key::MetaRight, VK_RWIN),
        ];
        for (held, vk) in expected {
            for held_state in [i16::MIN, i16::MIN | 1] {
                let mut queried = Vec::new();
                let snapshot = modifier_snapshot(|key| {
                    queried.push(key);
                    if key == vk {
                        held_state
                    } else {
                        1
                    }
                });
                assert_eq!(queried, expected.map(|(_, vk)| vk));
                assert_eq!(snapshot, expected.map(|(key, _)| (key, key == held)));
            }
        }
    }

    fn native_key(vk: u32, scan: u32, flags: u32, extra: usize) -> KBDLLHOOKSTRUCT {
        KBDLLHOOKSTRUCT {
            vkCode: vk,
            scanCode: scan,
            flags,
            time: 0,
            dwExtraInfo: extra,
        }
    }

    #[test]
    fn native_capture_distinguishes_our_input_from_physical_typing() {
        for (message, expected) in [
            (WM_KEYDOWN, CapturedKey::Press(Key::ShiftRight)),
            (WM_SYSKEYDOWN, CapturedKey::Press(Key::ShiftRight)),
            (WM_KEYUP, CapturedKey::Release(Key::ShiftRight)),
            (WM_SYSKEYUP, CapturedKey::Release(Key::ShiftRight)),
        ] {
            let event = native_key(0xa1, 0x36, 0, 0);
            assert_eq!(decode_keyboard(message as WPARAM, &event), Some(expected));
            let own = native_key(0xa1, 0x36, LLKHF_INJECTED, RECAST_EVENT);
            assert_eq!(decode_keyboard(message as WPARAM, &own), None);
            let external = native_key(0xa1, 0x36, LLKHF_INJECTED, 0);
            assert_eq!(
                decode_keyboard(message as WPARAM, &external),
                Some(CapturedKey::External)
            );
        }
        // Repeated physical presses remain visible; matching extra information
        // on a physical event alone must never cause it to be discarded.
        let physical = native_key(0x41, 0x1e, 0, RECAST_EVENT);
        for _ in 0..3 {
            assert_eq!(
                decode_keyboard(WM_KEYDOWN as WPARAM, &physical),
                Some(CapturedKey::Press(Key::KeyA))
            );
        }
        assert_eq!(decode_keyboard(0, &physical), None);
        for unicode in [None, Some(0x05e9)] {
            for up in [false, true] {
                let input = key_input(VK_BACK as u16, unicode, up);
                assert_eq!(unsafe { input.u.ki().dwExtraInfo }, RECAST_EVENT);
            }
        }
    }

    #[test]
    fn native_mapping_preserves_shortcut_sides_and_text_positions() {
        for (vk, scan, flags, expected) in [
            (0x10, 0x2a, 0, Key::ShiftLeft),
            (0x10, 0x36, 0, Key::ShiftRight),
            (0x11, 0x1d, 0, Key::ControlLeft),
            (0x11, 0x1d, LLKHF_EXTENDED, Key::ControlRight),
            (0x12, 0x38, 0, Key::Alt),
            (0x12, 0x38, LLKHF_EXTENDED, Key::AltGr),
            (0xa0, 0x2a, 0, Key::ShiftLeft),
            (0xa1, 0x36, 0, Key::ShiftRight),
            (0xa2, 0x1d, 0, Key::ControlLeft),
            (0xa3, 0x1d, LLKHF_EXTENDED, Key::ControlRight),
            (0x5b, 0, LLKHF_EXTENDED, Key::MetaLeft),
            (0x5c, 0, LLKHF_EXTENDED, Key::MetaRight),
            (0xff, 0, 0, Key::Unknown(0xff)),
        ] {
            assert_eq!(key_from_code(vk, scan, flags), expected);
        }
        for (vk, text) in (0x41..=0x5a)
            .zip('a'..='z')
            .chain((0x30..=0x39).zip('0'..='9'))
            .chain([
                (0x20, ' '),
                (0xba, ';'),
                (0xbb, '='),
                (0xbc, ','),
                (0xbd, '-'),
                (0xbe, '.'),
                (0xbf, '/'),
                (0xc0, '`'),
                (0xdb, '['),
                (0xdc, '\\'),
                (0xdd, ']'),
                (0xde, '\''),
            ])
        {
            let (expected, _) = crate::keymap::english_char_to_key(text).unwrap();
            assert_eq!(key_from_code(vk, 0, 0), expected, "{text}");
        }
        for (vk, expected) in [
            (0x08, Key::Backspace),
            (0x09, Key::Tab),
            (0x0d, Key::Return),
            (0x1b, Key::Escape),
            (0x23, Key::End),
            (0x24, Key::Home),
            (0x25, Key::LeftArrow),
            (0x26, Key::UpArrow),
            (0x27, Key::RightArrow),
            (0x28, Key::DownArrow),
            (0x2d, Key::Insert),
            (0x2e, Key::Delete),
        ] {
            assert_eq!(key_from_code(vk, 0, 0), expected);
        }
    }

    #[test]
    fn replacement_transaction_includes_deleted_buffered_typing() {
        let buffered = [
            Typed {
                key: Key::KeyA,
                shift: true,
            },
            Typed {
                key: Key::SemiColon,
                shift: false,
            },
            Typed {
                key: Key::Space,
                shift: false,
            },
        ];
        let suffix = engine::reading::<Windows>(&buffered, Language::English);
        assert_eq!(suffix, "A; ");
        for terminator in [None, Some(Key::Space)] {
            let inputs = replacement_inputs(2, "ש🙂", terminator, &suffix);
            let events: Vec<_> = inputs
                .iter()
                .map(|input| unsafe {
                    let key = input.u.ki();
                    assert_eq!(key.dwExtraInfo, RECAST_EVENT);
                    (key.wVk, key.wScan, key.dwFlags)
                })
                .collect();
            // The exact payload passed to the single SendInput call contains
            // every erased buffered character, with case and punctuation intact.
            let mut expected =
                [(VK_BACK as u16, 0, 0), (VK_BACK as u16, 0, KEYEVENTF_KEYUP)].repeat(5);
            for unit in "ש🙂"
                .encode_utf16()
                .chain(terminator.map(|_| u16::from(b' ')))
                .chain(suffix.encode_utf16())
            {
                expected.push((0, unit, KEYEVENTF_UNICODE));
                expected.push((0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
            }
            assert_eq!(events, expected);
        }
    }

    #[test]
    fn buffered_text_is_replayed_without_case_or_layout_sensitive_keys() {
        for suffix in ["Next", "nEXT", "שלום", "12:;?! "] {
            let inputs = replacement_inputs(0, "", None, suffix);
            let mut units = Vec::new();
            let mut deletions = 0;
            for input in inputs {
                let key = unsafe { input.u.ki() };
                if key.dwFlags & KEYEVENTF_KEYUP != 0 {
                    continue;
                }
                if key.wVk == VK_BACK as u16 {
                    deletions += 1;
                } else {
                    assert_eq!(key.wVk, 0);
                    assert_eq!(key.dwFlags, KEYEVENTF_UNICODE);
                    units.push(key.wScan);
                }
            }
            assert_eq!(deletions, suffix.chars().count());
            assert_eq!(String::from_utf16(&units).unwrap(), suffix);
        }
    }
}
