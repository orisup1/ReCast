# Correction performance

The [backend audit](BACKEND-AUDIT.md) covers the latest paired benchmarks,
language checks, failure tests and platform coverage.

## Correction latency on Apple Silicon

For newer paired measurements, including speculative preparation and
capture overhead, see the [Omega ledger](OMEGA-LEDGER.md). Each comparison
uses its own baseline because machine load can materially affect the timings.

The search tests compared `eb67981` and `6a248a4` on an Apple M1 running
macOS 14.8.9. The table gives the median of six release runs per revision.
The order alternated between pairs. These benchmarks call the search
functions directly, excluding scheduling, editor response and display refresh.

| Workload | Samples per run | Before | After |
| --- | ---: | ---: | ---: |
| Mixed English spelling, p50 | 1,000 | 0.529 ms | 0.215 ms |
| Mixed English spelling, p95 | 1,000 | 2.723 ms | 1.276 ms |
| English spelling with phrase context, p95 | 200 | 5.497 ms | 1.881 ms |
| Hebrew spelling with phrase context, p95 | 200 | 0.332 ms | 0.182 ms |
| Explicit dictionary correction, English and Hebrew, mean | 30 | 7.543 ms | 4.485 ms |

The frequency lists now store UTF-8 word boundaries and ranks as pairs of
32-bit integers. This adds 122,299 bytes of read-only data across both
languages. Tests reconstruct all 100,059 sorted entries from the source lists
and check rank lookup. English search skips alignments that cannot meet the
existing cost and rank limits. Hebrew search reuses strings and candidate
buffers. The calibration reports matched across the three corpora, with and
without phrase context, including the threshold variations.

Run these commands on each revision with the same compiler and settings.

```sh
for test in benchmark_spelling_latency_distribution benchmark_intent_latency_distribution \
            benchmark_explicit_dictionary_correction benchmark_moonshot_delivery
do
    cargo test --locked --release --bin recast "$test" -- --ignored --nocapture --test-threads=1
done
make calibrate
```

### Editor delivery

The simulated editor measured Space press to buffer mutation for `recieve `.
Across 18 paired runs of 500 warm trials per revision, median p50 fell from
487 to 193 µs, p95 from 669 to 311 µs and p99 from 851 to 390 µs. The slowest
individual trials were 15.17 ms before and 11.02 ms after. The latter spent
10.80 ms in the search interval, which includes thread scheduling. The
measurements cannot isolate the cause of an individual stall.

A separate offscreen probe compared macOS delivery in `eb67981` and `02eaab9`.
It used hidden plain and rich `NSTextView` controls, supplied the fixture's
focused element and ran the event-tap handoff inline. Any keyboard fallback
would have failed the trial. The probe used optimization level 2. Each
run used ten spelling, undo, layout and completion edits in both controls,
with four warmup rounds and 60 measured rounds. All 21,600 measured edits
per revision produced one text change and the expected surrounding text and
caret. The first six pairs showed slower p99 edits (812 to 918 µs). A repeat
with 12 additional pairs showed faster p99 edits (797 to 676 µs). Across all
18 pairs, median p50 fell from 665 to 566 µs, p95 from 723 to 609 µs and p99
from 804 to 678 µs.

For the 840 edits per run with a nonempty selection, the median interval
between AppKit's selection and text-change notifications fell from 220 to
163 µs. Live keyboard mapping checks fell from 3.88 to 2.00 µs at the median
over 2,000 checks per run. ReCast reuses individual key translations only
while the layout bytes and keyboard type match. It still checks the active
source and the adapter's expected characters each time.

This probe measures local accessibility work. It excludes real focus
resolution, event-tap scheduling, cross-process delays and screen painting.
Use the [native acceptance checks](tests/native-ui.md) for separate apps,
keyboard-driven composers and other desktops.

### Selection and readback during a Mac edit

A follow-up compared the delivery code in `2b7c2d7` with the combined
selection check and narrower deletions. A local adapter routed the same
Rust edit path to hidden plain and rich `NSTextView` controls. The adapter
supplied focus, ran the input handoff inline and used AppKit's accessibility
getters and setters directly. The workload included insertions, deletions,
transpositions, English and Hebrew conversion, completion, undo and text
following the caret.

Each of eight alternating pairs used four warmup rounds and 30 measured
rounds of 12 cases in both controls. All 5,760 measured edits per revision
produced one text change, the expected document and the correct caret.

| Measure | Before | After |
| --- | ---: | ---: |
| Bulk accessibility reads per 720 edits | 4,020 | 3,420 |
| UTF-16 units selected per 720 edits | 1,680 | 1,320 |
| Median local edit time | 157.3 µs | 155.0 µs |
| Local edit time at p95 | 186.8 µs | 182.9 µs |
| Median time from selection setter return to text change | 72.1 µs | 67.9 µs |

Times are medians of the eight runs. The last row covers 600 nonempty
selections per run. Its starting point differs from the notification-based
measurement above. These timings exclude event delivery, interprocess
communication and painting. The read and selection counts give the clearest
measure of work avoided.

Another 720 edits forced the native text setter to report unsupported.
The adapter used local `insertText` for literal input and checked one text
change and the final caret per edit. No physical keys were posted. A separate
hidden panel check reused the same view across 660 changes of highlight,
including Hebrew and English on narrow and wide screens.

## Linux replacement delivery

Linux first checks whether the focused control supports a verified AT-SPI suffix
edit. That route does not synthesize physical Space or letter keys, so it no
longer waits for their release. An unsupported or uncertain native edit never
falls through to unprepared keyboard deletion.

Supported single-seat Wayland sessions can instead use the compositor's virtual
keyboard protocol. ReCast builds literal Unicode keymaps in memory, excludes
physically held printable positions, confirms compositor acceptance, and submits
bounded groups of key requests without kernel-buffer pacing. Maps preserve case,
Caps/Num Lock indicators, and all four XKB layout groups. Physical layouts remain
the source for language detection. Unsupported sessions retain the existing
`uinput` safety waits and write pacing; no timing default was reduced.

The native harness accepts `--space-hold-ms` and an optional
`--max-latency-ms`. It measures trigger Space press to the expected GTK buffer
change, not compositor paint. This distinguishes time spent waiting for a
physical release from dictionary search and application delivery. Commands and
desktop requirements are documented in [native acceptance checks](tests/native-ui.md).

A controlled release trial on 2026-11-08 used this Linux machine's Intel
Core i7-10875H, Hyprland 0.56.2, and GTK 3.24.52. Each trial typed `recieve `
with a 125 ms trigger Space hold; each row contains eight successful trials per
build. The baseline was `d2edf94`; both builds used the same harness and defaults.

| Delivery | Before, median | After, median | After, min–max |
| --- | ---: | ---: | ---: |
| Accessible AT-SPI field | 132.412 ms | 25.742 ms | 7.544–33.870 ms |
| Accessibility disabled; compositor input enabled after the change | 129.837 ms | 26.887 ms | 10.024–31.871 ms |

The improvement removes the physical-release wait in this workload; it is not a
universal speedup multiplier or a macOS/Windows comparison. Four additional GTK
XWayland trials passed with a 32.498 ms median (16.089–38.158 ms range). The final
release passed all 39 native trials: the 16 timed Wayland trials, four XWayland
trials, six queued layout conversions with extra spaces, four forced kernel
replays with a mismatched injector group, six delayed native spelling fixes with
next-word typing, and three individual spelling/layout/extended undo checks.
Kernel replay still waits for physical release. Physical Caps Lock trials were
unavailable because this desktop remaps Caps to Compose; generated-map tests
verify literal case, Hebrew, lock indicators, and all four layout groups.

Windows already submits replacement text and buffered input in one Unicode
`SendInput` transaction without a physical Space-release wait. Its fallback has
a single 1 ms settle period. That is a code inspection finding, not a Windows
desktop latency measurement. macOS delivery is unchanged by this follow-up.

## Implemented changes

- The build stores each predicted word's unigram count alongside its context
  counts. This adds about 126 KiB of read-only data and avoids a binary search
  per candidate while the listener holds the typing-state lock. The source
  counts and ranking formulas are unchanged.
- `build.rs` now generates one- and two-letter prefix ranges for both embedded
  dictionaries and frequency lists. Dictionary membership, rank lookup, and
  completion/spelling prefix scans search only the relevant range. The four
  indexes add 23,328 bytes of read-only data, with no startup parsing or heap
  index. Other characters fall back to a wider search.
- The spelling alignment caches deletion costs and matching rule inputs for the
  typed word. Candidate alignments reuse this work. Changing the typed word
  rebuilds the cache; edit costs, rank limits, and confidence gates are unchanged.
- Short completion prefixes with exact candidates no longer generate hundreds
  of one-edit variants before immediately discarding them.
- Edited prefixes use borrowed slices at Unicode character boundaries. Personal
  phrase lookups borrow both words, and workers share a read-only snapshot of
  up to 256 learned pairs. Counts saturate and reset with the typing context.
- Engine press/release handlers reuse the configuration snapshot already taken
  for that event when checking personalization, avoiding a second configuration
  lock and clone at those checks.

## Reproducing measurements

A local release run on Linux with an Intel Core i7-10875H measured the following
means using the original benchmark inputs and iteration counts:

| Search | Before | After | Time reduction |
| --- | ---: | ---: | ---: |
| English/Hebrew dictionary lookup pair | 1.171 µs | 0.892 µs | 24% |
| Completion candidates | 415.144 µs | 287.962 µs | 31% |
| English spelling correction | 3.596 ms | 2.799 ms | 22% |

The mixed-corpus lookup benchmark measured 2.427 µs per unindexed pair and
1.849 µs per indexed pair in the same binary, a 24% reduction. The broader
spelling distribution measured p50 2.396 ms, p95 7.239 ms, and maximum 7.991 ms;
that input set differs from the original mean benchmark and has no before
measurement. Results depend on CPU, workload, and cache state. The sandboxed
focus benchmark had no available focus replies, so its timings are not useful
evidence for desktop latency.

Run `make bench` for release microbenchmarks. The original benchmarks measure
means over five repeated inputs. The mixed dictionary benchmark samples both
corpora and compares indexed and unindexed searches within the same binary.
The spelling distribution benchmark warms its twelve inputs, then reports p50, p95,
and maximum over 1,000 samples, including changed openings and long unknown words.
No benchmark asserts a wall-clock threshold.

On an Apple Silicon Mac, one release run before and after the phrase index
change measured 100,000 lookups per language and 5,000 snapshots of 256 pairs.
Mean lookup time fell from 179 ns to 58 ns for `keyboard` and from 172 ns to
58 ns for `עולם`. Mean snapshot time fell from 53.9 µs to 1.1 µs. To repeat
the current measurement, run
`cargo test --release --locked --bin recast benchmark_personal_phrase -- --ignored --nocapture`.

These measurements cover search work, not the complete keyboard-to-screen path.
Physical key release, layout confirmation, and injection delivery also affect
visible latency. Injection timing settings remain unchanged.

## Engine capture benchmark and profiling

The shared state machine is split under `src/platform/engine/`. File size does
not itself establish a runtime bottleneck. The ignored `benchmark_engine_typing`
test exercises real press/release handlers with simulated focus and the English
word `keyboard`. It reports letter and Space latency separately after 100 warmup
words, with 20,000 measured words and personalization disabled. Letter samples
are averages across the word's eight press/release pairs. Space now measures
scheduling an automatic check; the fixture waits for search outside that timing.
Assertions check that no replacement was
scheduled and that the word buffer was cleared. It does not measure native focus
queries, misspelling search, layout changes, or on-screen injection.

```sh
cargo test --locked --release benchmark_engine_typing -- --ignored --nocapture --test-threads=1
```

Before automatic search moved off capture, three consecutive local Apple Silicon macOS release runs measured letter-pair
p50 values of 312–333 ns and Space-pair p50 values of 11.167–11.917 µs. These are
synthetic steady-state measurements, not native keyboard-to-screen latency or a
controlled before/after comparison. A CPU flamegraph was not captured in this
environment: `cargo-flamegraph` and `xctrace` were unavailable.

For CPU stack samples, install `cargo-flamegraph` and its platform backend:
Linux needs `perf`; macOS needs Xcode's `xctrace`. Follow the
[upstream setup instructions](https://github.com/flamegraph-rs/flamegraph),
including Linux linker flags for lld/mold and local profiler permissions.
Keep symbols for the profiling build without changing shipping settings:

```sh
cargo install flamegraph --locked
CARGO_PROFILE_RELEASE_DEBUG=true CARGO_PROFILE_RELEASE_STRIP=false \
  cargo flamegraph --unit-test recast -o target/engine-flamegraph.svg -- \
  platform::engine::tests::benchmark_engine_typing --exact --ignored --nocapture --test-threads=1
```

Repeat with `benchmarks::benchmark_spelling_correction` or
`benchmarks::benchmark_completion_candidates` to inspect slower candidate searches.
The capture benchmark uses no subprocess, so the profiler samples the handlers
directly. Profile actual desktop typing separately for OS-query and injection
costs. CPU flamegraphs locate sampled CPU work; they do not count heap allocations.

## Dictionary memory and correction scheduling

Dictionary blobs remain embedded as static strings with build-time prefix indexes.
They are not parsed or copied into heap dictionaries at startup. Read-only binary
data already benefits from OS paging; a separate mmap would add external files,
deployment/version matching, and failure handling without establishing a memory
saving. Measure resident memory and page faults before changing this format.
Apple describes [executable paging and virtual memory](https://developer.apple.com/library/archive/documentation/Performance/Conceptual/ManagingMemory/Articles/AboutMemory.html).

Space authorizes an automatic word check. For eligible words of 7–24 keys,
the existing worker can prepare English spelling alignments between letters.
Only matching text and search limits can reuse this work. Scoring and editor
validation still run at the boundary. See the [Omega ledger](OMEGA-LEDGER.md)
for the measured cost of preparation and the remaining work. Enter clears
context without an automatic rewrite. Continued typing during replacement is
buffered and replayed, with cancellation for stale focus or cursor context.
Automatic search lazily starts one worker with a queue of up to 32 word checks.
The worker sleeps on a channel between bursts and holds no strong reference to
the idle listener. It skips
expired checks and gives explicit requests priority. Supported native fields can
verify edits across up to 32 following characters. Native macOS
and Windows replacement includes tracked buffered text when it matches, avoiding
erasure/replay where a verified edit is available.
Adding an idle debounce would change when edits can safely land after the cursor
has advanced; it requires a measured problem and coverage for replay, undo, focus,
and layout races. No debounce or injection delay was added in the module split.

## Further opportunities

Focus queries still run on the capture path at word boundaries and the start of
a new word. Measure their desktop latency before changing validation or adding a
cache that could weaken focus and application-exclusion guarantees. Linux now
checks the accessible control alongside the compositor window when available.
The helper pipe waits for readiness with a deadline, avoiding a fixed sleep for
each request. The extra control lookup still incurs provider latency.

See the [Moonshot measurements](MOONSHOT-REPORT.md) for the synthetic editor,
helper pipe and idle worker results. Run `make bench` for the gated Space-to-edit
test and helper echo test. Run the following separately for the simulated held
Space and continued typing cases, a two-second Unix idle sample and a
capture-thread allocation check.

```sh
cargo test --release --locked --bin recast moonshot_continuation -- --ignored --nocapture
cargo test --release --locked --bin recast moonshot_idle -- --ignored --nocapture
cargo test --release --locked --bin recast benchmark_capture_allocations -- --ignored --nocapture
```

The idle sample reports process CPU time and resident bytes for the test
process after a simulated edit. Run it alone to avoid counting memory
retained by other tests. The allocation check uses a test-only allocator
counter on the calling thread around each synchronous key-down event.
It types `keyboard ` 500 times after warmup, with a fixed event timestamp
to suppress speculative work. It excludes key releases, editor changes,
background work, native platform calls and optional personalization.
Snapshots hold 16 keys inline. Longer inputs can allocate, including the
separator when it no longer fits. Use the gated delivery benchmark to
measure handoff and mutation latency separately.

## Correctness checks

Tests verify every embedded dictionary entry and frequency rank, compare all
indexed one- and two-letter frequency scans against unindexed searches, and run
the correction accuracy corpus. Full regression tests and Clippy checks cover
the shared code; native CI remains responsible for macOS and Windows runtime
behavior.
