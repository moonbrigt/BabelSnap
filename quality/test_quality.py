import io
import json
import random
import unittest
from collections import Counter, defaultdict
from contextlib import redirect_stdout
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

import blind
from compare_ocr import compare
from fixtures import LANGUAGES, images, linebreaks, texts
from ocr import distance, evaluate, score, timings, translated_rows


class QualityTests(unittest.TestCase):
    def test_source_groups_are_held_out_together(self):
        samples = list(texts())
        self.assertEqual(len(samples), len({row["id"] for row in samples}))
        pairs = Counter()
        splits = defaultdict(set)
        for row in samples:
            self.assertTrue(all(row.values()))
            self.assertNotEqual(row["source"], row["target"])
            pairs[row["source"], row["target"]] += 1
            for literal in (row["text"], row["reference"]):
                splits[" ".join(literal.split())].add(row["split"])
        self.assertTrue(all(len(v) == 1 for v in splits.values()))
        self.assertEqual(LANGUAGES, {dst for _, dst in pairs})
        for a in ("en", "ja", "ko", "zh-Hans"):
            for b in ("en", "ja", "ko", "zh-Hans"):
                if a != b:
                    self.assertGreaterEqual(pairs[a, b], 60 if {a, b} == {"en", "zh-Hans"} else 20)
        self.assertEqual(sum(r["split"] == "test" for r in samples) * 5, len(samples))
        screens = list(images())
        self.assertEqual([row["id"] for row in screens], [f"I{i:02}" for i in range(1, 61)])
        self.assertEqual({row["scene"] for row in screens}, {row["scene"] for row in screens if row["split"] == "test"})
        for row in screens:
            merged = row["labels"].replace("-|", "").replace("|", " ")
            for text in [merged, *row["labels"].split("|")]:
                splits[text].add(row["split"])
        self.assertTrue(all(len(v) == 1 for v in splits.values()))

    def test_linebreak_control_preserves_source_and_holdout(self):
        controls = {row["id"]: row for row in linebreaks()}
        self.assertEqual(len(controls), 20)
        for row in list(images())[:10]:
            single = controls[f"{row['id']}.line"]
            double = controls[f"{row['id']}.paragraph"]
            self.assertEqual(single["text"], row["labels"].replace("|", "\n"))
            self.assertEqual(double["text"], single["text"].replace("\n", "\n\n"))
            self.assertEqual(single["split"], row["split"])
            self.assertEqual(double["split"], row["split"])
            self.assertEqual(single["source"] == "en", single["text"].isascii())

    def test_errors_boxes_order_and_tails(self):
        self.assertEqual(distance("A東京🧪", "B東🙂京"), 3)
        labels = [dict(text="Open", box=(0, 0, 4, 1)), dict(text="Close", box=(0, 2, 5, 3))]
        same = score(labels, labels)
        self.assertEqual(same["errors"] + same["order"] + same["boxes"] + same["missing"], 0)
        self.assertEqual(score(labels, labels[::-1])["order"], 1)
        self.assertEqual(score(labels, labels[1:])["missing"], 1)
        self.assertEqual(score(labels, [])["errors"], 9)
        self.assertEqual(score(labels[:1], [dict(text="Open", box=(0, 2, 4, 3))])["boxes"], 1)
        times = timings([dict(status="ok", micros=i * 1000) for i in range(1, 21)] + [dict(status="error")])
        self.assertEqual((times["n"], times["p95_ms"], times["max_ms"], times["failures"]), (21, 19, 20, 1))

    def test_comparison_rejects_changed_ground_truth_and_does_not_hide_failures(self):
        with TemporaryDirectory() as tmp:
            before, after = Path(tmp) / "before", Path(tmp) / "after"
            for folder, fingerprint in [(before, "a"), (after, "b")]:
                folder.mkdir()
                row = dict(engine="local", manifest_sha256=fingerprint * 64, png_sha256={"I01": "c" * 64},
                           detail={"I01": {"failed": 1}},
                           metrics={"total": {"failed": 1}}, timing={"image": {"n": 1, "failures": 1}})
                (folder / "local.json").write_text(json.dumps(row), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "different image manifests"):
                compare(before, after)
            row["manifest_sha256"] = "a" * 64
            (after / "local.json").write_text(json.dumps(row), encoding="utf-8")
            stream = io.StringIO()
            with redirect_stdout(stream):
                compare(before, after)
            self.assertIn("| total | 1 → 1 | 0 / 0 → 0 / 0 | — → — |", stream.getvalue())
            row["png_sha256"]["I01"] = "d" * 64
            (after / "local.json").write_text(json.dumps(row), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "different measured PNG"):
                compare(before, after)
            del row["png_sha256"]
            (after / "local.json").write_text(json.dumps(row), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "legacy OCR"):
                compare(before, after)

    def test_raw_report_is_bound_to_images_and_labels_at_recognition(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            report, scored = root / "run.csv", root / "scored"
            ids = ("I01", "I02", "I03", "I05", "I06")
            records = []
            for ident in ids:
                data = ident.encode()
                (root / f"{ident}.png").write_bytes(data)
                records.append(dict(id=ident, sha256=sha256(data).hexdigest(), scene="ui",
                                    split="test", lines=[dict(text="A", box=[0, 0, 5, 5])]))
            manifest = root / "images.jsonl"
            manifest.write_text("".join(json.dumps(row) + "\n" for row in records), encoding="utf-8")
            fingerprint = sha256(manifest.read_bytes()).hexdigest()
            header = "engine,id,run,micros,status,x,y,width,height,text"
            report.write_text(header + "\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "legacy OCR"):
                evaluate(root, report, scored)
            rows = [header + ",png_sha256,manifest_sha256"]
            for row in records:
                hashes = f"{row['sha256']},{fingerprint}"
                rows.append(f"local,{row['id']},image,10,ok,,,,,A,{hashes}")
                rows.append(f"local,{row['id']},line,,ok,0,0,5,5,A,{hashes}")
            report.write_text("\n".join(rows), encoding="utf-8")
            with redirect_stdout(io.StringIO()):
                evaluate(root, report, scored)
            scores = json.loads((scored / "local.json").read_text(encoding="utf-8"))
            self.assertEqual(scores["png_sha256"], {r["id"]: r["sha256"] for r in records})
            rows.append(f"local,I01,warm,12,ok,,,,,,{'0' * 64},{fingerprint}")
            report.write_text("\n".join(rows), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "measurement PNG"):
                evaluate(root, report, scored)
            report.write_text("\n".join(rows[:-1]), encoding="utf-8")
            # Replacing both the images and their annotations used to pass
            # scoring because the CSV did not identify what had been measured.
            (root / "I01.png").write_bytes(b"replacement")
            records[0]["sha256"] = sha256(b"replacement").hexdigest()
            manifest.write_text("".join(json.dumps(row) + "\n" for row in records), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "measurement manifest"):
                evaluate(root, report, scored)

    def test_review_keeps_failures_and_requires_human_reasons(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp)
            files = path / "a", path / "b"
            cases = [dict(**r, version="fixture", privacy="local", cost=0, ms=8) for r in texts() if r["split"] == "test"][:2]
            blind.write(files[0], [dict(**r, output="alpha", engine="first", detected=r["source"]) for r in cases])
            blind.write(files[1], [dict(**cases[0], output="beta", engine="second"),
                                  dict(**cases[1], error="fail", engine="second")])
            blind.prepare(*files, path, "test", random.Random(1234))
            with self.assertRaises(ValueError):
                blind.summarize(path)
            rows = blind.read(path / "review.jsonl")
            self.assertEqual(len(rows), 1)
            item = next(iter(rows.values()))
            side = "A" if item["A"] == "alpha" else "B"
            item.update(reason="fixture only", **dict.fromkeys(blind.CRITERIA, side))
            (path / "review.jsonl").unlink()
            blind.write(path / "review.jsonl", [item])
            stream = io.StringIO()
            with redirect_stdout(stream):
                blind.summarize(path)
            self.assertIn('"fidelity_0": 1', stream.getvalue())
            self.assertIn('"failed_1": 1', stream.getvalue())
            self.assertNotIn("exact_detection", stream.getvalue())

    def test_detection_counts_only_automatic_requests_with_an_explicit_result(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp)
            case = next(texts())
            record = dict(case, source="auto", version="fixture", privacy="local", cost=0, ms=1, output="sample")
            blind.write(path / "a", [dict(record, engine="first", detected=case["source"])])
            blind.write(path / "b", [dict(record, engine="second", detected="auto")])
            blind.write(path / "c", [dict(record, engine="second", source=case["source"])])
            with self.assertRaisesRegex(ValueError, "automatic and manual"):
                blind.prepare(path / "a", path / "c", path, case["split"], random.Random(1234))
            blind.prepare(path / "a", path / "b", path, case["split"], random.Random(1234))
            item = blind.read(path / "review.jsonl")[case["id"]]
            item.update(reason="fixture only", **dict.fromkeys(blind.CRITERIA, "tie"))
            (path / "review.jsonl").unlink()
            blind.write(path / "review.jsonl", [item])
            stream = io.StringIO()
            with redirect_stdout(stream):
                blind.summarize(path)
            self.assertIn('"exact_detection_0": 1', stream.getvalue())
            self.assertIn('"auto_n_1": 1', stream.getvalue())
            self.assertNotIn("detected_n_1", stream.getvalue())

    def test_refill_keeps_boxes_and_rejects_stale_or_missing_rows(self):
        lines = [dict(text="Open file", box=[1, 3, 25, 14]), dict(text="Close window", box=[2, 32, 31, 46])]
        context = [dict(id="I06", engine="local", lines=lines)]
        responses = {"I06.local.line2": dict(text="Close window", target="zh-Hans", output="关闭窗口")}
        with self.assertRaisesRegex(ValueError, "missing"):
            list(translated_rows(context, responses))
        responses["I06.local.line1"] = dict(text="Open file", target="zh-Hans", output="打开文件")
        rendered = list(translated_rows(context, responses))[0]["lines"]
        self.assertEqual([r["box"] for r in rendered], [r["box"] for r in lines])
        self.assertEqual([r["output"] for r in rendered], ["打开文件", "关闭窗口"])
        responses["I06.local.line2"]["text"] = "wrong"
        with self.assertRaisesRegex(ValueError, "stale"):
            list(translated_rows(context, responses))


if __name__ == "__main__":
    unittest.main()
