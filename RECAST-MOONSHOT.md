# ReCast moonshot · Make the keyboard disappear

You own the next generation of ReCast. Act as the principal Rust engineer, bilingual editor, accessibility engineer, performance investigator, and most demanding daily user. Work in this checkout. Deliver working, tested improvements. A roadmap alone is a failed run.

Imagine a Hebrew-speaking programmer writing an English incident report, answering family in Hebrew, pasting shell commands, switching apps mid-sentence, and typing faster than your slowest lookup. By Friday they should forget ReCast is running. When they turn it off, they should miss it within five minutes. Earn that difference.

## Win the hardest minute of typing

Build a repeatable demonstration with synthetic text. Start in English, type `akuo ` intending `שלום `, continue immediately in Hebrew, switch deliberately to English, type `Recieve! ` followed immediately by a capitalized name, then type `user_id`, a URL, an unknown surname, a mixed-script product name, and an ambiguous short word. Undo an eligible fix, retype the original deliberately, invoke completion, then switch windows during a slow correction. Finish with Enter in a simulated terminal.

Write down the expected visible text, caret, active layout, undo eligibility and permitted learning after each step. Specify actual physical keys and layout transitions. Separate incompatible preconditions into independent traces. Replay at different speeds, including bursts, delayed focus replies, and results that arrive out of order. Run the same traces against the starting revision and your patch. Preserve the first divergent event as a minimal regression test. Show the user exactly what changed.

## Establish ground truth

Read AGENTS.md, then verify it against Cargo.toml, CI, README.md, CORRECTION-UX.md, PERFORMANCE.md, tests/native-ui.md and executable code. Record HEAD, branch, dirty files, available targets and tools. The checkout inspected for this brief was v0.10.0 at d3296bf. Its local origin/features already contained three newer commits covering macOS focus, previews and settings, and conversational spelling. Inspect relevant diffs before duplicating work. Preserve user changes and branch history. Do not pull, reset, publish, install services, or change desktop permissions without authorization.

Trace one correct fix, one harmful fix, one missed fix and one canceled edit from input through planning, delivery, undo and learning. Follow src/platform/engine/, src/dictionary/, src/intent.rs, spelling, src/complete.rs, src/personal.rs and each relevant backend. Find where an apparently perfect planner result can still become a bad user experience. Use file and line evidence. Distinguish observed failures from hypotheses.

Run the existing tests first. Reconcile tests/data/evaluation.tsv with evaluation_updates.tsv using the repository's actual loader. The frozen file has historical errors. Counting fifth-column entries alone gives a misleading current score. Keep evaluation labels frozen. Never fit rules, thresholds, dictionaries or exceptions to held-out examples. Build independent development cases and freeze a fresh challenge set before tuning. Use synthetic or appropriately licensed material. Record provenance.

## Optimize in this order

1. Prevent unintended edits, disclosure, lost input and duplicate actions.
2. Reduce harmful automatic changes, especially changes to valid words.
3. Recover more genuine mistakes without requiring pauses.
4. Reduce time to a verified visible correction and keep capture responsive.
5. Make every remaining miss understandable and recoverable.

Treat a single reproducible wrong-window edit as release-blocking. A faster median cannot compensate for it. Prefer abstention when evidence is weak. Track missed opportunities too, so disabling correction cannot win.

## Build the strongest evidence-backed improvements

**Trust under concurrency.** Extend the existing engine test infrastructure with a deterministic scheduler or scripted fake platform where needed. Sweep focus changes, same-app field switches, stale generations, repeated adjacent words, host autocorrection, IME composition, modifier release, layout refusal, partial writes, undo during pending work, and suffix lengths 0, 1, 31, 32 and 33. Include Hebrew combining marks, emoji and right-to-left punctuation. Check byte, scalar, UTF-16 and editor offsets at their boundaries. Assert exact final text and caret, bounded queues, no stale learning and at most one committed rewrite. Test failure after a native edit may already have occurred. Never retry destructively when the outcome is unknown. Keep slow I/O outside typing-state locks. Never replay Enter.

**Bilingual judgment.** Explain competing readings for the largest measured error clusters. Test names, transliteration, inflected Hebrew, final letters, apostrophes, contractions, technical vocabulary, real-word collisions, and wrong-layout plus spelling errors. Explore a local candidate ranking experiment using frequency, physical key distance, morphology, recent language and the margin over leaving text alone. Compare each signal separately against the existing planner. Keep only gains that survive independent checks. Protect explicit user rules. Reset context across privacy boundaries. Make confident fixes automatic, uncertain alternatives available on request, and weak guesses silent. Avoid adding a model or dependency unless measurements justify its cost and distribution rights are clear.

**Speed people can feel.** Instrument synthetic trials from physical Space press through queueing, search, validation, delivery and editor acknowledgment. Separate capture time from worker time and buffer mutation from screen paint. Compare cold and warm runs, held Space, rapid continuation, slow editors and unavailable accessibility. Report sample counts, p50, p95, p99 where supported, worst case, cancellations, queue depth, idle CPU, memory and binary size. Use matched release builds. Reproduce the documented GTK 125 ms Space-hold case when possible. Investigate the slowest traces before optimizing. Preserve Linux pacing and focus checks. Never win by dropping difficult trials.

**Control and delight.** Walk through first launch, first successful fix, first wrong fix, first undo and first permission failure as a new user. Investigate the double-Ctrl undo/conversion ambiguity. Make the next action predictable without stealing focus or interrupting typing. Preserve existing shortcuts and provide an accessible recovery path. Extend existing status and explanation tools where useful. A user should be able to answer “Why did nothing happen?” in ten seconds without exposing typed text. Show a concrete remedy for missing permissions, unsupported fields, unknown layouts and disabled features. Verify keyboard navigation, Hebrew rendering, dark and light themes, and consistency across supported surfaces where available.

**Privacy by construction.** Use synthetic sentinel strings to test logs, diagnostics, history, persisted files and learning across exclusions, secure input, pause, restart and opt-out. Document existing persistence accurately, including undo learning and debug mode. Keep personalization opt-in, processing offline and clipboard untouched. Never collect real keystrokes for benchmarking. Never claim universal password-field detection. Run native input trials only in isolated, explicitly authorized test fields.

## Execute like a release owner

Rank findings by harm, frequency, confidence and effort. Start with the most consequential reproducible problem. For each change, reproduce it, add a failing test, make the smallest coherent fix, rerun adjacent cases and inspect the diff. Continue through independent improvements across correctness, performance and usability while evidence supports them. Avoid speculative rewrites. If a proposed feature already exists, test its weakest boundary. If an experiment loses, remove your experimental change and preserve the finding. Keep unrelated work intact.

Use the shared engine for policy and platform adapters for OS behavior. Respect macOS accessibility verification, Windows native control semantics, and Linux AT-SPI, Wayland and uinput distinctions. Update settings validation, samples, help, UI and docs together when behavior changes. Keep migrations backward compatible.

Run the applicable CI checks, including these commands.

```sh
cargo fmt --all -- --check
cargo test --locked
cargo clippy --all-targets -- -D warnings
cargo clippy --target x86_64-apple-darwin --all-targets -- -D warnings
cargo clippy --target x86_64-pc-windows-gnu --all-targets -- -D warnings
cargo build --release --locked
cargo test --release --locked --test cli
make bench
```

Run relevant ignored evaluation and replay suites explicitly. Check Python, JavaScript, packaging and native fixtures as applicable. Cross-compilation establishes no native runtime result. Document unavailable environments and exact remaining checks. Continue all independent work.

## Prove the difference

Return a concise release report with the strongest before-and-after typing example first. Include changed files, root causes, exact commands, test counts, raw denominators and reproducible measurements. Break down correct fixes, unwanted changes, wrong replacements, misses and safe cancellations by language, feature and delivery route. List every newly broken case. Distinguish measured results from targets. Include rollback instructions and the highest-value remaining experiment.

Stretch goals for a sufficiently large independent workload are zero destructive failures in 100,000 seeded traces, half as many unwanted rewrites with no loss of useful fixes, and a 30% reduction in p95 latency on the slowest supported route. These are aspirations. Report misses honestly. Never loosen safety checks, rewrite labels, cherry-pick trials or disguise an untested platform to hit them.

Begin now. Find the first moment a careful bilingual typist would stop trusting ReCast. Make that moment disappear. Prove it stays gone.
