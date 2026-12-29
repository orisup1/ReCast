//! Nonactivating, click-through layered window in UI Automation screen pixels.
use super::{Focus, Platform, Windows};
use crate::platform::engine::Feedback;
use crate::platform::{correction_word, windows_selection};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use winapi::um::libloaderapi::GetModuleHandleW;
use winapi::um::wingdi::{CreateRoundRectRgn, CreateSolidBrush, DeleteObject};
use winapi::um::winuser::*;

static EPOCH: AtomicU64 = AtomicU64::new(0);

pub(super) fn cancel() {
    EPOCH.fetch_add(1, Ordering::Relaxed);
}

pub(super) fn show(focus: Focus, start: isize, text: &str, feedback: Feedback) {
    let Some((prefix, word)) = correction_word(text) else {
        return;
    };
    let start = start as i32 + prefix.encode_utf16().count() as i32;
    let word = word.to_owned();
    let ticket = EPOCH.load(Ordering::Relaxed);
    let requested = Instant::now();
    // UIA and the window's message pump must never delay keyboard delivery.
    let _ = std::thread::Builder::new()
        .name("correction-tint".into())
        .spawn(move || {
            let current =
                || EPOCH.load(Ordering::Relaxed) == ticket && Windows::focus() == Some(focus);
            if !current() {
                return;
            }
            let Some([x, y, w, h]) = windows_selection::word_bounds(focus, start, &word) else {
                return;
            };
            if ![x, y, w, h].iter().all(|v| v.is_finite())
                || !(2.0..=200.0).contains(&h)
                || !(2.0..=2400.0).contains(&w)
                || w > word.chars().count() as f64 * h * 1.5
                || requested.elapsed() > Duration::from_millis(200)
                || !current()
            {
                return;
            }
            unsafe {
                animate(
                    x.round() as i32,
                    y.round() as i32,
                    w.ceil() as i32,
                    h.ceil() as i32,
                    feedback,
                    current,
                )
            };
        });
}

fn opacity(ms: u128) -> u8 {
    let gain = match ms {
        0..78 => ms as f64 / 78.,
        78..286 => 1.,
        _ => 650u128.saturating_sub(ms) as f64 / 364.,
    };
    (61. * gain).round() as u8
}

unsafe fn animate(x: i32, y: i32, w: i32, h: i32, feedback: Feedback, current: impl Fn() -> bool) {
    static CLASSES: [OnceLock<u16>; 2] = [OnceLock::new(), OnceLock::new()];
    let instance = GetModuleHandleW(null());
    let atom = *CLASSES[feedback.undo as usize].get_or_init(|| {
        let name: Vec<_> = format!("ReCastCorrectionTint{}\0", feedback.undo)
            .encode_utf16()
            .collect();
        let mut class: WNDCLASSW = std::mem::zeroed();
        class.lpfnWndProc = Some(DefWindowProcW);
        class.hInstance = instance;
        class.lpszClassName = name.as_ptr();
        class.hbrBackground = CreateSolidBrush(if feedback.undo {
            0x0026adff
        } else {
            0x00a4c645
        });
        if class.hbrBackground.is_null() {
            return 0;
        }
        let atom = RegisterClassW(&class);
        if atom == 0 {
            DeleteObject(class.hbrBackground.cast());
        }
        atom
    });
    if atom == 0 {
        return;
    }
    // UIA returns physical screen pixels. This thread owns only this window.
    SetThreadDpiAwarenessContext(-4isize as _);
    let window = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        atom as usize as _,
        null(),
        WS_POPUP,
        x.saturating_sub(2),
        y,
        w + 4,
        h,
        null_mut(),
        null_mut(),
        instance,
        null_mut(),
    );
    if window.is_null() {
        return;
    }
    let region = CreateRoundRectRgn(0, 0, w + 5, h + 1, 8, 8);
    if !region.is_null() && SetWindowRgn(window, region, 0) == 0 {
        DeleteObject(region.cast());
    }
    if SetLayeredWindowAttributes(window, 0, 0, LWA_ALPHA) != 0 {
        ShowWindow(window, SW_SHOWNOACTIVATE);
        let badge = feedback.badge().map_or(null_mut(), |label| {
            let class: Vec<_> = "STATIC\0".encode_utf16().collect();
            let title: Vec<_> = label.encode_utf16().chain(Some(0)).collect();
            let mut left = if label == "HE" {
                x
            } else {
                x.saturating_add(w - 30)
            };
            let mut top = y.saturating_add(h + 3);
            let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) != 0 {
                let bounds = info.rcWork;
                left = left.clamp(
                    bounds.left,
                    bounds.right.saturating_sub(30).max(bounds.left),
                );
                if top.saturating_add(20) > bounds.bottom {
                    top = y.saturating_sub(23);
                    if top < bounds.top {
                        return null_mut();
                    }
                }
            }
            let badge = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP | SS_CENTER | SS_CENTERIMAGE,
                left,
                top,
                30,
                20,
                null_mut(),
                null_mut(),
                instance,
                null_mut(),
            );
            if !badge.is_null() {
                SetLayeredWindowAttributes(badge, 0, 0, LWA_ALPHA);
                ShowWindow(badge, SW_SHOWNOACTIVATE);
            }
            badge
        });
        let mut animate: i32 = 1;
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut animate as *mut i32).cast(),
            0,
        );
        let start = Instant::now();
        let mut msg: MSG = std::mem::zeroed();
        while current() && start.elapsed().as_millis() < 650 {
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            let ms = start.elapsed().as_millis();
            let alpha = |elapsed| {
                if animate != 0 {
                    opacity(elapsed)
                } else if elapsed < 650 {
                    61
                } else {
                    0
                }
            };
            SetLayeredWindowAttributes(window, 0, alpha(ms), LWA_ALPHA);
            if !badge.is_null() {
                SetLayeredWindowAttributes(badge, 0, alpha(ms * 650 / 600) * 4, LWA_ALPHA);
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        if !badge.is_null() {
            DestroyWindow(badge);
        }
    }
    DestroyWindow(window);
}

#[test]
fn tint_reaches_only_twenty_four_percent_then_fades() {
    assert_eq!([0, 78, 286, 468, 650].map(opacity), [0, 61, 61, 31, 0]);
}
