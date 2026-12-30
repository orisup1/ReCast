//! Passive, caret-anchored typing choices. No document text is fetched.
use super::*;
use cocoa::base::{id, nil};
use cocoa::foundation::{NSPoint, NSRect, NSSize, NSString};
use objc::{class, msg_send, sel, sel_impl};
use std::cell::{Cell, RefCell};
use std::sync::atomic::AtomicU64;

static EPOCH: AtomicU64 = AtomicU64::new(0);
static STOPPED: AtomicBool = AtomicBool::new(false);
thread_local! {
    static PANEL: Cell<id> = const { Cell::new(nil) };
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

pub(super) fn hide() {
    let ticket = EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
    dispatch::Queue::main().exec_async(move || {
        if EPOCH.load(Ordering::SeqCst) != ticket {
            return;
        }
        WATCH.with(|watch| {
            // Hiding also runs during acceptance; only the engine owns its choice.
            watch.borrow_mut().take();
        });
        PANEL.with(|panel| unsafe {
            if panel.get() != nil {
                let _: () = msg_send![panel.get(), orderOut: nil];
                PAGE.with(|page| page.borrow_mut().take());
                let _: () = msg_send![panel.get(), setContentView: nil];
            }
        });
    });
}

fn caret(focus: &Focus) -> Option<NSRect> {
    use core_foundation::{base::TCFType, string::CFString};
    // Some browser editors provide bounds only for nonempty ranges.
    let anchor = selected_range(focus).and_then(|selection| {
        preview_anchor(selection.location, |range| bounds_for_range(focus, range))
    });
    anchor.or_else(|| {
        // Single-line search controls (including Spotlight) may omit caret bounds.
        // Anchor below their actual field, never below an arbitrary window/document.
        let role = ax_attribute(focus, "AXRole")?
            .downcast::<CFString>()?
            .to_string();
        if !matches!(
            role.as_str(),
            "AXTextField" | "AXSearchField" | "AXComboBox"
        ) {
            return None;
        }
        let position = ax_attribute(focus, "AXPosition")?;
        let size = ax_attribute(focus, "AXSize")?;
        let mut point = NSPoint::new(0., 0.);
        let mut dimensions = NSSize::new(0., 0.);
        unsafe {
            if AXValueGetValue(
                position.as_CFTypeRef(),
                1,
                (&mut point as *mut NSPoint).cast(),
            ) == 0
                || AXValueGetValue(
                    size.as_CFTypeRef(),
                    2,
                    (&mut dimensions as *mut NSSize).cast(),
                ) == 0
            {
                return None;
            }
        }
        (point.x.is_finite()
            && point.y.is_finite()
            && dimensions.width > 0.
            && dimensions.width <= 1600.
            && dimensions.height > 0.
            && dimensions.height <= 120.)
            .then_some(NSRect::new(point, dimensions))
    })
}

fn preview_anchor<T>(
    caret: isize,
    mut bounds: impl FnMut(core_foundation_sys::base::CFRange) -> Option<T>,
) -> Option<T> {
    use core_foundation_sys::base::CFRange;
    bounds(CFRange {
        location: caret,
        length: 0,
    })
    .or_else(|| {
        if caret <= 0 {
            return None;
        }
        bounds(CFRange {
            location: caret - 1,
            length: 1,
        })
    })
}

pub(super) fn show(
    engine: Arc<Engine<Mac>>,
    generation: u64,
    choices: engine::Preview,
    reuse_anchor: bool,
) {
    if STOPPED.load(Ordering::Acquire) {
        return;
    }
    let ticket = EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
    // Already on the suggestion worker. Keep lookups serialized so rapid
    // taps can coalesce instead of racing one accessibility thread per tap.
    {
        let Some(focus) = engine.replacement_focus(generation).flatten() else {
            if EPOCH.load(Ordering::SeqCst) == ticket {
                engine.cancel_preview(generation);
            }
            return;
        };
        // No text or caret movement occurs while browsing. The first page
        // measures the anchor, subsequent taps reuse it until dismissal.
        let measured = if reuse_anchor { None } else { caret(&focus) };
        let spotlight = Mac::app_id(&focus).as_deref() == Some("com.apple.Spotlight");
        dispatch::Queue::main().exec_async(move || unsafe {
            if STOPPED.load(Ordering::Acquire) || EPOCH.load(Ordering::SeqCst) != ticket { return; }
            let valid = engine.replacement_valid_for(generation, &focus);
            if EPOCH.load(Ordering::SeqCst) != ticket { return; }
            if !valid { engine.cancel_preview(generation); return; }
            let anchor = if reuse_anchor {
                WATCH.with(|slot| slot.borrow().as_ref()
                    .filter(|watch| watch.generation == generation)
                    .map(|watch| watch.anchor))
            } else { measured };
            let Some(anchor) = anchor else { engine.cancel_preview(generation); return; };
            let screens: id = msg_send![class!(NSScreen), screens];
            let count: usize = msg_send![screens, count];
            if count == 0 { engine.cancel_preview(generation); return; }
            let first: id = msg_send![screens, objectAtIndex: 0usize];
            let primary: NSRect = msg_send![first, frame];
            let point = NSPoint::new(anchor.origin.x, primary.size.height - anchor.origin.y - anchor.size.height);
            let mut bounds: Option<NSRect> = None;
            for i in 0..count {
                let screen: id = msg_send![screens, objectAtIndex: i];
                let frame: NSRect = msg_send![screen, frame];
                if point.x >= frame.origin.x && point.x <= frame.origin.x + frame.size.width && point.y >= frame.origin.y && point.y <= frame.origin.y + frame.size.height {
                    bounds = Some(msg_send![screen, visibleFrame]); break;
                }
            }
            let Some(bounds) = bounds else { engine.cancel_preview(generation); return; };
            // Cycling keeps the same focus context; reuse its native observers.
            let watching = WATCH.with(|slot| {
                let mut slot = slot.borrow_mut();
                if !reuse_anchor {
                    *slot = watch(Arc::clone(&engine), generation, &focus, anchor);
                }
                slot.is_some()
            });
            if !watching { engine.cancel_preview(generation); return; }
            if !engine.preview_ready(generation, &choices) { return; }
            PANEL.with(|slot| {
                let mut panel = slot.get();
                if panel == nil {
                    panel = msg_send![class!(NSPanel), alloc];
                    panel = msg_send![panel, initWithContentRect: NSRect::new(NSPoint::new(0.,0.), NSSize::new(1.,STRIP_HEIGHT)) styleMask: 128u64 backing: 2u64 defer: false];
                    let _: () = msg_send![panel, setReleasedWhenClosed: false];
                    let _: () = msg_send![panel, setHidesOnDeactivate: true];
                    let _: () = msg_send![panel, setIgnoresMouseEvents: true];
                    let _: () = msg_send![panel, setHasShadow: true];
                    let clear: id = msg_send![class!(NSColor), clearColor];
                    let _: () = msg_send![panel, setOpaque: false];
                    let _: () = msg_send![panel, setBackgroundColor: clear];
                    let _: () = msg_send![panel, setAnimationBehavior: 2i64];
                    let _: () = msg_send![panel, setBecomesKeyOnlyIfNeeded: true];
                    slot.set(panel);
                }
                // Spotlight floats above ordinary panels. Match a popup menu's
                // level only there, keeping this nonactivating strip visible.
                extern "C" { fn CGWindowLevelForKey(key: u32) -> i32; }
                let level = if spotlight { i64::from(CGWindowLevelForKey(11)) } else { 3 };
                let _: () = msg_send![panel, setLevel: level];
                present_page(panel, choices, point, anchor.size.height, bounds);
                let visible: bool = msg_send![panel, isVisible];
                if !visible { let _: () = msg_send![panel, orderFrontRegardless]; }
            });
        });
    }
}

const STRIP_HEIGHT: f64 = 30.;

// Main thread only. The panel owns the content view, which owns these
// subviews. Discard the page before replacing or releasing the view.
struct Page {
    choices: engine::Preview,
    available: f64,
    width: f64,
    highlight: id,
    cells: Vec<NSRect>,
}

fn same_page(current: &engine::Preview, next: &engine::Preview) -> bool {
    current.page == next.page && current.pages == next.pages && current.words == next.words
}

unsafe fn present_page(
    panel: id,
    choices: engine::Preview,
    point: NSPoint,
    caret_height: f64,
    bounds: NSRect,
) {
    PAGE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let selected = choices.selected;
        if slot.as_ref().is_none_or(|page| {
            page.available != bounds.size.width || !same_page(&page.choices, &choices)
        }) {
            slot.take();
            *slot = Some(build_page(panel, choices, bounds.size.width));
        }
        let page = slot.as_mut().unwrap();
        // During a cycle only the selection changes. Keep the material,
        // labels, window and their positions intact between taps.
        let _: () = msg_send![page.highlight, setFrame: page.cells[selected]];
        let layer: id = msg_send![page.highlight, layer];
        let accent: id = msg_send![class!(NSColor), controlAccentColor];
        let tint: id = msg_send![accent, colorWithAlphaComponent: 0.20f64];
        let background: *const c_void = msg_send![tint, CGColor];
        let _: () = msg_send![layer, setBackgroundColor: background];
        let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
        let high_contrast: bool = msg_send![workspace, accessibilityDisplayShouldIncreaseContrast];
        let shapes: bool = msg_send![
            workspace,
            accessibilityDisplayShouldDifferentiateWithoutColor
        ];
        if high_contrast || shapes {
            let label: id = msg_send![class!(NSColor), labelColor];
            let border: *const c_void = msg_send![label, CGColor];
            let _: () = msg_send![layer, setBorderColor: border];
            let _: () = msg_send![layer, setBorderWidth: 1.5f64];
        } else {
            let _: () = msg_send![layer, setBorderWidth: 0.0f64];
        }
        let width = page.width;
        let x = point.x.clamp(
            bounds.origin.x,
            bounds.origin.x + (bounds.size.width - width).max(0.),
        );
        let y = strip_y(
            point.y,
            caret_height,
            STRIP_HEIGHT,
            bounds.origin.y,
            bounds.size.height,
        );
        let current: NSRect = msg_send![panel, frame];
        if current.origin.x != x
            || current.origin.y != y
            || current.size.width != width
            || current.size.height != STRIP_HEIGHT
        {
            let frame = NSRect::new(NSPoint::new(x, y), NSSize::new(width, STRIP_HEIGHT));
            let _: () = msg_send![panel, setFrame: frame display: true];
        }
    });
}

// Give short words their natural width. Divide only the space left over
// between longer labels so a short alternative never becomes just "…".
fn fit_widths(widths: &mut [f64], mut available: f64) {
    if widths.iter().sum::<f64>() <= available {
        return;
    }
    let mut sorted = widths.to_vec();
    sorted.sort_unstable_by(f64::total_cmp);
    for (i, width) in sorted.into_iter().enumerate() {
        let share = available / (widths.len() - i) as f64;
        if width > share {
            for w in widths {
                *w = w.min(share);
            }
            break;
        }
        available -= width;
    }
}

unsafe fn build_page(panel: id, choices: engine::Preview, available: f64) -> Page {
    let font: id = msg_send![class!(NSFont), systemFontOfSize: 13.0f64];
    let mut labels = Vec::with_capacity(choices.words.len());
    let mut widths = Vec::with_capacity(choices.words.len());
    let budget = (available - 6.).max(0.);
    for (index, choice) in choices.words.iter().enumerate() {
        let original = index + 1 == choices.words.len();
        let suffix = if original { "  (original)" } else { "" };
        let string = NSString::alloc(nil).init_str(&format!("\u{2068}{}\u{2069}{suffix}", choice));
        let label: id = msg_send![class!(NSTextField), labelWithString: string];
        let _: () = msg_send![label, setFont: font];
        let _: () = msg_send![label, setAlignment: super::TEXT_CENTER];
        let cell: id = msg_send![label, cell];
        // Middle truncation preserves the endings of words with shared prefixes.
        let _: () = msg_send![cell, setLineBreakMode: 5i64];
        let mut size: NSSize = msg_send![label, fittingSize];
        if original
            && (size.width + 16. > 200. || widths.iter().sum::<f64>() + size.width + 16. > budget)
        {
            // The unedited text is still visible at the caret. Keep the
            // original action recognizable even if its suffix would be cut.
            let title = if budget < 70. * choices.words.len() as f64 {
                "Keep"
            } else {
                "Original"
            };
            let short = NSString::alloc(nil).init_str(title);
            let _: () = msg_send![label, setStringValue: short];
            let _: () = msg_send![label, setAccessibilityLabel: string];
            let _: () = msg_send![short, release];
            size = msg_send![label, fittingSize];
        }
        let _: () = msg_send![string, release];
        // Give multi-word continuations room to differ in the middle. The
        // shared budget below still protects shorter neighbors on narrow screens.
        let limit = if !original && choice.contains(' ') {
            280.
        } else {
            200.
        };
        widths.push((size.width + 16.).clamp(36., limit));
        labels.push(label);
    }
    fit_widths(&mut widths, budget);
    let total: f64 = widths.iter().sum();
    let width = (total + 6.).ceil().min(available);
    let height = STRIP_HEIGHT;
    let view: id = msg_send![class!(NSVisualEffectView), alloc];
    let view: id =
        msg_send![view, initWithFrame: NSRect::new(NSPoint::new(0.,0.), NSSize::new(width,height))];
    // A passive panel never becomes key. Keep its menu material active.
    let _: () = msg_send![view, setMaterial: 5i64];
    let _: () = msg_send![view, setState: 1i64];
    let _: () = msg_send![view, setWantsLayer: true];
    let layer: id = msg_send![view, layer];
    let _: () = msg_send![layer, setCornerRadius: 8.0f64];
    let _: () = msg_send![layer, setMasksToBounds: true];
    let mut left = (width - total) / 2.;
    let highlight: id = msg_send![class!(NSView), new];
    let _: () = msg_send![highlight, setWantsLayer: true];
    let layer: id = msg_send![highlight, layer];
    let _: () = msg_send![layer, setCornerRadius: 6.0f64];
    let _: () = msg_send![view, addSubview: highlight];
    let _: () = msg_send![highlight, release];
    let mut cells = Vec::with_capacity(labels.len());
    for (label, cell_width) in labels.into_iter().zip(widths) {
        let frame = NSRect::new(
            NSPoint::new(left, 3.),
            NSSize::new((cell_width - 2.).max(0.), STRIP_HEIGHT - 6.),
        );
        cells.push(frame);
        let _: () = msg_send![label, setFrame: NSRect::new(NSPoint::new(left + 5.,6.), NSSize::new((cell_width - 12.).max(0.),18.))];
        let _: () = msg_send![view, addSubview: label];
        left += cell_width;
    }
    let _: () = msg_send![panel, setContentView: view];
    let _: () = msg_send![view, release];
    Page {
        choices,
        available,
        width,
        highlight,
        cells,
    }
}

fn strip_y(
    caret_bottom: f64,
    caret_height: f64,
    height: f64,
    bottom: f64,
    screen_height: f64,
) -> f64 {
    let below = caret_bottom - height - 4.;
    let preferred = if below >= bottom {
        below
    } else {
        caret_bottom + caret_height + 4.
    };
    preferred.clamp(bottom, (bottom + screen_height - height).max(bottom))
}

#[cfg(test)]
mod tests {
    use super::{engine::Preview, preview_anchor, same_page, strip_y, STRIP_HEIGHT};

    #[test]
    fn compact_pages_shorten_long_labels_before_short_words() {
        let mut widths = [130., 200., 160., 42., 66.];
        super::fit_widths(&mut widths, 354.);
        assert_eq!(widths, [82., 82., 82., 42., 66.]);
        let before = widths;
        super::fit_widths(&mut widths, 900.);
        assert_eq!(widths, before);
        super::fit_widths(&mut widths, 0.);
        assert_eq!(widths, [0.; 5]);
    }

    #[test]
    fn cycling_only_moves_the_highlight_within_the_same_page() {
        let mut page = Preview {
            words: vec!["keyboard".into(), "keyb".into()],
            selected: 0,
            page: 0,
            pages: 2,
        };
        let next = Preview {
            words: page.words.clone(),
            selected: 1,
            page: 0,
            pages: 2,
        };
        assert!(same_page(&page, &next));
        page.page = 1;
        assert!(!same_page(&page, &next));
        page.page = 0;
        page.pages = 1;
        assert!(!same_page(&page, &next));
        page.pages = 2;
        page.words[0] = "keys".into();
        assert!(!same_page(&page, &next));
    }

    #[test]
    fn preview_uses_last_typed_character_when_caret_bounds_are_missing() {
        assert_eq!(
            preview_anchor(0, |range| {
                assert_eq!(range.length, 0);
                None::<()>
            }),
            None
        );
        assert_eq!(
            preview_anchor(7, |range| (range.length == 1).then_some(range.location)),
            Some(6)
        );
        assert_eq!(preview_anchor(7, |range| Some(range.location)), Some(7));
    }

    #[test]
    fn strip_avoids_caret_at_screen_edges() {
        assert_eq!(strip_y(300., 18., STRIP_HEIGHT, 0., 800.), 266.);
        assert_eq!(strip_y(20., 18., STRIP_HEIGHT, 0., 800.), 42.);
        assert_eq!(strip_y(-780., 18., STRIP_HEIGHT, -800., 800.), -758.);
        assert_eq!(strip_y(20., 18., STRIP_HEIGHT, 0., 50.), 20.);
    }
}

// Native focus notifications cancel without a timer or document polling.
struct Watch {
    anchor: NSRect,
    generation: u64,
    observer: *const c_void,
    context: *mut Arc<Engine<Mac>>,
    workspace: id,
}
thread_local! { static WATCH: std::cell::RefCell<Option<Watch>> = const { std::cell::RefCell::new(None) }; }
extern "C" {
    fn AXObserverCreate(
        pid: i32,
        callback: unsafe extern "C" fn(*const c_void, *const c_void, *const c_void, *mut c_void),
        observer: *mut *const c_void,
    ) -> i32;
    fn AXObserverAddNotification(
        observer: *const c_void,
        element: *const c_void,
        notification: *const c_void,
        context: *mut c_void,
    ) -> i32;
    fn AXObserverGetRunLoopSource(
        observer: *const c_void,
    ) -> core_foundation_sys::runloop::CFRunLoopSourceRef;
    fn AXUIElementCreateApplication(pid: i32) -> *const c_void;
}
unsafe extern "C" fn changed(
    _: *const c_void,
    _: *const c_void,
    _: *const c_void,
    context: *mut c_void,
) {
    let engine = &*context.cast::<Arc<Engine<Mac>>>();
    engine.forget_everything();
}
impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            use core_foundation_sys::runloop::*;
            let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
            let center: id = msg_send![workspace, notificationCenter];
            let _: () = msg_send![center, removeObserver: self.workspace];
            let _: () = msg_send![self.workspace, release];
            if !self.observer.is_null() {
                CFRunLoopRemoveSource(
                    CFRunLoopGetMain(),
                    AXObserverGetRunLoopSource(self.observer),
                    kCFRunLoopCommonModes,
                );
                CFRelease(self.observer);
            }
            drop(Box::from_raw(self.context));
        }
    }
}
extern "C" fn application_changed(this: &objc::runtime::Object, _: objc::runtime::Sel, _: id) {
    unsafe {
        let context = *this.get_ivar::<*mut c_void>("context");
        (&*context.cast::<Arc<Engine<Mac>>>()).forget_everything();
    }
}
fn workspace_observer_class() -> &'static objc::runtime::Class {
    static CLASS: OnceLock<&'static objc::runtime::Class> = OnceLock::new();
    CLASS.get_or_init(|| {
        let mut class =
            objc::declare::ClassDecl::new("ReCastCandidateFocusObserver", class!(NSObject))
                .expect("unique candidate observer class");
        class.add_ivar::<*mut c_void>("context");
        unsafe {
            class.add_method(
                sel!(applicationChanged:),
                application_changed
                    as extern "C" fn(&objc::runtime::Object, objc::runtime::Sel, id),
            );
        }
        class.register()
    })
}
fn watch(
    engine: Arc<Engine<Mac>>,
    generation: u64,
    focus: &Focus,
    anchor: NSRect,
) -> Option<Watch> {
    use core_foundation::{base::TCFType, string::CFString};
    use core_foundation_sys::runloop::*;
    unsafe {
        let mut pid = 0;
        if AXUIElementGetPid(focus.0, &mut pid) != 0 {
            return None;
        }
        let mut observer = std::ptr::null();
        if AXObserverCreate(pid, changed, &mut observer) != 0 {
            observer = std::ptr::null();
        }
        let context = Box::into_raw(Box::new(engine));
        let target: id = msg_send![workspace_observer_class(), new];
        (*target).set_ivar("context", context.cast::<c_void>());
        let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
        let center: id = msg_send![workspace, notificationCenter];
        let name = NSString::alloc(nil).init_str("NSWorkspaceDidActivateApplicationNotification");
        let _: () = msg_send![center, addObserver: target selector: sel!(applicationChanged:) name: name object: nil];
        let _: () = msg_send![name, release];
        let watch = Watch {
            anchor,
            generation,
            observer,
            context,
            workspace: target,
        };
        let app = AXUIElementCreateApplication(pid);
        if !app.is_null() && !observer.is_null() {
            for name in [
                "AXFocusedUIElementChanged",
                "AXApplicationDeactivated",
                "AXFocusedWindowChanged",
            ] {
                let name = CFString::new(name);
                let _ = AXObserverAddNotification(
                    observer,
                    app,
                    name.as_concrete_TypeRef().cast(),
                    context.cast(),
                ) == 0;
            }
        }
        if !app.is_null() {
            CFRelease(app);
        }
        if !observer.is_null() {
            CFRunLoopAddSource(
                CFRunLoopGetMain(),
                AXObserverGetRunLoopSource(observer),
                kCFRunLoopCommonModes,
            );
        }
        Some(watch)
    }
}

/// Called on the main thread after the event loop exits. Invalidate queued work first.
pub(super) fn shutdown() {
    STOPPED.store(true, Ordering::Release);
    EPOCH.fetch_add(1, Ordering::SeqCst);
    WATCH.with(|watch| {
        watch.borrow_mut().take();
    });
    PAGE.with(|page| page.borrow_mut().take());
    PANEL.with(|slot| unsafe {
        let panel = slot.replace(nil);
        if panel != nil {
            let _: () = msg_send![panel, close];
            let _: () = msg_send![panel, release];
        }
    });
}
