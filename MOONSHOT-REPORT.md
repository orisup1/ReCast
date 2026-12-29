# ReCast Moonshot release report

**One host correction now stays one correction.** In the scripted Linux editor,
ReCast read `left recieve Next` while the host fixed it. The old helper produced
`left receive Nextreceive Next`. The patched helper leaves `left receive Next`
and the caret at 17, without starting a write. The same race during selection
conversion produced `left שלוםאבגד right`. Now the composed `left אבגד right`
survives.

**Local result.** [Scripted destructive outcomes](#scripted-delivery-results)
fell from 11,121 to zero in 100,000 helper trials. [Independent accuracy](#judgment-and-recall)
was unchanged. Median [Space-to-buffer p95](#release-timing) improved 6.1%
across ten pairs, with a slower worst sample. The [wider audit](#wider-dictionary-replay)
still has 19 existing failures. [Native validation](#remaining-release-checks)
is outstanding. [Reproduction](#verification-and-reproduction) and
[rollback](#patch-surface-and-rollback) are below.

**Scope.** Local changes on `features`, v0.10.0, Rust 2021, HEAD `d3296bf`.
Only the untracked brief was present initially. Local `origin/features` was three
commits ahead. I inspected `d718532` (macOS focus), `8adcafb` (preview and
settings) and `c35f9c7` (conversational spelling). None were merged or tested
as part of this build. No deployment, permission changes, native input
generation, real keystroke recording, network lookup or clipboard access.

## Findings, in priority order

| Risk | Observed frequency in deliberate reproductions | Confidence and cost | Decision |
|---|---|---|---|
| Duplicate text after a stale read | 11,121/11,121 injected same-size host races | High in fixture, two extra bounded reads across the two APIs | Recheck the exact range, focus and offsets before insertion |
| Protected input entering timing storage | 1/1 simulated focus transition mid-word with timing enabled | High in engine, extra focus queries only when sampling | Check permission before timing each press and release, even with no app rules |
| Editing a second field in one window | Old resolver treated two different controls as equal | Identity defect reproduced, native wrong-field edit unproven, additional helper IPC | Pin known field and window during capture and preflight. Reject missing or changed known fields |
| Stale conversion and context after leaving the field | 1/1 gated departure, even after returning | High in engine, small state change | Retire the action, pending learning, phrase and language run |
| Cancellation blocked by permission probe | 1/1 deliberately stalled probe held the typing lock | High in engine, small refactor | Query unlocked, recheck generation, event revision and replacement state |
| Capitalized prefix erased | 1/60 development names and 1/50 independent names lost their prefix | High on those inputs, small policy change | Decline destructive merged-word fallback on a capitalized English prefix with only 2–3 remaining keys |
| Repeated worker startup and pipe sleeps | Each idle-to-active transition and each blocked helper read | Measured below, one extra idle thread | Reuse a sleeping worker and poll existing nonblocking pipes until the deadline |

The frequencies describe deliberately constructed conditions. They cannot
estimate prevalence for ordinary typing. AT-SPI offers no atomic compare-and-replace.
A change after the last check or a provider failure after insertion can still
leave both texts. No test establishes universal password detection or guarantees
that keyboard replay in a window without field identity is safe against a
programmatic field switch.

## One minute, replayable without a keyboard

[Engine traces](src/platform/engine/tests/moonshot.rs#L81) use actual press,
release, planning, replacement and undo handlers with a simulated editor.
The first trace runs both with ordinary delivery and with the capital N arriving
while search is stopped. The table gives visible **additions** after settlement.
`␠` denotes Space. Carets are cumulative Unicode scalar offsets at the end.
These examples contain only BMP characters. A capital means Shift plus its
US physical key, `!` means Shift+1, `_` Shift+minus and `:` Shift+semicolon.
The simulator represents those punctuation keys by their printed symbols.
Personalization and statistics are off throughout. The learning column describes
what may enter session context or become eligible for opt-in learning.

| Physical keys and event | Visible addition | Caret | Layout | Undo and learning |
|---|---|---:|---|---|
| US `akuo␠` | `שלום␠` | 5 | HE | Layout undo available. Pair pending |
| `guko␠` without a pause | `עולם␠` | 10 | HE | Verified suffix allows undo. Prior fix retained, Hebrew context |
| Ctrl+Space, simulated US switch | unchanged | 10 | EN | Chord ends earlier undo |
| `Recieve!␠Noa` | `Receive!␠Noa` | 22 | EN | Spelling undo preserves Noa. Sentence punctuation ends phrase context |
| `␠user_id␠` | `␠user_id␠` | 31 | EN | Within suffix bound. No identifier repair or correction pair |
| `https://example.org␠` | `https://example.org␠` | 51 | EN | Still within 32 following characters. No URL repair |
| `Zeltvorn␠` | `Zeltvorn␠` | 60 | EN | Suffix expired. No surname repair |
| `Mix`, Ctrl+Shift to HE, `guko␠` | `Mixעולם␠` | 68 | HE | No cross-layout undo or pair |
| Simulated switch to US, `to␠` | `to␠` | 71 | EN | Ambiguous `to` / `אם` kept, no repair pair |

Separate traces avoid using an expired undo or a suppressed spelling as a fresh
test. Each starts in English with a fresh editor.

| Keys or scheduling | Final visible text and caret | Undo and learning |
|---|---|---|
| `recieve␠`, then double Left Ctrl | `receive␠` at 8, then `recieve␠` at 8 | Eligible fix consumed. Session suppression, no positive vote |
| Retype `recieve␠`, then `keyb`, tap Right Shift | `recieve␠recieve␠keyboard` at 24 | No second automatic rewrite. Completion undo can restore the prefix. Acceptance awaits a boundary |
| `keyboard␠recieve␠`, change fields during search and return | `keyboard␠recieve␠` at 17, then a fresh typo fixes normally | First divergent state was a stale double-tap action. No action or learning remains |
| Delay focus reply after `recieve␠`, click into a second window and type `recieve` | Old window unchanged at 8. New window at 7, then `receive␠` at 8 only after its own Space | Newer reply wins. Only the new fix can teach or undo |
| Terminal `keyboad␠`, Enter while edit pending | `keyboad␠` and one newline at 9 | No undo or learning. No replay of Enter |
| Stall `recieve␠`, add 48 copies of `to␠`, Enter | Original and all 48 additions plus one newline at 153 | 32 waiting checks maximum, zero after Enter. No writes |

## Why the fix reaches the right text

- **Successful layout repair.** [Capture](src/platform/engine/event_handler.rs#L420)
  checks focus and policy. [Space](src/platform/engine/correction_pipeline.rs#L165)
  enqueues the keys. [Planning](src/dictionary/mod.rs#L1075) considers explicit
  [abbreviations](src/complete.rs#L906), layout readings, learned actions and
  spelling. [Selection](src/dictionary/mod.rs#L1541) compares competing plans
  with keeping the text through the [lead check](src/intent.rs#L316). For
  `akuo` the Hebrew reading wins. [Delivery](src/platform/engine/injection.rs#L528)
  revalidates focus and layout. A successful replacement creates an undo
  payload and a pending pair. The next trusted input can retain it.
- **Harmful repair.** `Regev` survived whole-word checking. The
  [merged-token fallback](src/dictionary/mod.rs#L2765) then recognized
  `reg` and interpreted `ev` as `קה`, discarding all five source letters.
  The new guard prevents that plan before a layout change, history entry or
  correction vote. Lowercase `regev` retains existing behavior.
- **Miss.** `calender` is a competing real spelling. In the frozen evaluation
  the desired result is `calendar`. [Spelling](src/spell/mod.rs#L479) also
  scores the literal input. It survives, so no injection, repair undo or
  positive correction pair occurs. Use explicit spelling to inspect candidates.
- **Canceled repair.** A search can finish after focus moves.
  [Validation](src/platform/engine/correction_pipeline.rs#L580) discards
  obsolete work and clears old context on confirmed departure. A final
  [generation and focus check](src/platform/engine/injection.rs#L412)
  protects actual injection. A simulated mutation followed by a lost response
  leaves `receive␠` exactly once, no accepted history, no pending learning
  and no undo. Status reports unconfirmed delivery.

Linux keeps the compositor's app ID and [pins the field](src/layout/linux.rs#L379)
when available. [Preflight](src/layout/desktop.rs#L191) refuses mismatches,
password roles and lost known targets. A stable unsupported control can still
use the keyboard route for an ordinary edit. A missing control throughout
can leave only window-level checks. Busy helpers can therefore cost a fix.
Hyprland/Sway timeouts cannot substitute a different application identity.
[Linux delivery](src/platform/linux.rs#L381) preserves native, Wayland and
paced uinput paths. [macOS AX](src/platform/macos.rs#L1378) and
[Windows Edit/RichEdit](src/platform/windows.rs#L614) retain native validation.
Keyboard submission is distinct from an editor-confirmed write.

## Scripted delivery results

The [seeded helper replay](scripts/test_linux_desktop.py#L238) uses Python
3.14, seed `0xDEC19`, repeated neighboring tokens, tails beyond the caret,
emoji, combining marks, Hebrew punctuation and suffix sizes 0, 1, 31, 32, 33.
The first baseline failure was trial 5, a stale same-size read. The minimal
[selection and suffix tests](scripts/test_linux_desktop.py#L203) reproduce
it without randomness. [Both edit paths](scripts/linux_desktop.py#L63)
now recheck the bounded text immediately before insertion.

| AT-SPI fake provider | Trials | Old destructive results | Confirmed | Applied but acknowledgment lost | Canceled or rolled back | New destructive results |
|---|---:|---:|---:|---:|---:|---:|
| English spelling, `recieve` | 24,904 | 2,743 | 2,774 | 2,781 | 19,349 | 0 |
| English spelling, `keyboad` | 24,898 | 2,742 | 2,753 | 2,810 | 19,335 | 0 |
| US to Hebrew, `akuo` | 24,918 | 2,790 | 2,819 | 2,733 | 19,366 | 0 |
| Hebrew spelling, `שלוום` | 25,280 | 2,846 | 2,874 | 2,769 | 19,637 | 0 |
| Total | 100,000 | 11,121 | 11,220 | 11,093 | 77,687 | 0 |

The 77,687 include 11,228 typing interruptions, 11,121 stale host reads,
11,116 refused deletions, 11,069 selections, 11,068 focus losses, 11,055
refused insertions and 11,030 mismatched originals. This checks final text,
caret and result for nine scripted schedules on one helper. No claim about
100,000 native edits or full-engine interleavings follows from this result.
The engine separately accepted all four supported suffix lengths and declined
33, declined continued typing on the unverified route, and round-tripped a
64 KiB UTF-8 replacement using UTF-16 selection offsets after a non-BMP prefix.
An additional Hebrew letter exceeded the byte limit and was rejected.

## Judgment and recall

The [actual loader](src/dictionary/mod.rs#L4686) replays desired outputs using
the indicated layout, sequence history and application mode. Of 28 historical
fifth-column errors (4 unwanted, 15 missed, 9 wrong), 16 are resolved by
reviewed updates. Line 99 changed from a wrong repair to abstention. All 17
updates match their prior baselines. Both revisions give **50/62 correct,
3 wrong, 9 missed, 0/96 unwanted**, 94.3% precision and 80.6% recall. The
evaluation, updates and development labels are unchanged.

The [79 new cases](tests/data/moonshot.tsv) are hand-authored synthetic intentions
with US/Hebrew key-position pairs. They were frozen before the experiments,
SHA-256 `0c04a0dbb1c7202b9111fec9d1ac84f5bc8e1057c9162f1b2a9a11144403bf69`.
The four-column file contains only inputs and desired text. The
[test](src/dictionary/calibration.rs#L396) checks each observed discrepancy
separately. The [title panels](tests/data/moonshot-titles.txt) contain synthetic
names, controls and an independent list of names on lines 1–3. Line 4 uses
[Hermit Dave's FrequencyWords](licenses/frequencywords.txt) under CC BY-SA 4.0.
With Python 3.14 and Random(0xA11CE), sample 200 from the first 5,000 lowercase
ASCII alphabetic entries of length 4–6 in en_freq.txt. For each draw, insert
one uniformly chosen lowercase letter at a random offset 1 through length,
drawing the offset first. Title-case the typo and target. These are intended
typos even when the synthetic result is also a word.

The following counts apply to both revisions. Language is the active layout.
The feature groups describe the intended transformation, determined by exact
opposite reading, same-script repair or opposite-script repair. Kept counts
include names, technical strings, contractions, inflections and real-word
collisions. Planner trials assume successful delivery.

| Corpus and layout | Correctly kept / keep trials | Layout correct / wanted | Same-script correct / wrong / missed | Combined correct / wrong / missed |
|---|---:|---:|---:|---:|
| Development EN | 490/490 | 43/43 | 133/0/0 | 2/0/0 |
| Development HE | 83/83 | 54/54 | 8/0/0 | 118/0/0 |
| Evaluation EN | 57/57 | — | 22/0/1 | 2/2/4 |
| Evaluation HE | 39/39 | — | 4/0/4 | 22/1/0 |
| New challenge EN | 34/36 | 4/4 | 7/1/0 | 2/1/0 |
| New challenge HE | 15/15 | 4/4 | 3/0/3 | 3/0/0 |

The new challenge still has two unwanted changes (`Nivon` becomes `Nixon`,
`Shaked` becomes `Shake`). `invocaton` becomes `invitation` instead of
`invocation`. `neuuo` reaches `מקוום` without the additional repair to `מקום`.
`חבריים`, `מקוום` and `איחורם` remain unchanged. An apparent typo can be a
plausible Hebrew form. Layout evidence alone does not settle intended spelling.

| Additional title-case trials | Before | Kept patch |
|---|---:|---:|
| Development names, unwanted | 12/60 | 11/60 |
| Independent names, unwanted | 15/50 | 14/50 |
| Capitalized typos, correct / wrong / missed | 30/1/3 | 30/1/3 |
| Extra letters, correct / wrong / missed | 170/15/15 | 170/15/15 |

The two saved names were `Regev` and `Orenna` (previously `ממש`). This falls
short of halving unwanted changes. No labeled input newly failed in the retained
patch. The trade-off is real for intentionally merged text. For example,
`Keyev` now stays literal instead of deleting `Key` and keeping just `קה`.
`Keyakuo` and `Theakuo` still produce `שלום` under the existing last-word rule.

**Experiments removed.** A general guard against shortening an unknown
capitalized word improved the two name lists to 5 and 9 unwanted edits, but
cut extra-letter recovery from 170 to 15. A narrower probe requiring a Hebrew
dictionary match for an approximate transliteration recovered 160. Its ten lost
fixes were `Ghene`, `Arenab`, `Dirat`, `Relayi`, `Glwen`, `Swasy`, `Reupay`,
`Heolena`, `Shnaw` and `Greim`. Both guards were discarded. The shipped rule
does not attempt to identify people. `Liron` can still become `Lion`.

In a disposable copy of the baseline I removed one signal at a time from the
local candidate search and replayed the three corpora. Each cell gives
correct / unwanted / wrong / missed. All other gates stayed in place.

| Removed signal | Development | Evaluation | New challenge |
|---|---:|---:|---:|
| None | 358/0/0/0 | 50/0/3/9 | 23/2/2/3 |
| English log-rank prior in score, rank gates retained | 323/1/4/31 | 48/0/3/11 | 22/2/1/5 |
| English derivatives and inferred Hebrew spelling stems | 349/2/6/3 | 49/0/3/10 | 23/2/2/3 |
| Neighbor substitution discounts in both layouts | 352/2/2/4 | 52/0/3/7 | 23/2/2/3 |
| Recent language run | 353/0/0/5 | 50/0/3/9 | 23/2/2/3 |
| Keep-original competition in the two spellers | 358/0/0/0 | 50/5/6/6 | 23/3/2/3 |
| Phrase context | 356/0/0/2 | 50/0/3/9 | 23/2/2/3 |

Disabling proximity recovered two evaluation items but damaged development
performance. Removing the keep option (score set to 1e6) traded abstentions
for bad edits. No broad score, threshold, word list, model or exception was
changed using held-out data. The signal experiment is not a runtime mode.

## First use and privacy

1. Start with `recast --status`. Check whether the report is live or offline,
   whether correction and spelling are enabled, the app mode and the detected
   layouts. Use standard US and Hebrew. Native GNOME Wayland also requires the
   [Shell extension](integrations/README.md) and an accessible field.
2. If capture fails, check Linux keyboard device and uinput access, group
   membership and a fresh login. On macOS check Accessibility and Input
   Monitoring for the running copy. On Windows try an ordinary editable
   non-elevated control. Enable the application's accessibility bridge for
   extended edits on Linux. No permissions were changed in this review.
3. In Practice, `akuo␠` should become `שלום␠`. Review the last recorded automatic
   check for a refusal, uncertain write, keyboard submission or verified edit.
   Bypassed checks can leave an older outcome visible. Inspect unconfirmed text
   before acting again. Use `recast --explain=--quiet --layout en` to preview a
   literal flag, including strings that are also commands.
4. On a wrong fix, use double Ctrl while the repair is eligible. The same
   gesture can convert unchanged text. Set a separate Ctrl key for Undo only
   to avoid conversion. A shared single tap waits 500 ms. The configured
   spelling shortcut provides manual alternatives. No new shortcut, popup or
   preference is required.

[Status](src/status.rs#L341) carries a category, never the last word or its
candidates. It can still identify an application and configuration paths.
History is in memory, live logging is explicit, and debug output may persist
in service logs. The offline preview argument can appear in shell history.
[Undo suppression](src/complete.rs#L1149) remembers up to 256 words until
restart or eviction. Undo does not append legacy exceptions. Ignore persists
an explicit rule. If personalization is enabled, [rejection](src/personal.rs#L642)
can reduce pair evidence. [Persistence](src/personal.rs#L883) separately gates
word counts, confusion pairs and key/digraph timings versus aggregate rule
statistics. Turning learning off does not erase earlier files.

The synthetic sentinel tests cover exclusions, protected entry, the mid-word
transition, pause, opt-out, live logs, child stdout/stderr, history, status,
pending learning, legacy exceptions and the personal directory after flushing.
Existing tests cover saved pair aging and reload. They do not certify every
host credential control. Exclude sensitive applications. Debug mode was not
treated as a safe logging channel.


Separate clean-home processes ran an offline preview of `sentinelquartz` with
context `sentineljade`, followed by status, with personalization first enabled
and then disabled. Neither subsequent status nor files in that home contained
the sentinels. No personal directory was created. The CLI tests also distinguish
the shared 500 ms wait from immediate single-tap undo with separate bindings.

## Wider dictionary replay

**0.11.0 follow-up.** The [candidate replay](DISTRIBUTION.md#0110-candidate-verification)
passed the larger shard after corrections to short-word and layout decisions.
The comparison below records the earlier revisions.

**One exploratory test still fails on both revisions.** Shard `0/64` of the
[typing audit](src/platform/engine/tests/dictionary_typing.rs) drew 14,126
entries, of which ten could not round-trip through the simulated keys. Across
70,585 cases the two runs had the same 19 failures, including the same text and
punctuation. The 14,116 opposite-layout attempts recovered 13,978 words,
abstained 134 times and returned four wrong words. The other 56,469 cases
included five labeled controls and 15 unwanted edits under the assumption that
every dictionary entry was intended.

| Intended entry | Actual text | Failing scenarios |
|---|---|---|
| `fele` | `feel` | Space, punctuation, backspace and retype, wrong layout |
| `juts` | `just` | Same four |
| `kome` | `come` | Same four |
| `welk` | `well` | Same four |
| `נואף` | `but;` | Space, punctuation, backspace and retype |

For `juts`, the unranked word loses to a transposition with cost 60 and
frequency rank 38. The spelling lead is 19.37. For `נואף` the alternate
reading has a rank of 35 for `but` plus punctuation. These examples expose
the cost of prioritizing common vocabulary. Membership alone cannot establish
the intended spelling. No policy was fitted to this audit. The smaller,
overlapping shard `0/2048` passed on both revisions with 442 entries, 2,215
cases, 436 recovered and six abstentions. The other shards were not run.

## Release timing

The [delivery test](src/platform/engine/tests/moonshot.rs#L270) drives the real
engine and a synthetic editor on the same Linux laptop, using locked release
builds with fat LTO. After other checks finished, I ran the baseline and then
the patch for each comparison. The powersave governor stayed unchanged.
The clock starts on the simulated physical Space press after `recieve`. The acknowledgment gate fires just after
buffer mutation. It includes thread and test-channel handoffs. Screen paint
and OS delivery are unmeasured. Capture is press-handler time. Worker arrival
is cumulative from Space, so adding those two rows would double-count capture.

| Route or stage | n per version | Old p50 / p95 / p99 / max, µs | New p50 / p95 / p99 / max, µs |
|---|---:|---|---|
| Space capture | 500 | 85 / 121 / 143 / 189 | 12 / 17 / 33 / 125 |
| Worker arrival | 500 | 243 / 319 / 363 / 429 | 135 / 171 / 196 / 352 |
| Candidate search | 500 | 560 / 672 / 956 / 1243 | 561 / 653 / 802 / 1010 |
| Validation and delivery setup | 500 | 293 / 364 / 415 / 770 | 337 / 424 / 446 / 488 |
| Editor | 500 | 48 / 147 / 157 / 185 | 50 / 152 / 169 / 224 |
| **Space to buffer** | **500** | **1160 / 1412 / 1621 / 1959** | **1089 / 1314 / 1414 / 1854** |
| Total with extra 10 ms in editor | 50 | 11425 / 11698 / 11737 / 11737 | 11455 / 11662 / 12086 / 12086 |
| Verified, immediate `next` | 100 | 1244 / 1515 / 1604 / 1683 | 1041 / 1248 / 1403 / 1870 |
| Unverified, immediate `next` | 100 | 1395 / 1477 / 1489 / 1513 | 1257 / 1335 / 1341 / 1386 |
| Verified, held Space for 125 ms | 8 | 1392 / 1561 / — / 1561 | 1176 / 1259 / — / 1259 |
| Python helper echo | 1,000 | 1130 / 1210 / 1237 / 1297 | 74 / 109 / 164 / 379 |

Each build completed all 658 simulated edits that required verification. All 100 unverified
continuations canceled with the original and suffix intact. The cancellation
time includes up to a polling interval of roughly 1 ms. The eight held-Space
edits completed before key release. Their p95 is the maximum. The helper echoed a
private JSON request on warm pipes without AT-SPI or an editor. Replacing fixed
sleeps with readiness polling cut that p95 by 91%. Reusing a sleeping worker
reduced Space capture p95 by 86%. Total p95 improved 7% in the first pair.
Validation p95 increased and delayed-editor p99 worsened. These results do
not demonstrate a 30% gain on the slowest native route.

A two-second idle test after the first fix recorded zero CPU ticks on both
builds (100 ticks/s). Test-process resident memory was 7,116 versus 7,320 KiB,
with two versus three threads. These single samples include the test harness.
The stripped Linux executable grew from 22,515,528 to 22,556,288 bytes
(+40,760 bytes, 0.18%). No daemon-wide memory or battery claim follows.

A separate steady-state `keyboard ` capture benchmark used 100 warm-ups then
20,000 samples. It timed each press and release together. The focus benchmark
queried foreground metadata only, with 100/100 replies on each revision.
Helper startup is asynchronous and these short runs do not ensure a warm
accessibility provider. Both benchmarks report p50 / p95 / maximum in µs.

| Measurement | Old | New |
|---|---|---|
| Mean letter cost within a sample | 2.79 / 3.93 / 18.77 | 2.90 / 4.07 / 118.34 |
| Space handler | 92.27 / 134.21 / 539.03 | 14.16 / 19.16 / 1040.47 |
| Focus metadata | 208.68 / 315.52 / 2064.44 | 201.25 / 292.93 / 2154.00 |

Worst-case capture grew even as Space p95 fell. These wall-clock samples
include scheduling. They cannot bound the time a busy desktop may take.

**Repeatability.** I repeated the delivery pair nine more times, reversing
which build ran first each time. All 5,000 ordinary and 500 delayed edits per
build completed, counting the original pair. The first edit in each process
includes worker startup. It is included in the run percentiles, with 499
subsequent edits. These are medians of ten per-run measurements, except for
the worst sample. No disk caches were flushed.

| Metric, µs | Old | New | Runs with a lower new value |
|---|---:|---:|---:|
| First edit | 1,895 | 1,935 | 4/10 |
| Capture p95 | 143 | 17 | 10/10 |
| Space to buffer p50 | 1,249 | 1,111 | 10/10 |
| Space to buffer p95 | 1,487 | 1,396 | 9/10 |
| Space to buffer p99 | 1,572 | 1,510 | 8/10 |
| Worst ordinary sample | 3,310 | 6,209 | 4/10 lower run maxima |
| Delayed editor p95 | 11,698 | 11,553 | 10/10 |
| Worst delayed sample | 12,081 | 12,086 | 8/10 lower run maxima |

The median p95 reduction was 6.1% overall and 1.2% with the extra 10 ms.
There is no evidence of a first-use speedup. The longer worst sample remains
unexplained by these stage percentiles.

### What the slow samples cost

The broader `make bench` run overlapped other checks. Its spelling benchmark
(1,000 samples) measured 2.32 / 14.20 / 22.28 ms at p50 / p95 / max.
The 200 English spelling requests with context reached p95 31.93 ms. Hebrew
reached 1.77 ms. To isolate the costly input I alternated the two release
executables for each [English case](src/benchmarks.rs#L342) for 101 rounds,
discarding one warm-up per word. These times include process launch and the
whole offline preview in a clean home. They do not measure capture or paint.

| Preview word, 100 samples each | Old p50 / p95 / p99 / max, ms | New p50 / p95 / p99 / max, ms |
|---|---|---|
| `keyboad` | 13.25 / 14.54 / 15.34 / 16.94 | 13.27 / 14.60 / 15.90 / 16.89 |
| `baye` | 11.13 / 12.46 / 12.84 / 13.17 | 11.34 / 12.23 / 13.01 / 13.42 |
| `yuo` | 5.78 / 6.62 / 7.39 / 7.82 | 5.89 / 6.60 / 7.45 / 7.54 |
| `comqztxr` | 41.80 / 45.07 / 46.46 / 50.43 | 42.15 / 45.06 / 50.07 / 63.90 |
| `speling` | 11.33 / 12.84 / 14.17 / 14.34 | 11.64 / 12.93 / 13.56 / 14.75 |

Eight letters unlock a [third edit](src/spell/mod.rs#L1268) and a larger
[opening search](src/spell/mod.rs#L1132). The winning `computer` needs the
entire 300 cost budget. In a second alternating trial, p95 was 44.67 ms for
three edits and 13.60 ms for two. The two-edit run missed all 100 repairs.
Search depth stayed unchanged. Another residual risk on both builds is
`i would like to thank yuo`. The exact Hebrew reading `טום` (rank 930)
preempts English context. This timing case is outside the scored challenge.

```sh
RECAST_SPELL_DIST=3 target/release/recast --explain comqztxr --layout en --context 'this is my'
RECAST_SPELL_DIST=2 target/release/recast --explain comqztxr --layout en --context 'this is my'
```

## Verification and reproduction

Linux x86-64, Intel Core i7-10875H, Rust 1.97.1, Python 3.14.10, Node 26.13.1.
The installed Rust targets were the host, x86-64 Apple Darwin and Windows GNU.
The checkout guidance still said v0.8.0. Cargo, CI and the executable take
precedence. No changes to the lockfile, settings schema or word lists.

- Initial tests on `d3296bf` passed 544 unit tests, with 12 ignored. Parallel
  CLI testing passed 15/16 twice. A peer executable failed to spawn with
  `ETXTBSY`. A serial rerun passed 16/16. The Linux peer fixture now uses
  the same hard-link approach as the other isolated executable fixture to
  avoid a writable descriptor across a parallel fork.
- With the final portable assertions, baseline passed 8/11 Moonshot checks.
  Protected input, stale actions and the stalled permission check failed.
  The separate two-field identity test exposed the old window-only equality.
  Four of 29 Linux helper tests failed on baseline, including the seeded replay.
- Final Linux debug run passed 559 unit tests, 17 ignored, and 16 CLI tests.
  The release build passed the same 559 unit and 16 CLI tests. All 11 non-ignored
  Moonshot tests passed in release. The independent evaluation, title panels,
  continuation, idle sample, 12 benchmarks and calibration ran separately.
  The wide dictionary replay above is the outstanding failed exploratory check.
- Formatting, whitespace checks, all three Clippy runs, the Linux release build,
  64 Python tests, GNOME protocol checks and eight native-editing fixture
  outcomes passed. Python includes Makefile and macOS deployment fixtures.
  macOS reported a future-compatibility warning for `block 0.1.6`. The Windows
  cross-check reported a missing resource embedding tool. Neither cross-check
  builds or runs a signed native package. The offline Cargo file list includes
  the new fixtures and, with `--allow-dirty`, the untracked brief. No package
  was distributed.

Run in the checkout, with the larger audit last because it exits nonzero.

```sh
cargo fmt --all -- --check
cargo test --locked
cargo clippy --all-targets -- -D warnings
cargo clippy --target x86_64-apple-darwin --all-targets -- -D warnings
cargo clippy --target x86_64-pc-windows-gnu --all-targets -- -D warnings
cargo build --release --locked
cargo test --release --locked --bin recast
cargo test --release --locked --test cli
python3 -m unittest discover -s scripts -p 'test_*.py'
node scripts/test_gnome_extension.cjs
node scripts/test_native_editing.cjs
bash -n scripts/package_hspell_sources.sh
bash -n src/platform/deploy-macos.sh
cargo package --locked --list --allow-dirty --offline
git diff --check
make bench
make calibrate
cargo test --locked independent_correction_evaluation -- --nocapture
cargo test --locked --release --bin recast moonshot -- --nocapture
cargo test --locked --release --bin recast moonshot -- --ignored --nocapture --test-threads=1
RECAST_DICTIONARY_SHARD=0/2048 cargo test --locked --release --bin recast dictionary_typing -- --ignored --nocapture
RECAST_DICTIONARY_SHARD=0/64 cargo test --locked --release --bin recast dictionary_typing -- --ignored --nocapture
```

### Recreate the comparison

Export a clean baseline. Build its executable before copying the test harness.
The two dropped assertions only refer to the new diagnostic enum. The Python
splice exposes the same echo process to the old pipe loop, preserving its sleeps.

```sh
base=$(mktemp -d)
git archive d3296bf | tar -xC "$base"
(cd "$base" && cargo build --locked --release)
cp src/platform/engine/tests.rs "$base/src/platform/engine/"
cp src/dictionary/calibration.rs "$base/src/dictionary/"
cp tests/data/moonshot* "$base/tests/data/"
cp scripts/test_linux_desktop.py "$base/scripts/"
f=src/platform/engine/tests/moonshot.rs
sed '/^    assert_eq!($/{N;/last_check.lock/{N;N;d;};}' "$f" >"$base/$f"
python3 - "$base" <<'PY'
from pathlib import Path
import sys
src = Path('src/layout/desktop.rs')
target = Path(sys.argv[1]) / src
old, new = target.read_text(), src.read_text()
def start(text):
    return text.index('    fn start()')
def end(text):
    return text.index('            .stdin(Stdio::piped())')
echo = new.index('#[test]\n#[ignore = "synthetic helper IPC')
target.write_text(old[:start(old)] + new[start(new):end(new)] + old[end(old):]
                  + '\n' + new[echo:])
PY
(cd "$base" && cargo test --locked --bin recast moonshot -- --nocapture)
(cd "$base" && python3 -m unittest discover -s scripts -p test_linux_desktop.py)
```

Expect the two baseline suites to fail as described. For each of the following
filters run the release test once in each tree before proceeding to the next.
The measured runs used the corresponding Cargo-built test binaries directly.

```sh
for filter in benchmark_moonshot_delivery benchmark_helper_roundtrip \
              moonshot_continuation moonshot_idle benchmark_engine_typing benchmark_focus_queries
do
    for tree in "$base" "$PWD"
    do
        (cd "$tree" && cargo test --release --locked --bin recast "$filter" -- --ignored --nocapture --test-threads=1)
    done
done
```

## Patch surface and rollback

- Shared policy and regression harness in `src/platform/engine/` cover
  `mod.rs`, `platform.rs`, `event_handler.rs`, `gesture_detector.rs`,
  `correction_pipeline.rs`, `injection.rs`, `tests.rs` and `tests/moonshot.rs`.
- Linux field identity and IPC touch `Cargo.toml` (existing nix poll feature),
  `src/layout/{desktop,linux}.rs`, `src/platform/linux.rs` and
  `scripts/{linux_desktop,test_linux_desktop}.py`. The common status interface
  also touches `src/platform/{mod,macos,windows}.rs`.
- Planner and diagnostics touch `src/dictionary/{mod,calibration}.rs`,
  `src/{main,explain,status,types}.rs`, `tests/cli.rs`,
  `tests/data/{moonshot.tsv,moonshot-titles.txt}` and `licenses/frequencywords.txt`.
- Documentation includes this report, `README.md`, `integrations/README.md`,
  `CORRECTION-UX.md` and `PERFORMANCE.md`.

No running installation changed. To recover the old executable without touching
the working tree, export a new directory and build the starting revision there.
There is no data migration. The old binary includes the reproduced defects.

```sh
scratch=$(mktemp -d)
git archive d3296bf | tar -xC "$scratch"
(cd "$scratch" && cargo build --locked --release && target/release/recast --version)
```

## Remaining release checks

The highest-value experiment is a two-field GTK editor with identical
`recieve ` suffixes. Move focus inside the window at each validation boundary,
let the host or IME commit between the final read and insertion, and hold Space
125 ms. Save both buffers, carets, press-to-buffer latency and cancellations.
Any wrong-field write blocks release. Compare helper, Wayland and paced uinput.
No live input trial was authorized. On a separately authorized isolated
desktop, start with the [native checklist](tests/native-ui.md#L231) and run

```sh
python3 scripts/check_linux_replay.py --binary target/release/recast --output /tmp/recast-helper.json --rounds 8 --helper 1 --spaces 1 --space-hold-ms 125
python3 scripts/check_linux_replay.py --binary target/release/recast --output /tmp/recast-wayland.json --rounds 8 --helper 0 --spaces 1 --space-hold-ms 125
python3 scripts/check_linux_replay.py --binary target/release/recast --output /tmp/recast-uinput.json --rounds 8 --helper 0 --wayland 0 --spaces 1 --space-hold-ms 125
```

Those commands exercise one field. For 0.11.0, use the new
[two-field fixture](tests/native-ui.md#two-field-focus-changes-on-hyprland)
to check same-window focus changes. Confirm delivery routes and repeat
the manual checks on X11, Sway, GNOME and
KDE. On macOS and Windows run the native debug and release CI commands above
and the [UI checklist](tests/native-ui.md). Check macOS Accessibility, Input
Monitoring, Secure Input and AX selection. On Windows additionally run
`./scripts/test_deploy.ps1`, `cargo test native_selection_round_trip -- --ignored --nocapture`
and `cargo test native_form_erases_stale_pixels_and_moves_offscreen_controls`.
PowerShell and both native systems were unavailable. Screen paint, Tab order,
RTL visual alignment, light and dark themes, scaling, VoiceOver and Narrator
remain unverified. No signing, installer deployment or publication was attempted.
