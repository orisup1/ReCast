//! Nonactivating, click-through layered window in UI Automation screen pixels.
use super::{Focus, Platform, Windows};
use crate::platform::engine::Feedback;
use crate::platform::windows_selection;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use winapi::shared::windef::HWND;
use winapi::um::libloaderapi::GetModuleHandleW;
use winapi::um::wingdi::{CreateRoundRectRgn, CreateSolidBrush, DeleteObject};
use winapi::um::winuser::*;

static EPOCH: AtomicU64 = AtomicU64::new(0);

pub(super) fn cancel() {
    EPOCH.fetch_add(1, Ordering::Relaxed);
}

static FADING: AtomicU64 = AtomicU64::new(0);

pub(super) fn fade() {
    FADING.store(EPOCH.load(Ordering::Acquire), Ordering::Release);
}

pub(super) fn show(focus: Focus, feedback: Feedback) {
    let ticket = EPOCH.fetch_add(1, Ordering::AcqRel) + 1;
    let requested = Instant::now();
    // UIA and the window's message pump must never delay keyboard delivery.
    let _ = std::thread::Builder::new()
        .name("correction-tint".into())
        .spawn(move || {
            let current =
                || EPOCH.load(Ordering::Acquire) == ticket && Windows::focus() == Some(focus);
            let fading = || FADING.load(Ordering::Acquire) == ticket;
            let fresh =
                || !fading() && requested.elapsed() < Duration::from_millis(200) && current();
            if !fresh() {
                return;
            }
            if let Some(p) = &feedback.preview {
                if !windows_selection::undo_matches(focus, p.start, &p.expected) {
                    return;
                }
            }
            let mut rects = Vec::new();
            for span in &feedback.ranges {
                if !fresh() {
                    return;
                }
                let Ok(start) = i32::try_from(span.start) else {
                    return;
                };
                let Some([x, y, w, h]) = windows_selection::word_bounds(focus, start, &span.text)
                else {
                    continue;
                };
                if [x, y, w, h].iter().all(|v| v.is_finite())
                    && (2.0..=200.0).contains(&h)
                    && (2.0..=2400.0).contains(&w)
                    && w <= span.text.chars().count() as f64 * h * 1.5
                {
                    rects.push([
                        x.round() as i32,
                        y.round() as i32,
                        w.ceil() as i32,
                        h.ceil() as i32,
                    ]);
                }
            }
            if !rects.is_empty() && fresh() && !feedback.remaining().is_zero() {
                unsafe { animate(&rects, &feedback, current, fading) };
            }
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

unsafe fn tint([x, y, w, h]: [i32; 4], undo: bool) -> HWND {
    static CLASSES: [OnceLock<u16>; 2] = [OnceLock::new(), OnceLock::new()];
    let instance = GetModuleHandleW(null());
    let atom = *CLASSES[undo as usize].get_or_init(|| {
        let name: Vec<_> = format!("ReCastCorrectionTint{}\0", undo)
            .encode_utf16()
            .collect();
        let mut class: WNDCLASSW = std::mem::zeroed();
        class.lpfnWndProc = Some(DefWindowProcW);
        class.hInstance = instance;
        class.lpszClassName = name.as_ptr();
        class.hbrBackground = CreateSolidBrush(if undo { 0x0026adff } else { 0x00a4c645 });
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
        return null_mut();
    }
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
        return null_mut();
    }
    let region = CreateRoundRectRgn(0, 0, w + 5, h + 1, 8, 8);
    if !region.is_null() && SetWindowRgn(window, region, 0) == 0 {
        DeleteObject(region.cast());
    }
    window
}

unsafe fn label_window(window: HWND, [x, y, w, h]: [i32; 4], label: &str, preview: bool) -> HWND {
    let class: Vec<_> = "STATIC\0".encode_utf16().collect();
    let title: Vec<_> = label.encode_utf16().chain(Some(0)).collect();
    let width = if preview {
        let mut size = std::mem::zeroed();
        let dc = GetDC(window);
        if dc.is_null() {
            return null_mut();
        }
        let measured = winapi::um::wingdi::GetTextExtentPoint32W(
            dc,
            title.as_ptr(),
            title.len() as i32 - 1,
            &mut size,
        );
        ReleaseDC(window, dc);
        if measured == 0 {
            return null_mut();
        }
        (size.cx + 14).clamp(32, 480)
    } else {
        30
    };
    let mut left = if label == "HE" {
        x
    } else {
        x.saturating_add(w - width)
    };
    let mut top = y.saturating_add(h + 3);
    let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(monitor, &mut info) != 0 {
        let bounds = info.rcWork;
        left = left.clamp(
            bounds.left,
            bounds.right.saturating_sub(width).max(bounds.left),
        );
        if top.saturating_add(20) > bounds.bottom {
            top = y.saturating_sub(23);
            if top < bounds.top {
                return null_mut();
            }
        }
    }
    CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        class.as_ptr(),
        title.as_ptr(),
        WS_POPUP | SS_CENTER | SS_CENTERIMAGE | SS_NOPREFIX,
        left,
        top,
        width,
        20,
        null_mut(),
        null_mut(),
        GetModuleHandleW(null()),
        null_mut(),
    )
}

unsafe fn animate(
    rects: &[[i32; 4]],
    feedback: &Feedback,
    current: impl Fn() -> bool,
    fading: impl Fn() -> bool,
) {
    // UIA reports physical screen pixels. All spans share one pump and clock.
    SetThreadDpiAwarenessContext(-4isize as _);
    let mut windows = Vec::new();
    let label = feedback
        .preview
        .as_ref()
        .map(|p| p.original.as_str())
        .or_else(|| feedback.badge());
    for &rect in rects {
        let window = tint(rect, feedback.undo);
        if window.is_null() {
            continue;
        }
        if windows.is_empty() {
            if let Some(label) = label {
                let badge = label_window(window, rect, label, feedback.preview.is_some());
                if !badge.is_null() {
                    windows.push((badge, true));
                }
            }
        }
        windows.push((window, false));
    }
    if windows.is_empty() {
        return;
    }
    for &(window, _) in &windows {
        if SetLayeredWindowAttributes(window, 0, 0, LWA_ALPHA) != 0 {
            ShowWindow(window, SW_SHOWNOACTIVATE);
        }
    }
    let mut animate: i32 = 1;
    SystemParametersInfoW(
        SPI_GETCLIENTAREAANIMATION,
        0,
        (&mut animate as *mut i32).cast(),
        0,
    );
    let duration = feedback.remaining().as_millis();
    let start = Instant::now();
    let mut msg: MSG = std::mem::zeroed();
    let mut fade_start = None;
    while current() {
        let ms = start.elapsed().as_millis();
        if ms >= duration {
            break;
        }
        let fade = if fading() {
            let elapsed = ms - *fade_start.get_or_insert(ms);
            if animate == 0 || elapsed >= 64 {
                break;
            }
            64 - elapsed
        } else {
            64
        };
        // Freeze the underlying ramp so resumed typing cannot brighten
        // a tint that was still fading in.
        let ms = fade_start.unwrap_or(ms);
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
            DispatchMessageW(&msg);
        }
        for &(window, badge) in &windows {
            let lifetime = if badge { duration.min(600) } else { duration };
            let alpha = if ms >= lifetime {
                0
            } else if animate == 0 {
                61
            } else {
                opacity(ms * 650 / lifetime)
            };
            let alpha = (alpha as u128 * fade / 64) as u8;
            SetLayeredWindowAttributes(window, 0, if badge { alpha * 4 } else { alpha }, LWA_ALPHA);
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    for (window, _) in windows {
        DestroyWindow(window);
    }
}

#[test]
fn tint_reaches_only_twenty_four_percent_then_fades() {
    assert_eq!([0, 78, 286, 468, 650].map(opacity), [0, 61, 61, 31, 0]);
}
