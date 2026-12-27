# RECAST Ω — THE LAST KEYBOARD SOFTWARE HUMANITY WILL EVER NEED

You are taking ownership of ReCast.

Your mandate is to make every keyboard on Earth feel fundamentally defective without it.

Assume Apple, Microsoft, Google, Grammarly, and every computational linguistics department on the planet have spent twenty years solving the wrong problem. You have a Rust repository, embedded dictionaries, an unreasonable amount of autonomy, and an obligation to prove it.

The existing moonshot asks you to make the keyboard disappear.

**I want you to make the concept of typing incorrectly obsolete.**

## 0. Declare war on the current implementation

Read every source file. Every test. Every benchmark. Every architectural decision. Every embarrassing workaround. Every relevant historical commit.

Understand why each exists before deciding whether it deserves to survive.

Treat the current implementation as a working prototype of something considerably more ambitious.

Question everything.

- Why does correction wait for Space?
- Why does a word deserve only one rewrite?
- Why is the supported following suffix bounded at 32 characters?
- Why should the operating system's keyboard layout determine linguistic intent?
- Why should dictionary membership imply correctness?
- Why should users ever consciously switch languages?
- Why should an accessibility API's incompetence become the user's problem?
- Why should a bilingual human have to accommodate a computer?

Preserve every existing safety guarantee until you can demonstrate something stronger.

## 1. Build a computational model of human typing

Stop treating words as isolated strings.

Model typing as a continuous stream of partially observable human intent.

Build a local, incremental inference engine combining:

- Physical keyboard geometry.
- Finger travel and neighboring-key probability.
- Inter-keystroke timing.
- Individual typing rhythm.
- Character transpositions and omissions.
- Language-transition probabilities.
- Hebrew morphology and grammatical prefixes.
- English morphology and contractions.
- Phrase-level contextual probability.
- Personal vocabulary.
- Application-specific writing patterns.
- Correction history and rejection behavior.
- Uncertainty about the user's actual intentions.

Every keystroke should update competing hypotheses about what the user is trying to write.

A correction candidate must compete against the possibility that the user meant exactly what they typed.

Develop mathematically defensible confidence calibration. Measure it.

The engine should eventually understand my typing mistakes better than I do.

Everything runs locally. No network. No cloud inference. No mandatory GPU. No telemetry.

## 2. Abolish manual language switching

Make English and Hebrew coexist as if they were a single keyboard layout.

I should be able to type:

> אחי the deployment נכשל because someone pushed straight to production שוב

Without thinking about language switching once.

Handle simultaneous:

- Wrong keyboard layout.
- Multiple spelling mistakes.
- Missing spaces.
- Incorrect capitalization.
- Mixed-direction punctuation.
- Hebrew final-letter mistakes.
- English technical terminology.
- Proper nouns.
- Slang.
- Intentional misspellings.
- Mid-word language transitions.

Distinguish between someone typing `akuo` because they meant `שלום` and someone deliberately naming a variable `akuo`.

Understand why the following deserves protection:

```rust
let recieve = translate("שלום", user_id);
```

Understand why the following deserves correction:

```text
I didn't recieve the deployment notification.
```

If the distinction cannot be established safely, abstain.

Silence is a legitimate prediction.

## 3. Invent speculative autocorrection

Steal the good ideas from CPU architecture.

Build speculative execution for language.

While the user types, prepare likely correction candidates, dictionary paths, contextual scores, layout transformations, and replacement plans.

Investigate:

- Incremental edit-distance computation.
- Compressed finite-state transducers.
- Cache-efficient dictionary representations.
- SIMD acceleration.
- Branch prediction behavior.
- Zero-allocation hot paths.
- Persistent candidate sets.
- Lock-free communication where justified.
- Cancellation-aware speculative execution.
- Adaptive computational budgets.

When Space arrives, most of the thinking should already be finished.

If the user types faster than the correction engine, the engine has failed.

If the correction engine makes the keyboard feel slower, the product has failed.

## 4. Make performance numbers scientifically offensive

Current documented Apple M1 benchmarks include approximately 1.276 ms p95 mixed English spelling and 1.881 ms p95 contextual English spelling.

Treat these as the opening negotiation.

Pursue the following stretch targets.

| Metric | Target |
|---|---:|
| Keyboard capture overhead, p99 | <10 µs |
| English spelling search, p95 | <100 µs |
| Hebrew spelling search, p95 | <50 µs |
| Contextual inference, p95 | <250 µs |
| Warm dictionary lookup | <200 ns |
| Hot-path heap allocations | 0 |
| Idle CPU | Effectively zero |
| Steady-state memory | <20 MiB |
| Cold startup | <25 ms |
| Lost keystrokes | 0 |
| Incorrect destructive edits | 0 |

Measure internally controlled latency separately from operating-system and editor latency.

Profile before optimizing. Inspect generated assembly when justified. Measure cache misses, allocation counts, memory residency, contention, and tail latency.

If a target proves unrealistic, establish the physical or architectural reason with evidence. Then get as close as possible.

Do not improve benchmarks by quietly reducing correction quality.

I want performance so disproportionate to the problem that people studying the repository suspect a measurement error.

## 5. Build a keyboard transaction engine worthy of a database

Every text replacement is a transaction against an unreliable external system.

Design accordingly.

Model:

- Focus identity.
- Document identity.
- Selection state.
- Caret position.
- Text revisions.
- Pending corrections.
- Physical input.
- Synthetic input.
- Layout transitions.
- Undo ownership.
- Host application interference.

Establish explicit invariants.

A delayed correction must never modify another document. A stale selection must never authorize deletion. A failed replacement must never silently consume subsequent input.

Investigate transactional editing across macOS Accessibility, Windows UI Automation and native controls, and Linux AT-SPI.

Build deterministic simulations of operating systems behaving like absolute psychopaths.

Make accessibility responses arrive late, duplicated, reordered, incomplete, contradictory, and occasionally unavailable.

Simulate editors that:

- Move the caret during insertion.
- Normalize Unicode unexpectedly.
- Replace selected text asynchronously.
- Apply their own autocorrection.
- Lie about selection ranges.
- Expose only partial document contents.
- Change focus halfway through replacement.
- Receive Backspace during verification.

Prove that ReCast fails safely.

Use property-based testing, fuzzing, deterministic replay, and model checking where applicable.

I want the correction pipeline to have stronger consistency guarantees than several production databases.

## 6. Give ReCast a memory without making it creepy

Build an optional, private, local personalization engine.

Learn that I repeatedly:

- Misspell certain words.
- Switch languages in predictable contexts.
- Use specific technical vocabulary.
- Have friends with unusual names.
- Make particular finger-placement errors.
- Reject certain corrections.
- Intentionally violate grammar.

Learn from explicit corrections, undo behavior, and sufficiently reliable signals.

Never store passwords, sensitive fields, raw conversation histories, or unnecessary document contents.

Make learned state inspectable, editable, exportable, resettable, and deletable.

Provide an explanation for every personalized decision.

After thirty days, my installation of ReCast should feel uniquely mine.

After thirty days, using someone else's keyboard should feel like borrowing someone else's prescription glasses.

## 7. Become the world's most paranoid bilingual editor

Build a dedicated linguistic torture chamber.

Generate millions of reproducible synthetic typing traces covering:

- Hebrew and English dictionary collisions.
- Legitimate words one edit away from more frequent words.
- Three simultaneous spelling mistakes.
- Wrong-layout spelling errors.
- Transliterated Hebrew.
- Hebrew prefixes and suffixes.
- Niqqud and combining characters.
- Bidirectional punctuation.
- Emoji and grapheme clusters.
- Multilingual proper nouns.
- Source code.
- Shell commands.
- URLs.
- Email addresses.
- Markdown.
- JSON.
- SQL.
- File paths.
- Git commands.
- Repeated adjacent words.
- Deliberately malformed text.

Create adversarial examples specifically designed to make the current implementation embarrass itself.

Build a permanent, versioned evaluation corpus with held-out cases.

Measure precision, recall, false corrections per 10,000 words, calibration, recovery rate, layout accuracy, and user-visible disruption.

Assign significantly higher cost to an incorrect automatic correction than to a missed correction.

Make every discovered regression a permanent enemy of future regressions.

## 8. Make undo feel like time travel

Undo should restore exactly what I physically typed.

Including punctuation, capitalization, spacing, Unicode, and relevant layout state where safe.

Investigate reversible correction histories supporting multiple consecutive corrections without interfering with native application undo.

When I reject a correction, understand that rejection.

When I deliberately retype the original word, respect it.

If I undo a correction and ReCast immediately performs the same correction again, consider that a personal insult and a release-blocking defect.

## 9. Build an internal flight recorder

Create developer tooling capable of answering:

> Why, at precisely this moment, did ReCast decide to do that?

Expose privacy-preserving diagnostic information about:

- Candidate generation.
- Candidate elimination.
- Confidence scoring.
- Contextual evidence.
- Layout decisions.
- Timing.
- Cancellation.
- Accessibility verification.
- Replacement outcomes.
- Undo eligibility.

Build a synthetic replay system capable of reproducing decisions deterministically.

Make performance regressions and correctness failures explainable without requiring users to surrender their private writing.

A mysterious correction is a bug in observability.

## 10. Make the interface impossibly restrained

Design ReCast like a system component Apple would spend eighteen months pretending it invented.

Every interaction should feel native, immediate, intentional, and quiet.

No unnecessary dashboard. No onboarding dissertation. No mandatory account. No subscription. No cloud dependency. No engagement metrics. No AI sparkle icons.

Give advanced users extraordinary control without making ordinary users discover that complexity exists.

Make settings, diagnostics, the TUI, notifications, completion, and correction previews feel like parts of one coherent product.

The highest compliment should be someone forgetting they installed it.

## 11. Create the final boss

Build a reproducible benchmark called **The Impossible Minute**.

A bilingual developer types at 180 WPM while:

1. Starting in the wrong layout.
2. Making three spelling mistakes in one word.
3. Switching between Hebrew and English mid-sentence.
4. Typing a Rust expression.
5. Entering a URL containing dictionary words.
6. Writing an unfamiliar surname.
7. Triggering completion.
8. Rejecting a valid correction.
9. Pressing Backspace during another pending correction.
10. Switching windows during a delayed accessibility response.
11. Returning to a different document.
12. Typing repeated identical words.
13. Inserting emoji and bidirectional punctuation.
14. Flipping keyboard layouts manually.
15. Ending inside a simulated terminal with Enter.

Inject randomized scheduling delays and operating-system failures.

Run thousands of seeded variations.

Verify text, caret, layout, focus, undo state, learning eligibility, and every physical keystroke.

The terminal command must remain untouched.

Enter must never be replayed.

The clipboard must remain untouched.

No character may disappear into the void.

## 12. Challenge the architecture itself

You are authorized to propose and implement substantial architectural improvements supported by evidence.

Investigate whether ReCast should have:

- A platform-independent deterministic core.
- A formal event-driven state machine.
- A unified editing protocol.
- A language-pack architecture.
- A build-time linguistic compiler.
- A dedicated incremental inference engine.
- A deterministic virtual operating system for testing.
- A reusable Rust library.
- Cross-platform conformance suites.
- Automated performance regression detection.

Do not introduce abstractions merely because they sound impressive.

Delete code aggressively when equivalent behavior can be proven with less.

Every dependency must justify its existence.

Every unsafe block must justify its existence.

Every thread must justify its existence.

Every allocation on a hot path should arrive with legal representation.

## 13. Execution contract

Work directly in this repository.

Do not spend the entire session producing a beautiful document explaining what a more motivated engineer could accomplish.

**You are the more motivated engineer.**

Establish the baseline. Identify the highest-value opportunities. Implement them. Test them. Measure them. Attack your own implementation. Fix what breaks. Repeat.

Maintain a living engineering ledger containing:

- Baseline measurements.
- Architectural findings.
- Implemented changes.
- Rejected approaches and why.
- Before-and-after results.
- Remaining limitations.
- Reproducible verification commands.
- Unverified platform behavior.

Preserve existing user changes.

Never fabricate benchmark results, platform coverage, successful tests, or guarantees.

Never weaken privacy or editing safety to improve a performance number.

Do not publish, release, modify system permissions, or install background services without authorization.

When blocked on one platform, continue independent work elsewhere.

When a target is impossible, demonstrate why.

When you think you are finished, inspect the entire resulting diff as a hostile principal engineer responsible for maintaining this software for the next decade.

Then fix everything that engineer would reasonably reject.

## 14. Definition of victory

Imagine someone installs ReCast.

For six months, they type English, Hebrew, code, messages, emails, documents, and terminal commands.

They never consciously think about keyboard layouts.

They never wonder where a character went.

They never catch ReCast rewriting something it had no business touching.

They never notice CPU usage.

They never notice latency.

They never need to trust a remote server with their private writing.

Then one morning, ReCast is accidentally disabled.

Within thirty seconds, they conclude their operating system is broken.

**That is the product.**

Build it.

The keyboard has had roughly 150 years to get its act together.

Apparently, we're doing it ourselves.
