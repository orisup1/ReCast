//! Test binary only. Count allocation calls on the capture thread without
//! including asynchronous search, editor mutation, or the test harness.
use super::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Instrumented;
#[global_allocator]
static ALLOCATOR: Instrumented = Instrumented;

thread_local! {
    static COUNT: Cell<Option<usize>> = const { Cell::new(None) };
}

fn count() {
    let _ = COUNT.try_with(|cell| {
        if let Some(n) = cell.get() {
            cell.set(Some(n.saturating_add(1)));
        }
    });
}

// SAFETY: all requests, alignments and pointers are forwarded unchanged to
// System. The counter is a const-initialized scalar with no destructor,
// allocation, lock or panicking access (including during thread teardown).
unsafe impl GlobalAlloc for Instrumented {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[test]
#[ignore = "run alone with --nocapture to measure synthetic capture"]
fn benchmark_capture_allocations() {
    let s = Session::new();
    let mut samples = [Vec::new(), Vec::new()];
    // Freeze event time so the speculative worker never starts on a letter.
    let timestamp = SystemTime::now();
    for iteration in 0..=500 {
        for key in "keyboard ".chars() {
            COUNT.set(Some(0));
            let start = Instant::now();
            s.engine.key_event(key, true, timestamp);
            let elapsed = start.elapsed();
            let allocations = COUNT.replace(None).unwrap();
            if iteration != 0 {
                samples[usize::from(key == ' ')].push((elapsed, allocations));
            }
            s.engine.injector.text.lock().unwrap().push(key);
            s.engine.key_event(key, false, timestamp);
        }
        s.checks_ready();
        assert_eq!(s.text(), "keyboard ");
        s.engine.injector.text.lock().unwrap().clear();
        s.engine.mouse_click();
    }
    for (mut values, stage) in samples.into_iter().zip(["letter", "space"]) {
        values.sort_unstable();
        let allocations: usize = values.iter().map(|v| v.1).sum();
        assert_eq!(allocations, 0, "warm {stage} snapshot allocated");
        eprintln!(
            "{stage} n={} allocations={allocations} p99={:?}",
            values.len(),
            values[(values.len() * 99).div_ceil(100) - 1].0
        );
    }
}

#[test]
fn snapshots_spill_without_losing_the_word_or_its_separator() {
    if !isolated() {
        return;
    }
    for length in [15, 16, 17, crate::types::MAX_WORD_KEYS] {
        let s = Session::new();
        let word = "z".repeat(length);
        s.type_text(&word);
        s.type_text(" ");
        assert_eq!(
            s.engine.lock().deletion_tail.as_ref().unwrap().len(),
            length + 1
        );
        s.backspace();
        assert_eq!(s.text(), word);
        assert_eq!(s.engine.lock().keys.len(), length);
    }
}
