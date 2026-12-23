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
