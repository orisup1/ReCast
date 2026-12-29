//! Click-through feedback over a verified edit. AX coordinates are in screen
//! points from the primary display's top left, AppKit uses its bottom left.
use super::{bounds_for_range, secure_input_active, Focus, Mac, Platform};
use crate::platform::engine::Feedback;
use cocoa::base::{id, nil};
use cocoa::foundation::NSAutoreleasePool;
use cocoa::foundation::{NSArray, NSPoint, NSRect, NSSize, NSString};
use core_foundation_sys::base::CFRange;
use dispatch::{Queue, QueuePriority};
use objc::{class, msg_send, sel, sel_impl};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const DURATION: Duration = Duration::from_millis(650);
static EPOCH: AtomicU64 = AtomicU64::new(0);
thread_local! { static PANELS: Cell<[id; 2]> = const { Cell::new([nil; 2]) }; }

fn word_range(start: isize, text: &str) -> Option<CFRange> {
    let (prefix, word) = crate::platform::correction_word(text)?;
    let location = start.checked_add(prefix.encode_utf16().count() as isize)?;
    let length = word.encode_utf16().count() as isize;
    location.checked_add(length)?;
    (start >= 0).then_some(CFRange { location, length })
}

// The engine serializes edits. Retire the old panel even when this edit
// is an undo or the next field cannot supply bounds.
pub(super) fn begin_edit() {
    EPOCH.fetch_add(1, Ordering::Relaxed);
    Queue::main().exec_async(close);
}

pub(super) fn show(focus: Focus, start: isize, text: &str, feedback: Feedback) {
    let Some(range) = word_range(start, text) else {
        return;
    };
    let ticket = EPOCH.load(Ordering::Relaxed);
    let current = move || EPOCH.load(Ordering::Relaxed) == ticket;
    let requested = Instant::now();
    // Do not hold up input replay for any extra accessibility round trips.
    Queue::global(QueuePriority::Default).exec_async(move || {
        if !current() || secure_input_active() {
            return;
        }
        let Some(rect) = bounds_for_range(&focus, range) else {
            return;
        };
        if !usable(rect, range.length)
            || Mac::focus_for_replacement(&focus).as_ref() != Some(&focus)
        {
            return;
        }
        let spotlight = Mac::app_id(&focus).as_deref() == Some("com.apple.Spotlight");
        Queue::main().exec_async(move || unsafe {
            if !current()
                || requested.elapsed() > Duration::from_millis(200)
                || secure_input_active()
            {
                return;
            }
            present(rect, spotlight, feedback);
            Queue::main().exec_after(DURATION, move || {
                if current() {
                    close();
                }
            });
        });
    });
}

fn usable(rect: NSRect, units: isize) -> bool {
    // Reject caret-sized answers and editors returning the whole field.
    let width = rect.size.width;
    let height = rect.size.height;
    rect.origin.x.is_finite()
        && rect.origin.y.is_finite()
        && (2.0..=100.0).contains(&height)
        && width >= 2.
        && width <= (units as f64 * height * 1.5).min(1200.)
}

// Called from the main run loop on navigation, clicks and shutdown.
pub(super) fn hide() {
    EPOCH.fetch_add(1, Ordering::Relaxed);
    close();
}

fn close() {
    PANELS.with(|slot| unsafe {
        for panel in slot.replace([nil; 2]) {
            if panel != nil {
                let _: () = msg_send![panel, close];
                let _: () = msg_send![panel, release];
            }
        }
    });
}

unsafe fn present(rect: NSRect, spotlight: bool, feedback: Feedback) {
    let screens: id = msg_send![class!(NSScreen), screens];
    let first: id = msg_send![screens, firstObject];
    if first == nil {
        return;
    }
    let primary: NSRect = msg_send![first, frame];
    let frame = NSRect::new(
        NSPoint::new(
            rect.origin.x - 2.,
            primary.size.height - rect.origin.y - rect.size.height,
        ),
        NSSize::new(rect.size.width + 4., rect.size.height),
    );
    let tint = panel_for(frame, spotlight, feedback.undo, None);
    let badge = feedback.badge().map_or(nil, |label| {
        let count: usize = msg_send![screens, count];
        for index in 0..count {
            let screen: id = msg_send![screens, objectAtIndex: index];
            let visible: NSRect = msg_send![screen, visibleFrame];
            if let Some(rect) = badge_frame(frame, visible, label) {
                return panel_for(rect, spotlight, false, Some(label));
            }
        }
        nil
    });
    PANELS.with(|slot| slot.set([tint, badge]));
}

// AppKit displays can have negative origins. Stay on the edited word's
// display, clear of the Dock, menu bar, and the word itself.
fn badge_frame(frame: NSRect, screen: NSRect, label: &str) -> Option<NSRect> {
    let left = screen.origin.x;
    let bottom = screen.origin.y;
    let right = left + screen.size.width;
    let top = bottom + screen.size.height;
    let center_x = frame.origin.x + frame.size.width / 2.;
    let center_y = frame.origin.y + frame.size.height / 2.;
    if !(left..right).contains(&center_x)
        || !(bottom..top).contains(&center_y)
        || screen.size.width < 28.
    {
        return None;
    }
    let x = if label == "HE" {
        frame.origin.x
    } else {
        frame.origin.x + frame.size.width - 28.
    };
    let below = frame.origin.y - 21.;
    let y = if below >= bottom {
        below
    } else {
        frame.origin.y + frame.size.height + 3.
    };
    (y + 18. <= top).then(|| {
        NSRect::new(
            NSPoint::new(x.clamp(left, right - 28.), y),
            NSSize::new(28., 18.),
        )
    })
}

unsafe fn panel_for(frame: NSRect, spotlight: bool, undo: bool, badge: Option<&str>) -> id {
    // Borderless NSWindowStyleMaskNonactivatingPanel, like the candidate strip.
    let panel: id = msg_send![class!(NSPanel), alloc];
    let panel: id =
        msg_send![panel, initWithContentRect: frame styleMask: 128u64 backing: 2u64 defer: false];
    if panel == nil {
        return nil;
    }
    let _: () = msg_send![panel, setReleasedWhenClosed: false];
    let _: () = msg_send![panel, setIgnoresMouseEvents: true];
    let _: () = msg_send![panel, setHasShadow: false];
    let _: () = msg_send![panel, setOpaque: false];
    let clear: id = msg_send![class!(NSColor), clearColor];
    let _: () = msg_send![panel, setBackgroundColor: clear];
    let _: () = msg_send![panel, setAnimationBehavior: 2i64];
    extern "C" {
        fn CGWindowLevelForKey(key: u32) -> i32;
    }
    let level = if spotlight {
        i64::from(CGWindowLevelForKey(11))
    } else {
        3
    };
    let _: () = msg_send![panel, setLevel: level];
    let view: id = msg_send![panel, contentView];
    let _: () = msg_send![view, setWantsLayer: true];
    let layer: id = msg_send![view, layer];
    let color: id = if let Some(label) = badge {
        let string = NSString::alloc(nil).init_str(label).autorelease();
        let field: id = msg_send![class!(NSTextField), labelWithString: string];
        let font: id = msg_send![class!(NSFont), boldSystemFontOfSize: 11.0f64];
        let white: id = msg_send![class!(NSColor), whiteColor];
        let _: () = msg_send![field, setFont: font];
        let _: () = msg_send![field, setTextColor: white];
        let _: () = msg_send![field, setAlignment: super::TEXT_CENTER];
        let _: () =
            msg_send![field, setFrame: NSRect::new(NSPoint::new(0.,1.), NSSize::new(28.,16.))];
        let _: () = msg_send![view, addSubview: field];
        msg_send![class!(NSColor), colorWithWhite: 0.18f64 alpha: 0.88f64]
    } else if undo {
        msg_send![class!(NSColor), colorWithSRGBRed: 1.0f64 green: 0.68f64 blue: 0.15f64 alpha: 0.26f64]
    } else {
        msg_send![class!(NSColor), colorWithSRGBRed: 0.27f64 green: 0.776f64 blue: 0.643f64 alpha: 0.24f64]
    };
    let background: id = msg_send![color, CGColor];
    let _: () = msg_send![layer, setBackgroundColor: background];
    let _: () = msg_send![layer, setCornerRadius: 4.0f64];
    let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
    let reduce_motion: bool = msg_send![workspace, accessibilityDisplayShouldReduceMotion];
    let differentiate: bool = msg_send![
        workspace,
        accessibilityDisplayShouldDifferentiateWithoutColor
    ];
    if badge.is_none() && differentiate {
        // Use a square outline on restoration and rounded corners on a fix.
        let outline: id = msg_send![class!(NSColor), labelColor];
        let border: id = msg_send![outline, CGColor];
        let _: () = msg_send![layer, setBorderColor: border];
        let _: () = msg_send![layer, setBorderWidth: 1.0f64];
        let radius = if undo { 0.0f64 } else { 6.0f64 };
        let _: () = msg_send![layer, setCornerRadius: radius];
    }
    if reduce_motion {
        let _: () = msg_send![panel, orderFrontRegardless];
        return panel;
    }
    let _: () = msg_send![layer, setOpacity: 0.0f32];
    let opacity = NSString::alloc(nil).init_str("opacity").autorelease();
    let fade: id = msg_send![class!(CAKeyframeAnimation), animationWithKeyPath: opacity];
    let numbers = |values: [f64; 4]| {
        NSArray::arrayWithObjects(
            nil,
            &values.map(|v| -> id { msg_send![class!(NSNumber), numberWithDouble: v] }),
        )
    };
    let _: () = msg_send![fade, setValues: numbers([0., 1., 1., 0.])];
    let _: () = msg_send![fade, setKeyTimes: numbers([0., 0.12, 0.44, 1.])];
    let seconds = if badge.is_some() {
        0.6
    } else {
        DURATION.as_secs_f64()
    };
    let _: () = msg_send![fade, setDuration: seconds];
    let _: () = msg_send![layer, addAnimation: fade forKey: opacity];
    let _: () = msg_send![panel, orderFrontRegardless];
    panel
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_stays_on_its_own_display_and_above_a_low_word() {
        let screen = NSRect::new(NSPoint::new(-900., -800.), NSSize::new(900., 760.));
        let word = |x, y| NSRect::new(NSPoint::new(x, y), NSSize::new(18., 20.));
        let left = badge_frame(word(-902., -798.), screen, "EN").unwrap();
        assert_eq!((left.origin.x, left.origin.y), (-900., -775.));
        let right = badge_frame(word(-17., -100.), screen, "HE").unwrap();
        assert_eq!((right.origin.x, right.origin.y), (-28., -121.));
        assert!(badge_frame(word(50., 100.), screen, "HE").is_none());
    }

    #[test]
    fn tint_uses_utf16_and_preserves_internal_separators() {
        for (text, start, length) in [
            ("“receive,”", 11, 7),
            ("🙂[שלום]!", 13, 4),
            ("don't", 10, 5),
            ("could not", 10, 9),
        ] {
            let range = word_range(10, text).unwrap();
            assert_eq!((range.location, range.length), (start, length));
        }
        assert!(word_range(0, "?!").is_none());
        assert!(word_range(-1, "word").is_none());
        assert!(word_range(isize::MAX, "word").is_none());
    }

    #[test]
    fn ignore_caret_or_field_sized_rectangles() {
        let rect = |width| NSRect::new(NSPoint::new(-100., 90.), NSSize::new(width, 20.));
        assert!(usable(rect(45.), 4));
        for width in [0., 1., 500., f64::NAN] {
            assert!(!usable(rect(width), 4));
        }
    }
}
