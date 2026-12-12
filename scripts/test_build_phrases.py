from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from build_phrases import main, phrase_counts, weights


class PhraseTests(unittest.TestCase):
    @patch("build_phrases.read_sentences", return_value=["good morning"] * 5 + ["other"] * 20)
    def test_check_reports_missing_or_stale_output_without_writing(self, _read):
        with tempfile.TemporaryDirectory() as directory, patch("build_phrases.ROOT", Path(directory)):
            root = Path(directory)
            path = root / "src/phrase_counts.tsv"
            path.parent.mkdir()
            for prefix in ("en", "he"):
                for kind in ("dict", "freq"):
                    (root / f"{prefix}_{kind}.txt").write_text("good\nmorning\n", encoding="utf-8")

            for message in ("missing", "differ"):
                with redirect_stdout(StringIO()) as log:
                    self.assertEqual(main(["en", "he", "--check"]), 1)
                self.assertIn(str(path), log.getvalue())
                self.assertIn(message, log.getvalue())
                if message == "missing":
                    self.assertFalse(path.exists())
                    path.write_text("old\n", encoding="utf-8")
                else:
                    self.assertEqual(path.read_text(encoding="utf-8"), "old\n")

            with redirect_stdout(StringIO()):
                self.assertEqual(main(["en", "he"]), 0)
            self.assertIn("good\tmorning\t", path.read_text(encoding="utf-8"))
            with redirect_stdout(StringIO()) as log:
                self.assertEqual(main(["en", "he", "--check"]), 0)
            self.assertEqual(log.getvalue(), "")

    def test_counts_keep_sentence_and_punctuation_boundaries(self):
        words, pairs = phrase_counts(["Good morning. Good evening!", "תודה רבה, תודה מראש", "good-morning", "good", "morning"])
        self.assertEqual(pairs, {("good", "morning"): 1, ("good", "evening"): 1,
                                 ("תודה", "רבה"): 1, ("תודה", "מראש"): 1})
        self.assertEqual(words["good"], 4)

    def test_weights_require_evidence_and_remain_bounded(self):
        words, pairs = phrase_counts(["good morning"] * 5 + ["thank you"] * 100 + ["rare word"])
        rows = weights(words, pairs, {"good", "morning", "rare", "word"})
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0][:2], ("good", "morning"))
        self.assertEqual(rows[0][2], 4.0)
        self.assertEqual(rows[0][3:], (5, 5, 5))
        self.assertEqual(weights(words, pairs, {"good"}), [])


if __name__ == "__main__":
    unittest.main()
