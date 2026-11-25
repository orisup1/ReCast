#!/usr/bin/env python3
"""Verify the bundled Hebrew word set against its recorded sources."""

import argparse
import hashlib
from pathlib import Path
import re


ROOT = Path(__file__).resolve().parents[1]
HUNSPELL_SHA256 = "5f5331f90ed775bd527f6fb7ad1ead9a1b7d8ce46ad640c2387d9d1dc91d3058"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("hunspell_dictionary", type=Path, help="pinned LibreOffice he_IL.dic")
    args = parser.parse_args()

    source = args.hunspell_dictionary.read_bytes()
    if hashlib.sha256(source).hexdigest() != HUNSPELL_SHA256:
        raise SystemExit("he_IL.dic does not match the pinned LibreOffice dictionary")
    base = {row.split("/", 1)[0] for row in source.decode("utf-8").splitlines()[1:]}
    frequency = {
        word for word in (ROOT / "he_freq.txt").read_text(encoding="utf-8").splitlines()
        if re.fullmatch(r"[א-ת]{2,}", word) and word not in base
    }
    attribution = ROOT / "licenses/hebrew-wiktionary-entries.tsv"
    wiktionary = {
        row.split("\t", 1)[0] for row in attribution.read_text(encoding="utf-8").splitlines()
    }
    if wiktionary & (base | frequency):
        raise SystemExit("Wiktionary additions overlap the legacy Hebrew word set")

    rows = (ROOT / "he_dict.txt").read_text(encoding="utf-8").splitlines()
    actual = set(rows)
    expected = base | frequency | wiktionary
    if actual != expected or len(rows) != len(actual):
        raise SystemExit(
            f"Hebrew dictionary differs from its sources: {len(expected - actual)} missing, "
            f"{len(actual - expected)} unexpected, {len(rows) - len(actual)} duplicate"
        )
    print(f"Verified {len(actual):,} Hebrew entries: {len(base):,} Hspell, "
          f"{len(frequency):,} FrequencyWords, {len(wiktionary):,} Wiktionary")


if __name__ == "__main__":
    main()
