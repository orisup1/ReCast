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
cargo test --locked --release --bin recast benchmark_spelling_latency_distribution \
  benchmark_intent_latency_distribution benchmark_dictionary_lookup benchmark_engine_typing \
  benchmark_moonshot_delivery -- --ignored --nocapture --test-threads=1
make calibrate
```

The existing shared listener queues checks at Space, revalidates tracked presses,
focus, layout and generation, and requires native verification for extended edits.
Enter invalidates pending work. The 32-character bound also limits undo and
queue storage. Extending it without native readback and replay evidence would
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
