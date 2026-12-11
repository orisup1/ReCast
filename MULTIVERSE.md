# ReCast Multiverse

You have the ReCast Rust repository. Implement this feature end to end. Start by tracing one real correction from key capture through undo. Then edit the code, run it, break it deliberately in a test, and prove the new tool catches the break. A design document alone earns zero credit.

## The demo you owe me

I type `akuo ` on an English keyboard. Freeze the dictionary worker. I keep typing `recieve `. Release the first lookup halfway through the second word. Let me watch the earlier word become שלום while the later characters stay exactly where I put them. Show how the second correction resolves. Now let me drag the first lookup one event later, switch focus just before the edit, and watch a second timeline split off. The new field must remain untouched.

Give me a button labeled **Find the worst possible moment**. It explores every legal placement of a selected disturbance within the displayed bounds, ranks actual violations first, then meaningful differences in outcome, and jumps to the earliest event that explains the difference. If every run is safe, tell me how many schedules survived and show the closest call. Never manufacture a failure for the demo.

Then let me take a 200-event failure, press **Shrink**, and get a tiny reproducible case I can commit as a regression test. I want to debug a race on a Mac, send someone a synthetic fixture, and have them reproduce the same simulated Windows editor on Linux without a desktop session.

## Find the leverage in this checkout

- Read README.md, CORRECTION-UX.md, PERFORMANCE.md and tests/cross-platform-validation.md. Verify claims against current code. Preserve existing edits, especially in src/complete.rs, src/spell/mod.rs and src/platform/macos/spotlight.rs.
- Start at src/platform/engine/{mod,event_handler,word_buffer,gesture_detector,correction_pipeline,injection,layout_switching,platform}.rs. Follow WordCheck, Plan, RetryContext, replacement_valid_for and resume_after_replacement. Inventory every point where a clock, worker, global setting or platform response can affect the result.
- Mine src/platform/engine/tests.rs and tests/dictionary_typing.rs beneath that engine for scenarios. Existing global atomics, gates and real threads are useful evidence. Parallel universes must never share mutable editor state.
- Reuse the live dictionary, intent, phrase context, spell, completion and keymap logic. Study src/explain.rs for visible readings and src/dictionary/calibration.rs for paired evaluation. Keep existing --explain and make calibrate contracts intact. A loop over --explain cannot exercise this feature.
- Read actual platform implementations, including Wayland delivery and Windows selection. Use tests/native-editing.js and scripts/check_linux_replay.py to cross-check assumptions. Label modeled behavior explicitly. Simulation cannot certify native accessibility APIs.

## Build one engine with two ways to drive it

Keep production scheduling intact. Extract the smallest shared transition boundaries needed to let a deterministic driver advance actual production decisions. Separate work becoming ready from work completing. Control logical time, gesture deadlines, lookup completion, focus checks, replacement preparation, commit, buffered input and recovery. Avoid sleeps, polling races and wall-clock ordering. Document atomic boundaries and interleavings you cannot model. Never hold an engine lock while waiting for a simulated callback that needs it.

Implement an in-memory Platform with independent documents, focus identities, selection, caret, layout, held keys and application edits. The editor owns its actual text independently of the engine's expected suffix. Feed physical events through real layout mappings. Distinguish input received, suppressed, delivered and replayed. Give each user event a stable identity so a duplicated space cannot hide behind a missing identical space. Track replacement provenance separately.

Provide macOS, Windows Edit/RichEdit and Linux AT-SPI profiles, plus unsupported and refused outcomes. Model UTF-16 versus scalar offsets with emoji before the edited span, Hebrew combining marks and mixed punctuation. Distinguish refusal before mutation from uncertain delivery after mutation. Never retry a possibly committed edit blindly. Exercise platform-specific completion behavior even on another host by sharing decision logic where practical. Disclose any remaining host dependencies.

## Give it a language and a face

Ship an opt-in Cargo feature named multiverse. Make these commands work from a clean checkout. Supply the fixtures.

```sh
cargo run --locked --features multiverse -- multiverse run scenarios/overtake.json
cargo run --locked --features multiverse -- multiverse explore scenarios/overtake.json --profiles all --budget 10000 --seed 42 --report target/multiverse.html
cargo run --locked --features multiverse -- multiverse shrink target/failure.json --out target/minimal.json
cargo run --locked --features multiverse -- multiverse run target/minimal.json
```

Define a versioned, human-editable format for initial state, typed keys, logical delays, gestures, external changes, scheduling choices and assertions. Include readable text shorthand with explicit layout. Reject unmappable input with a precise location. Reject unknown fields, impossible dependencies, stale replay choices and excessive sizes. Include a complete example in the docs. Emit stable machine-readable results, diagnostic stderr and distinct exit statuses for success, invariant failure, incomplete exploration and invalid input. Write the first reproducible failure automatically on violation. Record all inputs needed for replay, including effective settings, profile, seed, fixture version and dictionary identity.

Generate one self-contained offline HTML file. No build server, CDN, telemetry or browser permissions. Open directly from disk. Make it feel like a video editor for keystrokes.

- Two synchronized editable-looking document views with visible carets, selection, spaces and an optional logical-order view. Use bidi isolation. Never reverse Hebrew strings by hand.
- Aligned lanes for physical input, host delivery, lookup, layout, edit and undo. Scrub backward with arrow keys, jump between differences, pin a baseline, and select a worker completion or disturbance to move. Show only legal destinations. Precompute branches in Rust and make unexplored positions visibly unavailable. Never invent engine outcomes in JavaScript.
- At each step answer three questions in plain language. What did I type? What did ReCast believe was in the field? What did the editor actually receive? Show the first failed guard, expected and observed ranges, pending queue and decision evidence on demand.
- Make the search button actually select and rank computed branches. Make Shrink reveal a verified minimized witness and download its JSON. Precompute minimization for displayed failures or provide an explicit CLI handoff for uncached witnesses. Keep large reports bounded using event deltas and checkpoints. Escape untrusted text even inside embedded script data. Test literal closing script tags, bidi controls and HTML markup.
- Provide keyboard navigation, legible contrast, reduced motion and labels independent of color. No dashboard filler. The first screen should show two futures of the same sentence.

## Search for trouble

First implement exhaustive single-disturbance sweeps. Then explore combinations under a deterministic budget using enabled actions and stable tie breaking. Preserve causal order. Never reorder a user's physical keys. Count completed, pruned, invalid and unexplored branches separately. Report unknown totals honestly. Only merge states if future behavior is equivalent, including pending jobs, undo, gesture state and deadlines. Prefer no merging to unsound pruning.

Compare runs against an independent editor ledger and explicit fixture expectations. A late result can legitimately abstain. Separate permitted divergence, missed expected corrections and safety violations. Rank ties by earliest divergence then stable schedule ID. Minimize by deleting chunks, simplifying text, removing unrelated disturbances and reducing delays. Replay each candidate. Preserve the same invariant, profile and relevant failure mechanism. Verify the final witness from fresh state. Claim one-step minimality only after checking it.

Build a checked-in scenario suite covering at least the following.

1. Two words finish while a lookup waits. A third starts during replacement. Check ordering, layout ownership and exactly-once delivery.
2. Sweep 31, 32 and 33 following characters, extra spaces, punctuation and Shift capitalization. Derive the counting unit from production code. Assert both sides of the boundary.
3. Change focus to a field with identical text, move the caret, let the host autocorrect a suffix, refuse a secure field, and cancel with Enter at each legal phase. Enter must never be synthesized or replayed.
4. Exercise a combined layout and spelling repair, a protected valid word, a personal exception and context-sensitive `data baye`. Pin reviewed expectations independently of the code under test.
5. Cycle suggestions, accept or dismiss a preview, undo, then type again. Verify exact original text and punctuation. Cover selection rescue with non-BMP prefixes.
6. Introduce a test-only faulty adapter that duplicates a buffered character. Another drops a focus check in the simulated delivery path. Prove both are detected, minimized and replayable. Keep faults out of ordinary builds. Include a clearly labeled synthetic failure demo accessible through a documented command.

## Keep ReCast trustworthy

This is an offline laboratory. Use only explicit fixtures and bundled synthetic data. Never capture live typing, inspect other apps, read personal dictionaries or history, change the clipboard, call native injection, start the daemon, acquire its instance lock, request accessibility permissions or persist learning. Dispatch before normal startup side effects. Use isolated settings and deterministic fixture-owned personal rules. Keep the default binary free of report assets, simulation dependencies and per-key tracing overhead. Preserve existing shortcuts, thresholds, packaging and service behavior.

## Prove it

Land a working vertical slice first, then finish exploration, shrinking, profiles and the viewer. Do not stop after the first green test. Run cargo fmt --check, cargo test --locked, cargo clippy --locked --all-targets -- -D warnings and cargo build --locked --release. Repeat tests and Clippy with the feature enabled. Add bounded feature coverage to CI. Check default dependency impact. Run the same seeded case twice and compare canonical traces byte for byte. Run a 10,000-schedule release experiment and report actual elapsed time, peak memory, report size and coverage. Open the report offline and exercise the controls. Verify the downloaded witness replays. State exactly which platforms and browser interactions you verified.

Finish with a short demo script, paths to the generated report and minimized witness, one surprising timeline explained event by event, measured costs, remaining blind spots and any failing checks. If you uncover a real production bug, preserve its smallest regression fixture and isolate any fix from the laboratory changes. Never weaken an assertion to turn a red timeline green.
