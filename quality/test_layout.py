import unittest

from fixtures import LANGUAGES
from layout import manual, prompts, protected_pixels, unique_prompts, verify_outputs
from layout_fixtures import TOPICS


class LayoutTests(unittest.TestCase):
    def test_multilingual_samples_cover_all_routes_and_separate_roles(self):
        from layout_fixtures import multilingual_cases

        rows = list(multilingual_cases())
        self.assertEqual(len(rows), 36)
        for scene in ("menu", "prose", "notice"):
            languages = [row["language"] for row in rows if row["scene"] == scene]
            self.assertCountEqual(languages, LANGUAGES)
        anchors = [row for row in rows if row["scene"] == "target"]
        self.assertCountEqual([row["target"] for row in anchors], LANGUAGES)
        self.assertEqual(len({row["first"] for row in anchors if row["language"] == "en"}), 1)
        for row in rows:
            self.assertIn(row["target"], LANGUAGES)
            self.assertNotEqual(row["language"], row["target"])
            self.assertTrue(row["first"] and row["check"])
            self.assertEqual(bool(row["second"]), row["scene"] in ("prose", "menu"))

    def test_multilingual_requests_and_manual_text_retain_their_direction(self):
        item = dict(id="L29", language="ja", target="en", scene="prose", split="test",
                    lines=[dict(text="今は"), dict(text="送らないでください。")])
        plan = dict(id="L29", source="ja", target="en", engine="test", full="今は\n送らない",
                    lines=item["lines"], paragraphs=[
                        dict(text="今は送らない", verbatim=False, start=0, end=2)])
        inputs = list(prompts({"L29": item}, [plan]))
        self.assertEqual([row["id"] for row in inputs], [
            "L29.manual", "L29.test.full", "L29.test.line0", "L29.test.line1", "L29.test.paragraph0"])
        self.assertEqual(inputs[0]["text"], "今は送らないでください。")
        self.assertTrue(all((r["source"], r["target"], r["split"]) == ("ja", "en", "test")
                            for r in inputs))
        self.assertEqual(manual(dict(item, scene="menu")), "今は\n送らないでください。")
        self.assertEqual(manual(dict(item, language="ko", lines=[
            dict(text="전송을"), dict(text="취소합니다.")])), "전송을 취소합니다.")
        for bad in [dict(plan, source="en"), dict(plan, target="fr"), dict(plan, target=None)]:
            with self.assertRaisesRegex(ValueError, "direction"):
                list(prompts({"L29": item}, [bad]))
        for target in ["ja", "auto", "", "unknown"]:
            with self.assertRaisesRegex(ValueError, "direction"):
                list(prompts({"L29": dict(item, target=target)}, []))

    def test_multilingual_metadata_and_explicit_legacy_direction_cannot_be_lost(self):
        item = dict(id="L39", language="ko", target="zh-Hans", scene="menu", split="test",
                    lines=[dict(text="이름순으로 정렬")])
        for key in ("target", "language"):
            damaged = item.copy()
            del damaged[key]
            with self.assertRaisesRegex(ValueError, "direction"):
                list(prompts({"L39": damaged}, []))
        legacy = dict(id="L16", engine="sample", full="Save", lines=[dict(text="Save")],
                      paragraphs=[])
        for field in ("source", "target"):
            with self.assertRaisesRegex(ValueError, "direction"):
                list(prompts({"L16": legacy}, [dict(legacy, **{field: "fr"})]))
        self.assertEqual(list(prompts({"L16": legacy}, [legacy])),
                         list(prompts({"L16": legacy}, [dict(legacy, target=None)])))

    def test_coverage_keeps_empty_ocr_and_errors_and_distinguishes_omissions(self):
        from layout import coverage

        truth = {i: dict(id=i) for i in ("L01", "L02", "L03", "L05", "L16")}
        data = dict(engine="demo", detail={i: {} for i in truth})
        data["detail"]["L01"] = {"failed": 1}
        plans = [dict(id=i, engine="demo", full=full, lines=lines) for i, full, lines in (
            ("L02", "", []), ("L03", "text", []), ("L05", "", [1]), ("L16", "ok", [1]))]
        outputs = [dict(id="L05", engine="demo", omitted=0),
                   dict(id="L16", engine="demo", omitted=1)]
        cases = list(coverage(truth, [data], plans, outputs))
        self.assertEqual([r["status"] for r in cases],
                         ["ocr_failed", "empty", "no_boxes", "no_full_text", "rendered"])
        self.assertEqual([r["omitted"] for r in cases], [None, None, None, 0, 1])
        for bad in (plans[:-1], plans + plans[:1]):
            with self.assertRaisesRegex(ValueError, "layout results"):
                list(coverage(truth, [data], bad, outputs))
        with self.assertRaisesRegex(ValueError, "rendered results"):
            list(coverage(truth, [data], plans, outputs[:-1]))

    def test_local_coverage_and_regression_labels(self):
        self.assertEqual({lang for _, lang, _ in TOPICS}, LANGUAGES)
        self.assertEqual(manual(dict(id="I02", lines=[dict(text="trans-"), dict(text="lation")])),
                         "translation")
        self.assertEqual(manual(dict(id="I06", lines=[dict(text="Open"), dict(text="Close")])),
                         "Open\nClose")

    def test_per_line_per_block_and_full_are_separate_and_literals_are_preserved(self):
        source = [dict(text="@example"), dict(text="First line"), dict(text="second line.")]
        plan = dict(id="I03", engine="test", lines=source, full="\n".join(r["text"] for r in source),
                    paragraphs=[dict(text="@example", verbatim=True, start=0, end=1),
                                dict(text="First line second line.", verbatim=False, start=1, end=3)])
        requests = list(prompts({"I03": plan}, [plan]))
        self.assertEqual([row["id"] for row in requests],
                         ["I03.manual", "I03.test.full", "I03.test.line0", "I03.test.line1",
                          "I03.test.line2", "I03.test.paragraph1"])
        self.assertEqual(requests[-1]["text"], "First line second line.")
        self.assertTrue(all(row["split"] == "regression" for row in requests))

    def test_single_line_image_prompt_cannot_reuse_ordinary_translation(self):
        label = dict(text="Save as", verbatim=False, start=0, end=1)
        plan = dict(id="I07", engine="test", lines=[label], full=label["text"],
                    paragraphs=[label])
        requests = list(prompts({"I07": plan}, [plan]))
        distinct = list(unique_prompts(requests))
        self.assertEqual(len(distinct), 2)
        self.assertEqual(distinct[1]["id"], "I07.test.paragraph0.label")
        self.assertTrue(distinct[1]["image_label"])
        rows = [dict(r, output=t, engine="fixture", version="sample")
                for r, t in zip(distinct, ["ordinary", "label"])]
        result = verify_outputs(requests, rows, True)
        self.assertEqual(result["I07.test.line0"], "ordinary")
        self.assertEqual(result["I07.test.paragraph0.label"], "label")

    def test_addressed_message_sends_only_its_body_without_the_label_prompt(self):
        message = dict(text="Keep the original", prefix="@alice: ", verbatim=False, start=0, end=1)
        original = message["prefix"] + message["text"]
        plan = dict(id="I07", engine="test", lines=[dict(text=original)], full=original,
                    paragraphs=[message])
        request = list(prompts({"I07": plan}, [plan]))[-1]
        self.assertEqual(request["id"], "I07.test.paragraph0")
        self.assertEqual(request["text"], "Keep the original")
        self.assertNotIn("image_label", request)

    def test_reconstruction_rejects_stale_or_missing_translation(self):
        request = dict(id="A", source="en", target="zh-Hans", text="Example")
        requests = [request, dict(request, id="B")]
        responses = [dict(row, output="示例", engine="fixture", version="sample") for row in requests]
        self.assertEqual(verify_outputs(requests, responses, False), {"A": "示例", "B": "示例"})
        with self.assertRaisesRegex(ValueError, "missing"):
            verify_outputs(requests, responses[:1], False)
        with self.assertRaisesRegex(ValueError, "stale"):
            verify_outputs(requests, [responses[0], dict(responses[1], text="Changed")], False)
        with self.assertRaisesRegex(ValueError, "stale"):
            verify_outputs(requests, [responses[0], dict(responses[1], target="fr")], False)
        with self.assertRaisesRegex(ValueError, "mixed"):
            verify_outputs(requests, [responses[0], dict(responses[1], version="other")], False)
        with self.assertRaisesRegex(ValueError, "mixed"):
            verify_outputs(requests, [responses[0], dict(responses[1], strategy="other")], False)
        with self.assertRaisesRegex(ValueError, "duplicate"):
            verify_outputs(requests, responses + responses, False)
        with self.assertRaisesRegex(ValueError, "duplicate"):
            verify_outputs(requests + requests, responses, True)
        self.assertEqual(len(list(unique_prompts(requests))), 1)
        self.assertEqual(verify_outputs(requests, responses[:1], True), {"A": "示例", "B": "示例"})

    def test_paired_replay_separates_languages_for_identical_input(self):
        row = dict(id="A", source="en", target="zh-Hans", text="Save")
        requests = [row, dict(row, id="B", target="fr"), dict(row, id="C")]
        responses = [dict(r, engine="fixture", version="sample", output=output)
                     for r, output in zip(unique_prompts(requests), ["保存", "Enregistrer"])]
        self.assertEqual(verify_outputs(requests, responses, True),
                         {"A": "保存", "B": "Enregistrer", "C": "保存"})

    def test_protected_pixel_count_includes_alpha_and_rejects_truncated_regions(self):
        from unittest.mock import Mock

        def sample(data):
            image = Mock(size=(2, 1), width=2, height=1)
            image.crop.return_value.convert.return_value.tobytes.return_value = bytes(data)
            return image

        source = sample([0] * 8)
        rendered = sample([0, 0, 0, 1, 45, 67, 89, 0])
        self.assertEqual(protected_pixels(source, source, (0, 0, 2, 1)), 0)
        self.assertEqual(protected_pixels(source, rendered, (0, 0, 2, 1)), 2)
        with self.assertRaisesRegex(ValueError, "invalid"):
            protected_pixels(source, rendered, (0, 0, 3, 1))
