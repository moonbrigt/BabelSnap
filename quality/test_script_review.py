import random
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

import blind

from script_review import flags
from fixtures import LANGUAGES, contrasts, rows, texts


class ScriptTests(unittest.TestCase):
    def test_regressions_pair_distinct_meanings_in_the_same_direction(self):
        pairs = list(contrasts())
        self.assertEqual(len({row["id"] for row in pairs}), len(pairs))
        self.assertGreaterEqual(len(pairs), 192)
        for example, neighbour in zip(pairs[::2], pairs[1::2], strict=True):
            self.assertTrue(all(example.values()) and all(neighbour.values()))
            self.assertIn(example["source"], LANGUAGES)
            self.assertIn(example["target"], LANGUAGES)
            self.assertNotEqual(example["source"], example["target"])
            self.assertEqual(neighbour["id"], example["id"] + ".contrast")
            self.assertEqual(example["split"], "regression")
            self.assertNotEqual(example["text"], neighbour["text"])
            self.assertNotEqual(example["reference"], neighbour["reference"])
            for key in ("source", "target", "check", "split"):
                self.assertEqual(example[key], neighbour[key])

    def test_standalone_pairs_stay_out_of_held_out_texts(self):
        held_out = {" ".join(s.split()) for r in texts() if r["split"] == "test"
                    for s in (r["text"], r["reference"])}
        cases = {r["id"]: r for r in contrasts()}
        for pair in rows("semantic_pairs.tsv"):
            for suffix in ("", ".contrast"):
                row = cases[pair["case"] + suffix]
                for field in ("text", "reference"):
                    self.assertNotIn(" ".join(row[field].split()), held_out)
        for target in ("zh-Hans", "en", "ja"):
            case = f"S02.ko.{target}"
            self.assertIn("비어 있으면", cases[case]["text"])
            self.assertIn("비어 있지 않으면", cases[case + ".contrast"]["text"])

    def test_korean_output_with_copied_han_text_needs_review(self):
        sample = dict(source="zh-Hans", target="ko", text="每盆每周浇两次水，每次浇 150 毫升。")
        for source in ("auto", "zh-Hans", "zh-Hant"):
            for prefix in ("每次", "每次量", "單每次", "單每次量"):
                with self.subTest(source=source, prefix=prefix):
                    row = dict(sample, source=source, output=prefix + "는 150밀리리터를 넣어야 합니다.")
                    self.assertEqual(flags(row), ["mixed_script"])
        self.assertEqual(flags(dict(sample, output="한 번에 150mL씩 물을 주세요.")), [])
        self.assertEqual(flags(dict(sample, output="한 번에 150mL씩 물을 주세요. (例示)")), [])
        self.assertEqual(flags(dict(sample, target="ja", output="毎回150ミリリットルずつ。")), [])

    def test_regression_review_rejects_missing_neighbours_and_model_drift(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp)
            rows = [dict(r, version="1", cost=0, privacy="local", engine="fixture",
                         strategy="fixed", ms=1, output="sample") for r in contrasts()]
            blind.write(path / "all", rows)
            blind.write(path / "incomplete", rows[:-1])
            for key in ("version", "strategy", "source"):
                blind.write(path / key, [*rows[:-1], dict(rows[-1], **{key: "drift"})])
            for invalid in ("incomplete", "version", "strategy", "source"):
                with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                    blind.prepare(path / "all", path / invalid, path, "regression", random.Random(0))
            blind.prepare(path / "all", path / "all", path, "regression", random.Random(0))
            self.assertEqual(len(blind.read(path / "review.jsonl")), len(rows))

    def test_flags_are_independent_and_failures_are_counted(self):
        sample = dict(source="en", target="zh-Hans", text="Open file")
        self.assertEqual(flags(dict(sample, output="打开文件")), [])
        self.assertEqual(flags(dict(sample, output="打開文件")), ["check_variant"])
        self.assertEqual(flags(dict(sample, target="zh-Hant", output="打開文件")), [])
        self.assertEqual(flags(dict(sample, output="Open file")), ["unchanged", "missing_script"])
        self.assertEqual(flags(dict(sample, error="failure")), ["failed"])
        self.assertEqual(flags(dict(sample, target="ko", output="ファイルを開く")), ["missing_script"])
        self.assertEqual(flags(dict(sample, target="ja", output="파일 열기")), ["missing_script"])

    def test_script_is_not_meaning(self):
        self.assertEqual(flags(dict(source="en", target="zh-Hans", text="Do not unplug", output="拔掉")), [])

    def test_a_translated_prefix_does_not_mask_an_untranslated_clause(self):
        sample = dict(source="zh-Hans", target="en", text="你指的是协调世界时中午，还是当地时间中午？")
        self.assertEqual(flags(dict(sample, output="Do you mean协调世界时的中午，还是当地时间的中午？")), ["mixed_script"])
        self.assertEqual(flags(dict(sample, output="Do you mean noon UTC or noon local time?")), [])
