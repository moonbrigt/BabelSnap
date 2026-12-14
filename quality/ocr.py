"""Score fixed images by Unicode character errors, line coverage, order and boxes."""
import csv
import json
from collections import Counter, defaultdict
from hashlib import sha256
from itertools import combinations
from math import ceil
from pathlib import Path


def distance(expected, actual):
    previous = list(range(len(actual) + 1))
    for i, left in enumerate(expected, 1):
        row = [i]
        for j, right in enumerate(actual, 1):
            row.append(min(row[-1] + 1, previous[j] + 1, previous[j - 1] + (left != right)))
        previous = row
    return previous[-1]


def iou(a, b):
    x1, y1, x2, y2 = a
    u1, v1, u2, v2 = b
    area = max(0, min(x2, u2) - max(x1, u1)) * max(0, min(y2, v2) - max(y1, v1))
    return area / ((x2 - x1) * (y2 - y1) + (u2 - u1) * (v2 - v1) - area)


def score(expected, actual):
    # CER counts visible characters including spaces. Order and line breaks are also measured separately.
    source = "".join(line["text"] for line in expected)
    result = "".join(line["text"] for line in actual)
    metrics = Counter(
        errors=distance(source, result), chars=len(source), lines=len(expected),
        missing=len(expected), extra=len(actual), order=0, boxes=0, images=1,
    )
    # A line can match once only. Match exact/near text even when the box was misplaced.
    candidates = []
    for i, left in enumerate(expected):
        for j, right in enumerate(actual):
            overlap = iou(left["box"], right["box"])
            similarity = 1 - distance(left["text"], right["text"]) / max(1, len(left["text"]), len(right["text"]))
            if overlap >= 0.25 or similarity >= 0.75:
                candidates.append((similarity + overlap / 2, i, j, overlap))
    matches = {}
    for _, i, j, overlap in sorted(candidates, reverse=True):
        if i not in matches and j not in matches.values():
            matches[i] = j
            metrics["missing"] -= 1
            metrics["extra"] -= 1
            metrics["boxes"] += overlap < 0.5
    metrics["order"] = int(any(matches[i] > matches[j] for i, j in combinations(sorted(matches), 2)))
    return metrics


def timings(records):
    values = sorted(int(r["micros"]) for r in records if r["status"] == "ok")
    result = dict(n=len(records), failures=len(records) - len(values))
    if values:
        for label, fraction in [("p50_ms", 0.5), ("p95_ms", 0.95), ("max_ms", 1)]:
            result[label] = values[ceil(len(values) * fraction) - 1] / 1000
    return result


def context_cases(engine, truth, predictions, texts):
    for ident in ("I01", "I02", "I03", "I05", "I06"):
        key = (engine, ident)
        expected = truth[ident]["lines"]
        manual = "\n".join(line["text"] for line in expected)
        if ident != "I06":
            manual = manual.replace("-\n", "").replace("\n", " ")
        yield dict(id=ident, engine=engine, split=truth[ident]["split"], manual=manual, full=texts.get(key),
                   lines=predictions[key], reference_boxes=expected)


def context_inputs(cases):
    for case in cases:
        ident, engine = case["id"], case["engine"]
        rows = [(f"{ident}.{engine}.full", case["full"])]
        rows.extend((f"{ident}.{engine}.line{index}", line["text"])
                    for index, line in enumerate(case["lines"], 1))
        for key, text in rows:
            if text and text.strip():
                yield dict(id=key, split=case["split"], source="en", target="zh-Hans", text=text)


def translated_rows(context, outputs):
    for case in context:
        lines = []
        for index, line in enumerate(case["lines"], 1):
            ident = f"{case['id']}.{case['engine']}.line{index}"
            record = outputs.get(ident)
            if not record or not record.get("output", "").strip():
                raise ValueError(f"missing output {ident}")
            if record["text"] != line["text"] or record["target"] != "zh-Hans":
                raise ValueError(f"stale OCR or target mismatch {ident}")
            lines.append(dict(line, output=record["output"]))
        if lines:
            yield dict(id=case["id"], lines=lines)


def evaluate(fixtures, report, output, translations=None):
    truth = {}
    manifest = (fixtures / "images.jsonl").read_bytes()
    manifest_hash = sha256(manifest).hexdigest()
    for line in manifest.decode("utf-8").splitlines():
        entry = json.loads(line)
        ident = entry["id"]
        if ident in truth or sha256((fixtures / f"{ident}.png").read_bytes()).hexdigest() != entry["sha256"]:
            raise ValueError(f"duplicate image or SHA-256 mismatch: {ident}")
        truth[ident] = entry

    predictions = defaultdict(list)
    results, texts = {}, {}
    inputs_by_engine = defaultdict(dict)
    runtime = defaultdict(list)
    with report.open(encoding="utf-8", newline="") as stream:
        rows = csv.DictReader(stream)
        if not {"png_sha256", "manifest_sha256"} <= set(rows.fieldnames or []):
            raise ValueError("legacy OCR CSV without input hashes, rerun recognition to compare")
        for row in rows:
            engine, ident, run = row["engine"], row["id"], row["run"]
            key = (engine, ident)
            if row["manifest_sha256"] != manifest_hash:
                raise ValueError(f"measurement manifest SHA-256 mismatch: {key}")
            if ident not in truth or row["png_sha256"] != truth[ident]["sha256"]:
                raise ValueError(f"measurement PNG SHA-256 mismatch: {key}")
            inputs_by_engine[engine][ident] = row["png_sha256"]
            if run == "line":
                x, y, w, h = (float(row[k]) for k in ("x", "y", "width", "height"))
                predictions[key].append(dict(text=row["text"], box=[x, y, x + w, y + h]))
            else:
                runtime[engine, run].append(row)
                if run == "image":
                    if key in results or ident not in truth:
                        raise ValueError(f"duplicate or unknown image: {key}")
                    results[key] = row["status"]
                    if row["status"] == "ok":
                        texts[key] = row["text"]

    engines = {engine for engine, _ in results}
    if not engines or engines != inputs_by_engine.keys() or any(
            (engine, ident) not in results for engine in engines for ident in truth):
        raise ValueError("incomplete report, supply every image including explicit failures")
    output.mkdir(parents=True, exist_ok=True)
    if translations:
        from blind import read
        responses = read(translations)
    manual, inputs = {}, []
    for engine in sorted(engines):
        if not engine.isascii() or not engine.replace("-", "").isalnum():
            raise ValueError("unexpected model id")
        metrics, detail = defaultdict(Counter), {}
        for ident, entry in truth.items():
            key = (engine, ident)
            if results[key] != "ok":
                row = Counter(failed=1)
            else:
                row = score(entry["lines"], predictions[key])
            detail[ident] = row
            for category in ("total", entry["split"], entry["scene"]):
                metrics[category].update(row)
        timing = {k: timings(v) for (model, k), v in runtime.items() if model == engine}
        if (engine, "reload") in runtime:
            timing["reload"]["runs_ms"] = [int(r["micros"]) / 1000 for r in runtime[engine, "reload"]]
        for row in metrics.values():
            if row["chars"]:
                row["cer_pct"] = round(100 * row["errors"] / row["chars"], 3)
        context = [] if all(k.startswith("L") for k in truth) else list(
            context_cases(engine, truth, predictions, texts))
        for case in context:
            ident = case["id"]
            manual[ident] = dict(id=f"{ident}.manual", split=case["split"],
                                 source="en", target="zh-Hans", text=case["manual"])
        inputs.extend(context_inputs(context))
        if translations:
            rows = list(translated_rows(context, responses))
            with (output / f"{engine}.jsonl").open("w", encoding="utf-8") as stream:
                for row in rows:
                    print(json.dumps(row, ensure_ascii=False), file=stream)
        data = dict(engine=engine, manifest_sha256=manifest_hash, png_sha256=inputs_by_engine[engine],
                    metrics=metrics, timing=timing, detail=detail, context=context)
        (output / f"{engine}.json").write_text(json.dumps(data, indent=2, ensure_ascii=False), encoding="utf-8")
        print(engine, dict(metrics["total"]), timing)
    with (output / "context.jsonl").open("w", encoding="utf-8") as stream:
        for row in [*manual.values(), *inputs]:
            print(json.dumps(row, ensure_ascii=False), file=stream)


if __name__ == "__main__":
    from argparse import ArgumentParser

    parser = ArgumentParser(description=__doc__)
    for name in ("fixtures", "report", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--translations", type=Path)
    args = parser.parse_args()
    evaluate(args.fixtures, args.report, args.output, args.translations)
