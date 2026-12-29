"""Compare two saved ReCast release test binaries on the same machine."""

import argparse
from pathlib import Path
import re
from statistics import median
import subprocess


TESTS = [
    "benchmark_completion_candidates",
    "benchmark_dictionary_lookup_mixed",
    "benchmark_explicit_dictionary_correction",
    "benchmark_intent_latency_distribution",
    "benchmark_personal_phrase_ranking",
    "benchmark_spelling_latency_distribution",
    "benchmark_moonshot_delivery",
    "benchmark_capture_allocations",
]


def measurements(output):
    """Return times in microseconds. Fail on missing or renamed workloads."""
    results = {}
    for name in [
        "completion candidates",
        "dictionary lookup pair, mixed, indexed",
        "explicit dictionary correction",
        "personal phrase snapshot (256 pairs)",
    ]:
        match = re.search(re.escape(name) + r": .*\(([\d.]+) ns/op\)", output)
        if not match:
            raise ValueError(f"Missing mean for {name}")
        results[name] = float(match[1]) / 1000
    for name in [
        "intent English context construction",
        "intent Hebrew context construction",
        "intent English automatic spelling with context",
        "intent Hebrew automatic spelling with context",
        "spelling latency",
        "warm total n=500",
        "letter n=4000 allocations=0",
        "space n=500 allocations=0",
    ]:
        line = next((line for line in output.splitlines() if name in line), "")
        samples = re.findall(r"(p\d+)[ =]([\d.]+)(ns|µs|ms|s)", line)
        if not samples:
            raise ValueError(f"Missing distribution for {name}")
        for percentile, value, unit in samples:
            scale = {"ns": 0.001, "µs": 1, "ms": 1000, "s": 1_000_000}[unit]
            results[f"{name} {percentile}"] = float(value) * scale
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("output", type=Path, help="new directory for individual runs")
    args = parser.parse_args()
    args.output.mkdir(parents=True)
    runs = {"before": [], "after": []}
    for i in range(6):
        for side in (reversed(runs) if i % 2 else runs):
            path = args.output / f"{side}-{i + 1}.txt"
            with path.open("wb") as log:
                subprocess.run(
                    [getattr(args, side).resolve(), *TESTS, "--ignored", "--nocapture",
                     "--test-threads=1"],
                    stdout=log, stderr=subprocess.STDOUT, check=True,
                )
            runs[side].append(measurements(path.read_text(encoding="utf-8")))
    print("workload\tbefore_us\tafter_us")
    for key in runs["before"][0]:
        times = [median(row[key] for row in samples) for samples in runs.values()]
        print(key, *(f"{time:.4f}" for time in times), sep="\t")


if __name__ == "__main__":
    main()
