# ReCast Omega engineering ledger

## Starting point

Baseline `4bcfc9d` on Apple M1, arm64 macOS, rustc 1.100.1, locked release profile.
The first run measured 337 ns per warm English/Hebrew dictionary pair, 590 ns per
mixed pair, 1,252 µs mixed English spelling p95, 1,865 µs contextual English p95
and 178 µs contextual Hebrew p95. The gated simulated editor measured 328 µs
p95 and 387 µs p99 from Space to mutation. Its Space press alone took 10.46 µs
p99. These are separate workloads. No physical keyboard, native focus, compositor
or screen painting is included.

Run the following at each revision. Use a quiet machine and repeat runs.

```sh
cargo test --locked --release --bin recast -- benchmark_spelling_latency_distribution \
  benchmark_intent_latency_distribution benchmark_dictionary_lookup benchmark_engine_typing \
  benchmark_moonshot_delivery --ignored --nocapture --test-threads=1
make calibrate
```

The existing shared listener queues checks at Space, revalidates tracked presses,
focus, layout and generation, and requires native verification for extended edits.
Enter invalidates pending work. The 32-character following suffix bound also
limits undo and queue storage. Individual words can occupy up to 64 keys.
Extending either limit without native readback and replay evidence would
increase the consequences of stale state. Keep those limits. The existing local
model already has bounded phrase history, opt-in learning and undo suppression.
Preserve the ranking gates and the distinction between proposals and verified
edits. No native desktop or long-term user study is implied by simulator results.

## Dictionary misses

The original newline search scans both sides of each binary-search midpoint,
including for the hundreds of absent variants in a Hebrew spelling check.
Build a blocked Bloom filter and a third-letter range table for each large
dictionary. A hit still requires exact membership. These add 904,016 and
298,072 bytes of read-only data respectively, with no runtime construction.
Every embedded entry passed lookup. The calibration report matched the
baseline apart from test timing.

Three-run medians using the same release benchmarks gave 366 to 83 ns per warm
pair, 590 to 317 ns per mixed pair and 177 to 67 µs p95 contextual Hebrew
spelling. The benchmark includes both dictionaries even for single-script
queries. English spelling still took about 1.25 ms p95.

## English search

A bit-parallel longest common subsequence bounds the number of unmatched
letters. Swaps and rotations each leave at most one unmatched letter per
side. The bound credits every possible saving from cheap block edits, even
overlapping ones. The existing weighted matrix still scores all survivors.
The first experiment deferred changed-prefix alignment until after this
bound. Mixed p95 fell to 691 µs but contextual p50 regressed from 238 to
605 µs because most searches still read thousands of frequency strings.

A second pass stores two occurrence bits per letter and a source index for
each English frequency record through rank 15,000. A changed opening can
usually be ruled out before fetching its text. Custom dictionaries and
larger rank ceilings fall back to the complete sorted scan. Three-run median
mixed p95 fell to 122 µs and contextual p50/p95 to 80/539 µs in this
experiment. The baseline calibration rows matched. Unit tests compare index
contents, rank limits, traversal order and lower bounds against full scans
and matrix costs. The final implementation carries the index explicitly in
the frequency view so compiler constant pooling cannot affect its use.

## Delayed editor replies

Two deterministic gate tests failed on the previous shared worker. A manual
layout change while preparation was blocked still reached injection. A focus
change after mutation but before acknowledgement left undo attached. Automatic
edits now compare the prepared layout with the captured source and check the
original target again before granting undo or learning. A lost target after a
write has no retry or rollback. Both tests and the other 80 active engine tests
passed on the simulator.

The extra query after automatic delivery may extend native input deferral.
Desktop timing remains unverified. An editor that reuses a focus identity for
a second document with identical surrounding text is still indistinguishable
unless the backend supplies a document identity or an intervening input event.

## Declaration boundaries

An English declaration keyword and its next token now abstain before any
automatic spelling, abbreviation or layout action. The listener uses two
flags for the next token and a binding reopened with Backspace. It need not
wait for earlier asynchronous checks, retain another copy of the name or
learn that name as prose. Explicit actions remain available. The offline
preview uses the same keyword list with the supplied preceding text.

This intentionally trades some recall in ordinary English after words such
as “let” for fewer destructive changes. It is a lexical heuristic. It cannot
recognize every use of an identifier, pasted context or arbitrary code.

## The Impossible Minute

`make impossible-minute` passed seeds 0 through 2047 in 52.15 seconds of
release test time on this Mac. Replay one with
`RECAST_MINUTE_SEED=42 make impossible-minute`. Four seeds also run in the
ordinary suite. The shared listener receives 900 presses per seed with
virtual timestamps at 15 presses per second. This includes gesture keys.
The simulator models Unicode scalars as single key positions. It does not
measure sustained native throughput.

The harness checks text against expected physical input and explicit edits,
tracks a separate UTF-16 caret, and checks focus, layout, undo, pending
learning, rejection, Backspace, lost replies and document changes. Seeded
variations include suffix length, a host mutation, a moved caret, lost
acknowledgement or late focus departure, and Unicode and developer tokens.
Gates fix the ordering at critical points. Thread scheduling between gates
is real. The terminal is a manual-only simulated application. The test forbids
synthetic Enter and any terminal injection. The simulator has no clipboard
API. This gives no evidence about a desktop clipboard or actual terminal.

## Diagnostics

The old debug stream printed both readings, spelling changes and completion
candidates. `RECAST_DEBUG=1` now emits worker timing and decision categories,
including rejection gate and lead when available, cancellation, delivery and
undo availability. A sleeping writer exists only in debug mode. Its 64-event
queue drops diagnostics under pressure. No text or focus handles enter it.
This is a change to the debug output format. The separately activated live
log and correction history still show text. The privacy test checks both a
sentinel in a decision and a full diagnostic queue.

## Speculative search

Once Space has started the ordinary worker, eligible 7–24 key words can
use idle worker time to align the English frequency runs. Each new letter
replaces the pending request. The worker checks cancellation every 128
entries. A completed scan is useful only for the same spelling, rank
ceiling and cost budget. At Space the current dictionary, user rules,
context, confidence, changed openings, layout and all transaction checks
still apply. Prefixes cannot trigger edits. Preparation uses no personal
scores and is discarded on interruption.

`cargo test --release --locked --bin recast benchmark_prepared_spelling -- --ignored --nocapture`
measured the ordinary, preparation and remaining phases independently
(200 calls, p95). For `comqztxr` these took 540, 488 and 17 µs. For
`keyboad` they took 75, 61 and 14 µs. For `xomputer` they took 49, 5
and 46 µs. These are direct function calls conditional on a completed
scan. Incomplete scans add CPU work. The benefit depends on typing pace.

A first version woke the worker even during bursts and prepared reviewed
typos. A standalone pair of simulated delivery runs showed Space capture p99
of 22–28 µs compared with 9–13 µs at baseline. The final scheduler skips
preparation for gaps below 2 ms and skips reviewed repairs. It stores one
previous letter timestamp in memory until the boundary or reset.

## Hostile editor and dictionary checks

A second native preparation may be required if the user has already typed
into the next word while a layout switch was being prepared. The first
layout check missed manual changes during this second round trip. A gated
test reached the injector with the original text still pending. The worker
now rechecks the pinned source after that call and refuses the edit on drift.

A synthetic dictionary containing quotes, hyphens and combining marks
reproduced a panic in Hebrew two-edit search. The channel indexed its
27-letter geometry with a nonletter. It now excludes decorated candidates
before alignment. Explicit single-edit suggestions still preserve attached
marks. All 23 Hebrew spelling tests passed after the repair.

The two-edit channel also uses the subsequence bound. More than two
unmatched letters on either side rule out two events, even with adjacent
swaps. Hebrew prefix enumeration stops when a character cannot occur in any
supported stack. In an alternating pair of release runs, contextual Hebrew
p95 measured 110 and 115 µs before these changes, 74 and 65 µs afterwards.
Processor speed varied across sessions. The unchanged original binary also
slowed from 1.25 ms to 2.05 ms mixed English p95.

## Name protection and independent labels

The first 61 synthetic previews in `tests/data/omega-v1.tsv` recovered all
34 wanted edits but changed Devron to Devon. This panel is now regression
data. A general rule against shortening capitalized text had already lost
155 useful repairs in the Moonshot experiments. The new guard checks only
unreviewed, same-layout title-case spelling proposals ranked beyond 5,000.
It tests a limited five- or six-letter Latin transcription with two vowels
against the Hebrew dictionary. Only the original spelling can be retained
through this rule. The Hebrew readings are never inserted or saved.

The 61 previews now match. Unwanted edits on the prior name panels fell
from 11 to 7 of 60 and from 14 to 11 of 50. The 34 capitalized typo and
200 extra-letter controls had identical mismatch lists. The Moonshot
challenge preserved Nivon, leaving six errors in 79 cases. Shaked still
became Shake. The development and evaluation threshold reports retained
all original summary rows. Their default contextual results were 358/358
and 50/62 desired repairs respectively, with three wrong replacements in
the latter.

After freezing this rule, a new 60-token CLI holdout in
`tests/data/omega-holdout-v1.tsv` exposed seven name changes, two wrong
spelling targets and one missed Hebrew correction. ReCast got 27 of 30
wanted edits right. Edit precision was 75%, recall 90%, and false edits
were 1,500 per 10,000 tokens on this intentionally difficult sample.
Charging ten per incorrect change and one per miss gives 91. These figures
are unsuitable for extrapolation to everyday typing. The first CLI regression
test recorded the ten observed errors separately from the immutable labels.
Later changes use these cases as regressions.

An offline reliability experiment grouped leading same-script spelling
candidates by normalized lead in four-point bins, capped at 16. It used
a Beta(1,1) prior on development labels after excluding overlapping input
tokens, then scored context-free proposals on the first Omega panel.
The Brier score was 0.0497 across 26 proposals. The highest bin estimated
97.2% and matched 18/19 labels. Smaller bins had at most four test examples.
This measures the spelling stage before name, context and bilingual gates.
It does not justify a live probability display or changing thresholds.

## First paired measurements

For long English words, a typed letter missing everywhere on the other
side of an alignment cannot be explained by a swap. Refine the subsequence
bound by the least possible cost of deleting or substituting one such
letter of each kind. Allow any neighboring key anywhere in the candidate.
Exempt letters potentially covered by a spelling rule. Two million generated
comparisons with full-budget alignment passed, including overlapping edits,
punctuation and block rules. Relative to the preceding build, contextual
English p95 fell from 876 to 440 µs. Mixed English p95 rose slightly from
197 to 201 µs. The contextual improvement justified the extra checks.

The first paired comparison used the saved release test binaries for `4bcfc9d`
and `d71789b` on the same Mac. Order was baseline, final, final, baseline,
baseline, final. Values are medians of three runs per revision. Use these
paired measurements for comparisons through `d71789b`.

| Workload | Baseline | Final |
| --- | ---: | ---: |
| Warm dictionary pair, mean | 520 ns | 149 ns |
| Mixed dictionary pair, mean | 962 ns | 518 ns |
| Mixed English spelling p95 | 2,046 µs | 201 µs |
| Contextual English spelling p95 | 3,008 µs | 441 µs |
| Contextual Hebrew spelling p95 | 288 µs | 65 µs |
| Simulated Space capture p99 | 18.0 µs | 19.0 µs |
| Simulated Space to mutation p95 | 354 µs | 330 µs |
| Simulated Space to mutation p99 | 518 µs | 466 µs |
| Delayed editor Space to mutation p95 | 13.02 ms | 12.97 ms |

Capture did not meet the 10 µs goal. One final delivery run reached
1.97 ms p99 and 31 µs capture p99. Simulated handoffs include scheduler
noise. A separate 20,000-word run measured 4.11 µs p99 for the per-word
average letter press/release pair and 20.79 µs p99 for Space press/release.
The prepared spelling benchmark measured 424 µs ordinary search for
`comqztxr`, 370 µs preparation and 26 µs remaining at p95. These are
separately timed phases. The direct benchmark also exercises reviewed
words that the live scheduler skips.

## First verification pass

```sh
cargo test --locked
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
make omega-stress
RECAST_TOKEN_SEED=42 cargo test --locked --release --bin recast omega_structured_tokens -- --ignored
cargo test --locked --release --bin recast -- omega_reliability moonshot_titles --ignored --nocapture
cargo test --locked --test cli omega_holdout_v1 -- --nocapture
for target in x86_64-unknown-linux-gnu x86_64-pc-windows-gnu x86_64-apple-darwin
do
  rustup run 1.100.0 cargo clippy --locked --offline --all-targets --target "$target" -- -D warnings
done
```

The locked suite passed 584 unit tests, 14 CLI tests and the macOS input-source
probe. Formatting and Clippy passed. Cargo reported an existing future
compatibility warning for `block 0.1.6`.

The release stress run passed 2,048 simulated minutes, two million
structured token previews and two million alignment comparisons. The
structured test enumerates 50 choices for each of three components across
16 templates. The inputs are independent English-layout preview calls,
including command fragments, references, JSON, Markdown, SQL expressions,
paths and declarations. They do not model native editing. A separate seed
42 minute replay passed through the Makefile. Cross-target Clippy checks
used installed rustup toolchain 1.100.0. Native tests used Homebrew 1.100.1.

## Consecutive undo and delayed replies

An editor acknowledgement proves little about the current target. A focus
change during a reply could leave a previous field's undo or learning state
active in the new field. Recheck focus after delivery for automatic edits,
undo, completion, conversion and selection. The tests change fields while
the reply is outstanding. A stale reply cannot grant ownership, retry the
write or change the new field's layout. This cannot retract a write that
the editor has already made.

Only confirmed, same-layout automatic spelling edits can link together.
Keep a flat list of earlier edits whose combined restored suffix fits the
existing 32-character bound. After undo, require native verification of
the earlier edit and every following character. A mismatch, lost reply,
focus change or overflow must never become a blind Backspace sequence.
Never link edits when input was buffered during delivery. Explicit actions
and layout changes retain single-action behavior. Tests cover intervening
Unicode, stale suffixes, unsupported controls and rejection of a repeat
correction. The browser fixture now requires observed intermediate edits
so an unchanged final string alone cannot pass an undo scenario.

## Follow-up bilingual evaluation

Each new panel was frozen before its own fixes. The initial columns are
sequential observations at different revisions. The desired outputs remain
in the TSV files. Only the observed exceptions in the CLI tests changed.
Each panel contains 30 desired edits and 30 inputs to preserve. A false
edit costs ten and leaving a desired edit unchanged costs one.

| Panel | Initial correct | Initial false | Initial misses | Initial cost | Current correct | Current false | Current misses | Current cost |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| omega-holdout-v1 | 27 | 9 | 1 | 91 | 30 | 0 | 0 | 0 |
| omega-holdout-v2 | 25 | 2 | 5 | 25 | 26 | 0 | 4 | 4 |
| omega-holdout-v3 | 24 | 7 | 4 | 74 | 26 | 0 | 4 | 4 |

All three are now regression data. Across those 180 cases the 82 automatic
edits matched the labels, with 91.1% recall. The separate 61-case Omega
panel still matches all labels. Neither figure estimates field accuracy.

- Check exact adjacent swaps up to the configured rank limit before a
  costly short-word rewrite or dropping an inflected final s. A competing
  swap preserving the stem's s receives one minimum score gap. For long
  words, an unranked swapped compound needs dictionary membership, two
  trusted components and a distant competitor. An omitted i in an English
  -ation ending requires a listed noun and evidence from the verb family.
- A limited Hebrew transcription can protect a title-case name. Expanding
  the guard too broadly raised extra-letter control errors from 30 to 35
  of 200. Keep single mechanical deletions available. Block risky capitalized
  rewrites and dropping a capitalized prefix when the suffix needs both a
  switch and a spelling repair. The latter had changed Yehudit to וגאן.
  Exact suffix switches remain possible.
- For longer Hebrew words, collapse an internal triple yod or vav only
  with a unique ranked direct repair. A doubled key in a listed feminine
  plural can use its ranked singular, with an optional definite article.
  Allow explicit alternatives for supported unranked prefixed forms.
- Preserve recognized words and close competitors. The eight misses are
  הספררים, מחשבב, התכניית, הספריימ, משיממה, בקקשה, מקששים and סיכומ.
  The spelling engine includes the requested repair among the first page
  of explicit suggestions in each case. This test bypasses the native UI.

On the older name panels, unwanted edits fell from 7 to 5 of 60 and from
11 to 9 of 50. The capitalized typo and extra-letter controls still have
4 of 34 and 30 of 200 mismatches. The 79-case Moonshot challenge has four
remaining errors, down from six in the first pass and seven at baseline.
Three recognized Hebrew forms remain unchanged. English-layout `neuuo` still becomes מקוום instead of מקום.
The contextual development corpus retains 358/358 repairs. The evaluation
corpus retains 50/62, with three wrong edits and nine misses. The offline
Brier score remains 0.0497 over 26 proposals. None of this warrants a
general relaxation of the abstention threshold.

## Capture, speculation and privacy

A test-only thread-local allocator counter found 1,000 allocations for
4,000 letters and 2,500 for 500 Spaces in the original debug capture test.
Keep up to 16 keys inline, reuse bounded word capacity, carry live focus
without allocating a replay handle and avoid building a string per visible
character. Worker wakeup no longer needs to reacquire the state mutex.
Spill tests cover both sides of the inline limit and the maximum word.

With personal timing enabled, eight eligible press intervals allow the
worker scheduler to use one eighth of an exponentially smoothed interval,
clamped to 2–20 ms. Ignore intervals outside 10–400 ms. The estimate is
reset with typing context and never serialized. It affects preparation
only. No additional key history or threshold changes are required.

Debug traces now join search, validation, delivery and commit or cancellation
by a process-local number. Search and validation report time since search
started. Delivery reports time since validation. The commit event records
whether undo is available. Acknowledgement and commit are distinct.

`recast --export-personal-data NEW_DIRECTORY` reads only the six known saved
text files. It skips snapshots, strips a leading UTF-8 BOM and creates a
fresh destination only after all sources have been read. Unix requests
0700 for the directory and 0600 for files. Windows inherits permissions.
The final file open also rejects symlinks or Windows reparse points and
checks the opened handle. Tests cover links, a pipe, invalid UTF-8, existing
destinations, unrelated files and private output. Use a trusted parent
directory. These checks do not pin all ancestor directories. A running
instance can have unsaved data and the files are read separately. A failed
write can leave a partial export. Clearing personal data leaves copies intact.

## Second paired measurements

The reverse English alignment bound accounts for distinct intended letters
missing from the typed word. A unique missing letter cannot be explained by
a swap or doubled insertion. Exempt possible block outputs and take the
larger directional bound to avoid charging a substitution twice. The
reference comparison uses the full alignment budget.

These are medians of three locked release runs on the same M1, in order
baseline, new, new, baseline, baseline, new. The new test binary was built
at `c5f955d` before the later file-open checks and documentation. The
baseline is the saved binary from `4bcfc9d`. The commands at the top cover
these workloads. Run the 20,000-word typing test separately.

| Workload | Baseline | New |
| --- | ---: | ---: |
| Warm dictionary pair, mean | 518 ns | 144 ns |
| Mixed dictionary pair, mean | 1,020 ns | 594 ns |
| Mixed English spelling p95 | 2,050 µs | 202 µs |
| Contextual English spelling p95 | 3,110 µs | 436 µs |
| Contextual Hebrew spelling p95 | 297 µs | 67 µs |
| Simulated Space capture p99 | 12.75 µs | 13.96 µs |
| Simulated Space to mutation p95 | 310 µs | 305 µs |
| Simulated Space to mutation p99 | 374 µs | 372 µs |
| Delayed editor Space to mutation p95 | 12.91 ms | 12.83 ms |

Warm lookup met the 200 ns target. Mixed English, contextual English and
Hebrew search and Space capture still exceed their respective targets.
Capture p99 rose by 1.21 µs in this comparison. Ranges overlapped at
12.00–27.79 µs before and 11.75–24.08 µs after. One new run reached
369 µs mixed English and 138 µs contextual Hebrew p95. The small differences
in total delivery times are within run-to-run variation. These numbers
cannot support a claim of faster native editing.

The release capture check counted zero allocations for the same 4,000
letters and 500 Spaces. The fixed timestamp prevents speculative scans.
The counter covers the warm key-down call on one simulated thread.
There was concurrent build activity during the stress run. For `comqztxr`,
ordinary search took 516 µs, preparation 459 µs and work remaining after
preparation 47 µs at p95 in that run. A finished scan can shift most of
the work ahead of Space. The cost still exists and an interrupted scan
can be wasted.

Alone, the allocation test measured 3.17 µs p99 for letters and 9.58 µs
for Space. During stress and concurrent builds it reported 7.21 and
55.67 µs. The 20,000-word simulation measured 4.59 µs p99 for the per-word
average letter press/release pair and 42.33 µs for Space press/release.
The separate gated Space capture result above remains the comparison for
the 10 µs target. Native focus queries returned no usable target in 100
attempts. Timings for those failures cannot estimate native focus latency.

An isolated two-second idle sample reported 25 µs of process CPU time
and 8,552,448 resident bytes for the synthetic listener process. After
stress workloads in the same test process, the reading was 17 µs and
12,238,848 bytes. On a release application build at `9071e46`, timing
`recast --explain comqztxr --layout en` with an isolated home directory
and macOS `/usr/bin/time -l` gave 0.43 s on the first post-build invocation.
Ten repeats printed 0.00 s at centisecond resolution. Peak resident memory
across these CLI runs was 7,307,264 bytes. The CLI skips listener startup
and the experiment did not control filesystem caches.

The release stress tests passed two million structured previews, two million
alignment comparisons and 2,048 simulated minutes (1,843,200 presses). These
workloads use the test binary from the paired comparison. The ordinary suite
and cross-target builds include the subsequent personal-file changes.

## Dictionary audit

**0.11.0 follow-up.** The [candidate replay](DISTRIBUTION.md#0110-candidate-verification)
resolved the 19 mismatches reported below with the same shard and case count.

The overlapping shard `0/2048` passed 2,215 cases on both revisions. The
larger `0/64` exploratory test **failed on both revisions**. Of 14,126
entries, 32 were unsupported on this simulated keyboard. Each build ran
70,475 cases, recovered 13,956 opposite-layout words and abstained on 134.
Comparing the failure lines byte for byte yielded the same 19 mismatches.
The dictionary hypotheses for `fele`, `juts`, `kome`, `welk` and נואף lose
to common alternatives. The [Moonshot report](MOONSHOT-REPORT.md) describes
this tradeoff. A dictionary listing alone cannot resolve whether a user
intended a rare word or a typo. The audit still asserts zero failures.
Other shards were not run.

```sh
RECAST_DICTIONARY_SHARD=0/2048 cargo test --locked --release --bin recast dictionary_typing -- --ignored --nocapture
RECAST_DICTIONARY_SHARD=0/64 cargo test --locked --release --bin recast dictionary_typing -- --ignored --nocapture
```

## Current verification and limits

Run the first verification commands above, replacing the individual CLI
filter with `omega_holdout` for all three panels. Additional checks follow.

```sh
cargo test --release --locked --bin recast benchmark_capture_allocations -- --ignored --nocapture
cargo test --release --locked --bin recast benchmark_prepared_spelling -- --ignored --nocapture
cargo test --release --locked --bin recast moonshot_idle -- --ignored --nocapture
cargo test --locked --test cli omega_holdout -- --nocapture
cargo test --locked --test cli personal_export
node scripts/test_native_editing.cjs
node scripts/test_gnome_extension.cjs
python3 -m unittest discover -s scripts -p 'test_*.py'
rustup run 1.100.0 cargo build --locked --offline --target x86_64-pc-windows-gnu
rustup run 1.100.0 cargo test --locked --offline --target x86_64-pc-windows-gnu --no-run
x86_64-w64-mingw32-objdump -h target/x86_64-pc-windows-gnu/debug/recast.exe | grep ' .rsrc '
```

Native Apple Silicon verification passed 599 unit tests, 17 CLI tests,
the macOS input-source probe, formatting and Clippy. The ordinary suite
skips 24 opt-in tests. The 68 Python tests and 10 JavaScript fixture outcome
checks passed. The GNOME protocol fixture passed. The macOS modifier test
constructed events without posting them. Cross-target Clippy passed
for Linux GNU, Windows GNU and Intel macOS. The Windows executable and test binaries linked and the
executable contained a resource section. The existing Cargo future
compatibility warning for `block 0.1.6` remains.

These results leave several questions open.

- Native editor, terminal, clipboard and physical keyboard delivery across
  platforms remain unverified. The JavaScript tests validate fixture logic.
  A reused focus identity and identical visible suffix can still conceal
  a different document. Native editing APIs cannot atomically bind every
  stage of verification, write and acknowledgement.
- The current spelling model still makes wrong edits. The three new CLI
  panels were used during development. Independent, longitudinal bilingual
  evaluation remains necessary. The local pace estimate does not establish
  long-term personalization quality. Sensitive-field protection depends on
  the platform exposing that information.
- The historical audit, hardware cache measurements, full native capture
  allocation counts, true cold daemon startup and steady-state daemon memory
  remain incomplete. Simulation cannot establish zero lost keystrokes or
  zero destructive edits on real desktops.
