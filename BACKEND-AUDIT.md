# ReCast backend audit

These paired measurements predate the 0.11.0 release fixes. See
[candidate verification](DISTRIBUTION.md#0110-candidate-verification) for
the larger dictionary replay, name checks and packaging results.

The baseline includes the local edits present at the start of the audit on top
of `6949425`. A clean checkout of that commit will give a different baseline.
The local evidence directory `target/backend-audit/` contains the original
patch, file checksums, reconstructed sources, release test executables, raw
runs and validation logs. It is ignored by Git and can be removed by Cargo
cleanup. No personal typing was collected for these benchmarks.

## What changed and how it was checked

Each row represents a focused change followed by a whole-project automated
pass. Every pass ran the host Rust suite, CLI tests, macOS input-source checks,
Linux helper tests, GNOME and native-editing fixtures, formatting and Clippy
with warnings denied for Apple Silicon, Windows x64 and Linux x64. The last
column counts passing host unit tests only. Coverage of platform-specific
code includes cross-compilation. These were not repeated manual inspections
of every line or live desktop trials on three operating systems.

| Pass | Change and check | Tests |
| ---: | --- | ---: |
| 1 | Bound settings, word-list, profile and preference reads and atomic writes to 8 MiB each. Reject a sparse oversized file and keep it intact on save. | 617 |
| 2 | Use a single read deadline across fragmented Linux compositor replies. Cap Hyprland replies and monitor lines at 1 MiB. Exercise expiration, malformed text, EOF and subscription acknowledgement. | 619 |
| 3 | Make dispatch fallible and worker wakeups nonblocking. Inject launch failures, release capture, reject stale work and retry on later input. | 620 |
| 4 | Watch both files and their directory with macOS kqueue. Coalesce bursts and wake the profile writer on dirty transitions. Exercise creation, in-place edits, rename, deletion, symlinks, save retries and shutdown. | 621 |
| 5 | Reuse a buffer for one-edit prefixes and compare saved words directly. Check the streamed and direct paths against materialized English and Hebrew edits. | 622 |
| 6 | Store retained probability mass and matching bigram counts at build time. Share immutable history snapshots. Compare sampled predictions with dense interpolation to within 1e-10 and validate generated counts. | 623 |
| 7 | Respect English articles and number and distinguish Hebrew noun-initial ה from the definite article. Run omission, transposition, mixed-script and clean controls. | 623 |
| 8 | Refuse failed Windows class queries. Check modifiers, focus, generation and exact buffered keys before replay. Exercise cancellation and same-length changes including Shift. | 624 |
| 9 | Filter structured tokens when learning and loading. Exercise malformed rows, oversized tokens, numbers and sensitive-looking strings. Add a full-profile benchmark. | 625 |
| 10 | Cache bilingual typo-class totals under the vote lock. Check independent decay boundaries, undo, new votes and wall-clock reversal. | 626 |
| 11 | Extend three-letter ranges to frequency lists. Validate ranked entries and compare completion and manual correction costs. | 626 |
| 12 | Apply the spelling cost bound to short inputs. Borrow unchanged lookup keys. Compare against full alignment and check Unicode casing, including titlecase digraphs and Greek final sigma. | 627 |
| 13 | Use nonblocking Linux compositor connects and wait for command output with poll. Compile a saturated-queue regression and link the Linux binary. | 627 |
| 14 | Exclude single-slash paths, skip unused typo classification, compare Hebrew suffixes without vectors and compute the winning vote margin in one scan. Check terminal insertions, swaps and saturated counts. | 627 |
| 15 | Protect additional capitalized forms using a full Hebrew dictionary match. A broader rule lost an extra-letter repair. Requiring a near-complete transcription restored it. Recheck all calibration and title panels. | 628 |
| 16 | Borrow dictionary and saved candidates until ranking finishes. Compare warm allocations and the exact ordered offers on nine English and Hebrew prefixes. | 628 |
| 17 | Keep physical key codes through capture and format labels on the opt-in save worker. Check allocations, upper medians, saved values and shutdown. | 629 |

The design follows [Apple's energy guidance](https://developer.apple.com/library/archive/documentation/Performance/Conceptual/power_efficiency_guidelines_osx/BestPractices.html)
on event-driven work. Word-list watching falls back to two-second polling
on Windows, on linked paths and on native watch failures. A clean profile
needs no periodic save wakeup. The writer batches for 30 seconds after a
change and flushes pending data on supported clean shutdown paths.

[Microsoft's keyboard-hook guidance](https://learn.microsoft.com/en-us/windows/win32/winmsg/lowlevelkeyboardproc)
and [Google SRE's guidance on bounded queues](https://sre.google/sre-book/addressing-cascading-failures/)
informed the worker handoff. A wakeup carries no text. A failed launch
abandons the proposed edit and allows later input to retry. Windows also
checks physical modifiers because [SendInput can interact with held keys](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput).
A zero result from [GetClassNameW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getclassnamew)
leaves the target unknown.

[Google's Gboard research](https://research.google/blog/the-machine-intelligence-behind-gboard/)
motivated measuring both search cost and contextual disambiguation. ReCast
keeps inference local. The bundled model stores counts that allow it to
compute only the words whose relative likelihood changes with longer
context. A lookup can use a shorter context when more evidence is unavailable.
No new model service, telemetry or external vocabulary was added.

## Paired release measurements

Apple M1, macOS 14.8.9, Homebrew Rust 1.100.1. Each figure is the median
of six runs of the same release workload. Order alternated in pairs. Times
are in microseconds. Small changes can reflect scheduling and cache state.

| Workload | Samples per run | Before | After |
| --- | ---: | ---: | ---: |
| Completion candidates, mean | 20,000 | 147.36 | 85.28 |
| Explicit English and Hebrew suggestions, mean | 30 | 3,681.35 | 2,135.24 |
| English context construction, p95 | 200 | 339.27 | 21.73 |
| Hebrew context construction, p95 | 200 | 12.83 | 11.79 |
| Phrase snapshot with 256 pairs, mean | 5,000 | 1.072 | 0.011 |
| Mixed English spelling, p95 | 1,000 | 133.50 | 127.73 |
| English automatic spelling with context, p95 | 200 | 271.75 | 267.19 |
| Hebrew automatic spelling with context, p95 | 200 | 42.19 | 41.19 |
| Mixed indexed dictionary pair, mean | 500,000 | 0.334 | 0.329 |
| Warm letter capture, p99 | 4,000 | 4.27 | 3.58 |
| Warm Space capture, p99 | 500 | 11.56 | 10.65 |
| Simulated Space to editor mutation, p50 | 500 | 169.81 | 183.81 |
| Simulated Space to editor mutation, p95 | 500 | 309.04 | 294.87 |
| Simulated Space to editor mutation, p99 | 500 | 393.87 | 393.25 |

Context construction covers the whole test sequence. Capture saw zero
allocations on the measured callback thread in both versions. Simulated
delivery uses `recieve ` and includes scheduling but excludes real
cross-process editing and screen refresh.

Delivery times varied between runs. In 18 additional alternating pairs
running only `benchmark_moonshot_delivery` on the final and starting builds,
median p50 fell from 197 to 184 µs, p95 from 352 to 308 µs and p99 from
454 to 405 µs. The direction of the p50 change reversed between the two
experiments. Real application delivery remains unmeasured.

An earlier 12-pair check at pass 15 measured simulated p50 of 133 and
141 µs, p95 of 281 and 287 µs, and p99 of 363 and 352 µs. The mixed
dictionary lookup took 529 and 526 ns. Differences of a few nanoseconds
are small relative to the variation between runs.

### Allocation and profile checks

The allocation counters use the test binary's thread-local allocator
instrumentation. They cover the measured operation after warmup. A cold
profile or a new key combination can still grow a map or sample buffer.

- Before and after pass 16, the same nine completion requests made 1,937
  and 102 allocation calls in total. `comp` alone fell from 723 to 15. The
  exact ordered suggestions were identical. The benchmark uses the bundled
  dictionaries without a saved-word list.
- Before and after pass 17, 20,000 synthetic press/release pairs alternating
  two keys made 120,000 and zero allocations in the timing code. Median
  elapsed time over three pairs fell from 6.86 to 2.55 ms. This isolates
  profile tracking from focus checks and native input delivery.
- A separate three-pair run compared pass 9 with pass 15 using the same
  synthetic 5,000-pair opt-in profile. Median total time for 1,000 warm
  bilingual queries fell from 1.084 seconds to 138 µs. This excludes the
  initial scan. A vote, undo, expiry or backward clock step can require
  another scan. The cache holds six counts and two timestamps.
- A two-second synthetic idle check at pass 15 recorded 28 µs of process CPU
  in both baseline runs and 23 and 42 µs in the two comparison runs. This
  short probe does not establish a change in energy consumption.

In 20 alternating fresh processes per binary after two warmup pairs, median
wall time for `--explain recieve --layout en` was 4.35 and 4.72 ms with an
isolated home. Median peak RSS was 7,159,808 and 7,094,272 bytes. The release
binary grew from 19,437,600 to 19,454,288 bytes. In a separate repeat
with 100 fresh processes per version, median wall times were 4.34 and
4.32 ms. Both runs timed process creation through exit with output
discarded, a temporary home and no ReCast environment overrides.
Three-letter frequency ranges alone add 298,072 bytes of generated data.
The net binary change
also includes the model and compiler output. These are CLI figures.
No direct battery-life or listener-startup improvement was established.

## Accuracy and failure testing

- All 1,250 calibration summary, change and abstention lines matched the
  starting build, including threshold sweeps. With context on, the evaluation
  set still had 50 correct repairs, 3 wrong and 9 missed, with 96 clean
  examples preserved. Moonshot had 24 correct, 1 wrong and 3 missed, with
  51 clean examples preserved. Development had 358 correct and 573 preserved.
- At the existing continuation discount of 32, the added agreement panel
  went from 138 correct, 64 missed and 10 wrong to 151 correct, 57 missed
  and 4 wrong. All 26 clean controls were preserved. The existing expected
  panel gained two correct repairs. The alternatives panel was unchanged.
  The comparison used the same new harness on both sides of pass 7.
- The two name panels went from 5/60 and 9/50 unwanted changes to 3/60
  and 5/50. Capitalized typo and insertion mismatches stayed at 4/34 and
  30/200. These panels informed development. They do not estimate field
  accuracy. Known failures include `Miron` becoming `Moron` and `Elad`
  becoming `Lead`. An unrestricted ban on capitalized repairs would also
  suppress valid corrections.
- Three million generated alignment comparisons, two million structured
  inputs and 2,048 virtual minutes of 900 key presses each passed. The
  simulated editor also exercised held Space, concurrent suffix typing
  and cancellation when verification was unavailable.
- Dictionary shard `0/512` matched the baseline. Of 1,766 entries, two
  were unsupported, 1,740 recovered and 24 abstained. All 8,825 simulated
  typing cases passed. This is a sample of the dictionary.
- Final debug and release runs passed 629 unit tests and 17 CLI tests each,
  plus macOS layout checks. The complete Python suite passed 71 tests.
  GNOME protocol and native-editing JavaScript fixtures passed. The x64
  Windows and Linux binaries linked. Intel macOS passed Clippy. Windows and
  Linux native UI tests, compositor behavior and physical typing were not
  run on those operating systems.

## Limits and compatibility

An unreadable list keeps its last loaded rules. An oversized file must be
reduced before it can be read or saved. Personalization stays opt-in.
Frequency and pair filters also apply to old rows, which can drop from
the next saved file. Filters can miss ordinary-looking secrets. They do
not scrub previous exports, logs or aggregate timing data.

A focus or modifier change can occur after the last local check. An editor
can reject or partially apply an edit. Unknown controls may not expose
password flags. Worker startup recovery does not recover every possible
panic or process termination. No finite simulation establishes zero lost
keys. Use the [native acceptance checks](tests/native-ui.md) before making
release claims about external editors.

## Reproduction

Use the same compiler and locked dependencies in both source trees. Save
each test executable before rebuilding the other version. Run from the
project root on an otherwise idle machine. The paired runner creates a new
output directory for raw results.

```sh
# Run with the saved local executables while the audit directory exists.
python3 scripts/compare_backend.py target/backend-audit/baseline \
    target/backend-audit/final target/paired-run
```

For a fresh comparison from the source trees, use the following commands.

```sh
save_test_binary() {
    cargo test --release --locked --bin recast --no-run --message-format=json |
        python3 -c 'import json, shutil, sys
exe, = [m["executable"] for m in map(json.loads, sys.stdin)
        if m.get("executable") and m["target"]["name"] == "recast"]
shutil.copy2(exe, sys.argv[1])' "$1"
}
# Replace the directory below if comparing another source snapshot.
(cd target/backend-audit/original && save_test_binary /tmp/recast-before)
save_test_binary /tmp/recast-after
python3 scripts/compare_backend.py /tmp/recast-before /tmp/recast-after target/paired-rebuild

cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --release --locked
python3 -m unittest discover -s scripts -p 'test_*.py'
node scripts/test_gnome_extension.cjs
node scripts/test_native_editing.cjs

for case in calibration_report continuation_report moonshot_titles omega_reliability \
            omega_alignment_stress omega_structured_tokens impossible_minute_stress \
            moonshot_continuation moonshot_idle benchmark_personal_typo_stats \
            benchmark_completion_allocations benchmark_timing_allocations \
            injected_events_have_only_the_requested_modifiers
do
    /tmp/recast-after "$case" --ignored --nocapture --test-threads=1
done
RECAST_DICTIONARY_SHARD=0/512 /tmp/recast-after dictionary_input_output \
    --ignored --nocapture --test-threads=1
```

For cross-checks, install the appropriate Rust targets, SDKs and linkers.
Run `cargo clippy --locked --target TARGET --all-targets -- -D warnings`
for `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu` and
`x86_64-pc-windows-gnu`. The x64 builds here used Rust 1.100.0, Zig cc
for Linux and MinGW for Windows.
