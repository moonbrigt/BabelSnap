"""Drive the production OCR layout with prior line boxes and local HY-MT outputs."""
import csv
import json
import subprocess
from hashlib import sha256
from pathlib import Path

from fixtures import LANGUAGES
from ocr import evaluate, score


def read(path):
    with path.open(encoding="utf-8") as stream:
        yield from map(json.loads, stream)


def write(path, rows):
    with path.open("x", encoding="utf-8") as stream:
        for row in rows:
            print(json.dumps(row, ensure_ascii=False), file=stream)


def extract(report, reorder):
    data = {}
    with report.open(encoding="utf-8", newline="") as stream:
        for row in csv.DictReader(stream):
            ident, engine = row["id"], row["engine"]
            if row["run"] == "image":
                if row["status"] == "ok":
                    data[engine, ident] = dict(engine=engine, id=ident, full=row["text"],
                                               lines=[], reorder=reorder)
            elif row["run"] == "line":
                x, y, w, h = [float(row[k]) for k in ("x", "y", "width", "height")]
                data[engine, ident]["lines"].append(dict(text=row["text"], box=[x, y, x+w, y+h]))
    return data


def manual(entry):
    ident = entry["id"]
    labels = [line["text"] for line in entry["lines"]]
    if "target" in entry:
        if entry["scene"] == "prose":
            separator = "" if entry["language"] in {"ja", "zh-Hans", "zh-Hant"} else " "
            return separator.join(labels)
        return "\n".join(labels)
    if ident in {"I01", "I02", "I03", "I05", "L03"}:
        return "\n".join(labels).replace("-\n", "").replace("\n", " ")
    if ident in {"L01", "L02"}:
        return "\n".join([*labels[:2], " ".join(labels[2:4]), " ".join(labels[4:])])
    return "\n".join(labels)


def paragraph_id(index, paragraph):
    # Distinguish the single-line provider route even when the raw input
    # matches a previous per-line request and the same model was used.
    label = paragraph["end"] - paragraph["start"] == 1 and not paragraph.get("prefix")
    return f"paragraph{index}" + (".label" if label else "")


def evaluation_route(item):
    ident = item["id"]
    extended = ident.startswith("L") and "L29" <= ident <= "L64"
    if extended and "target" not in item:
        raise ValueError("missing image direction " + ident)
    if "target" not in item:
        # Preserve the original English regression subset and request IDs.
        legacy = {f"I{i:02}" for i in range(1, 9)} | {"L01", "L02", "L03", "L05", "L16"}
        if item["id"] not in legacy:
            return None
        if item.get("language", "en") != "en":
            raise ValueError("unexpected legacy direction " + item["id"])
        return dict(split="regression", source="en", target="zh-Hans")
    source, target = item.get("language"), item["target"]
    if source not in LANGUAGES or target not in LANGUAGES or source == target:
        raise ValueError("invalid image direction " + item["id"])
    return dict(split=item["split"], source=source, target=target)


def prompts(truth, plans):
    routes = {ident: evaluation_route(item) for ident, item in truth.items()}
    for ident, item in truth.items():
        if route := routes[ident]:
            yield dict(id=f"{ident}.manual", text=manual(item), **route)
    for plan in plans:
        ident = plan["id"]
        route = routes[ident]
        if not route:
            continue
        for key in ("source", "target"):
            if plan.get(key) is None and "target" not in truth[ident]:
                continue
            if plan.get(key) != route[key]:
                raise ValueError("stale layout direction " + ident)
        prefix = f"{ident}.{plan['engine']}."
        rows = [("full", plan["full"])]
        rows.extend((f"line{i}", row["text"]) for i, row in enumerate(plan["lines"]))
        rows.extend((paragraph_id(i, row), row["text"]) for i, row in enumerate(plan["paragraphs"])
                    if not row["verbatim"])
        for name, text in rows:
            if text.strip():
                request = dict(id=prefix + name, text=text, **route)
                if name.endswith(".label"):
                    request["image_label"] = True
                yield request


def prompt_key(row):
    return row["source"], row["target"], row["text"], row.get("image_label", False)


def unique_prompts(rows):
    """An explicitly paired reuse run, distinct from independent performance runs."""
    seen = {}
    for row in rows:
        key = prompt_key(row)
        if key not in seen:
            seen[key] = row
            yield row


def prepare(fixtures, report, output, program, replay):
    output.mkdir(parents=True, exist_ok=False)
    evaluate(fixtures, report, output / "measured")  # validates all labels, hashes, completeness
    truth = {row["id"]: row for row in read(fixtures / "images.jsonl")}
    cases = extract(report, replay)
    for (_, ident), case in cases.items():
        item = truth[ident]
        case["source"] = item.get("language", "en")
        if "target" in item:
            case["target"] = evaluation_route(item)["target"]
    write(output / "input.jsonl", cases.values())
    subprocess.run([str(program.resolve()), str(fixtures), str(output / "input.jsonl"),
                    str(output / "plans")], check=True)
    plans = list(read(output / "plans/layout.jsonl"))
    if len(plans) != len(cases) or {(p["engine"], p["id"]) for p in plans} != cases.keys():
        raise ValueError("incomplete layout results")
    rows = list(prompts(truth, plans))
    write(output / "requests.jsonl", rows)
    write(output / "paired.jsonl", unique_prompts(rows))
    detail = []
    for plan in plans:
        engine, ident = plan["engine"], plan["id"]
        before = cases[engine, ident]["lines"]
        after = plan["lines"]
        expected = truth[ident]["lines"]
        detail.append(dict(engine=engine, id=ident, before=score(expected, before),
                           after=score(expected, after), inputs=[p["text"] for p in plan["paragraphs"]]))
    write(output / "comparison.jsonl", detail)


def verify_outputs(requests, responses, paired):
    requests, responses = list(requests), list(responses)
    expected = list(unique_prompts(requests)) if paired else requests
    by_id = {r["id"]: r for r in responses}
    if len({r["id"] for r in requests}) != len(requests):
        raise ValueError("duplicate requests")
    if len(by_id) != len(responses) or by_id.keys() != {r["id"] for r in expected}:
        raise ValueError("missing, duplicate or unexpected responses")
    if len({(r["engine"], r["version"], r.get("strategy")) for r in responses}) != 1:
        raise ValueError("mixed translation models or strategies")

    def key(row):
        return prompt_key(row) if paired else row["id"]

    outputs = {}
    for row in expected:
        result = by_id[row["id"]]
        if any(result[k] != row[k] for k in ("source", "target", "text")):
            raise ValueError("stale response " + row["id"])
        if not result.get("output", "").strip() or result.get("error"):
            raise ValueError("empty or failed response " + row["id"])
        outputs[key(row)] = result["output"]
    return {r["id"]: outputs[key(r)] for r in requests}


def protected_pixels(source, rendered, box):
    if source.size != rendered.size:
        raise ValueError("resized image")
    x, y, right, bottom = box
    if not (0 <= x < right <= source.width and 0 <= y < bottom <= source.height):
        raise ValueError("invalid protected region")
    a = source.crop(box).convert("RGBA").tobytes()
    b = rendered.crop(box).convert("RGBA").tobytes()
    return sum(a[i:i+4] != b[i:i+4] for i in range(0, len(a), 4))


def check_protection(fixtures, truth, output, plans):
    marked = [plan for plan in plans if truth[plan["id"]].get("protected")]
    if not marked:
        return
    from PIL import Image

    audit = []
    for plan in marked:
        ident, engine = plan["id"], plan["engine"]
        with Image.open(fixtures / f"{ident}.png") as source:
            for mode in ("line", "paragraph"):
                with Image.open(output / "images" / f"{engine}-{ident}-{mode}.png") as rendered:
                    for region in truth[ident]["protected"]:
                        changed = protected_pixels(source, rendered, region["box"])
                        audit.append(dict(id=ident, engine=engine, mode=mode, **region,
                                          changed_pixels=changed))
    write(output / "protected.jsonl", audit)
    if any(r["changed_pixels"] for r in audit if r["mode"] == "paragraph"):
        raise ValueError("paragraph rendering changed protected pixels")


def coverage(truth, measurements, plans, rendered):
    """Retain every selected image, including failed and empty recognitions."""
    expected = {}
    for data in measurements:
        if data["detail"].keys() != truth.keys():
            raise ValueError("incomplete OCR measurements")
        for ident, detail in data["detail"].items():
            expected[data["engine"], ident] = not detail.get("failed")
    by_key = {(p["engine"], p["id"]): p for p in plans}
    if len(by_key) != len(plans) or by_key.keys() != {k for k, ok in expected.items() if ok}:
        raise ValueError("incomplete or duplicate layout results")
    selected = {k: by_key.get(k) for k in expected if evaluation_route(truth[k[1]])}
    omitted = {(r["engine"], r["id"]): r["omitted"] for r in rendered}
    if len(omitted) != len(rendered) or omitted.keys() != {
            k for k, p in selected.items() if p and p["lines"]}:
        raise ValueError("incomplete or duplicate rendered results")
    for key, plan in selected.items():
        engine, ident = key
        if plan is None:
            status = "ocr_failed"
        elif not plan["lines"]:
            status = "no_boxes" if plan["full"].strip() else "empty"
        elif not plan["full"].strip():
            status = "no_full_text"
        else:
            status = "rendered"
        yield dict(id=ident, engine=engine, status=status, omitted=omitted.get(key),
                   **evaluation_route(truth[ident]))


def reconstruct(prepared, responses, output, program, fixtures, paired):
    manifest = (fixtures / "images.jsonl").read_bytes()
    truth = {entry["id"]: entry for entry in map(json.loads, manifest.splitlines())}
    plans = list(read(prepared / "plans/layout.jsonl"))
    labels = list((prepared / "measured").glob("*.json"))
    if not labels:
        raise ValueError("missing layout results")
    measurements = []
    for label in sorted(labels):
        measurement = json.loads(label.read_text(encoding="utf-8"))
        if measurement["manifest_sha256"] != sha256(manifest).hexdigest():
            raise ValueError("stale fixture manifest")
        measurements.append(measurement)
    for ident, item in truth.items():
        if sha256((fixtures / f"{ident}.png").read_bytes()).hexdigest() != item["sha256"]:
            raise ValueError("stale image " + ident)
    requests = list(read(prepared / "requests.jsonl"))
    if requests != list(prompts(truth, plans)):
        raise ValueError("stale requests or layout results")
    result = verify_outputs(requests, read(responses), paired)
    rows, comparisons = [], []
    for plan in plans:
        ident = plan["id"]
        if not plan["lines"] or f"{ident}.manual" not in result:
            continue
        prefix = f"{ident}.{plan['engine']}."
        paragraph = [p["text"] if p["verbatim"] else p.get("prefix", "") + result[prefix + paragraph_id(i, p)]
                     for i, p in enumerate(plan["paragraphs"])]
        individual = [result[prefix + f"line{i}"] for i in range(len(plan["lines"]))]
        rows.append(dict(plan, translations=paragraph, individual=individual))
        route = evaluation_route(truth[ident])
        comparisons.append(dict(id=ident, engine=plan["engine"], source=plan["full"],
                                source_language=route["source"], target_language=route["target"],
                                inputs=[p["text"] for p in plan["paragraphs"]],
                                manual=result[f"{ident}.manual"], full=result.get(prefix+"full"),
                                line=individual, paragraph=paragraph))
    output.mkdir(parents=True, exist_ok=False)
    write(output / "translated.jsonl", rows)
    write(output / "results.jsonl", comparisons)
    subprocess.run([str(program.resolve()), str(fixtures), str(output / "translated.jsonl"),
                    str(output / "images")], check=True)
    rendered = list(read(output / "images/layout.jsonl"))
    records = list(coverage(truth, measurements, plans, rendered))
    write(output / "coverage.jsonl", records)
    for record in records:
        if record["status"] != "rendered" or record["omitted"]:
            print(record["engine"], record["id"], record["status"], "omitted", record["omitted"])
    check_protection(fixtures, truth, output, rows)


if __name__ == "__main__":
    from argparse import ArgumentParser

    parser = ArgumentParser(description=__doc__)
    parser.add_argument("program", type=Path, help="compiled quality_layout example")
    parser.add_argument("fixtures", type=Path)
    parser.add_argument("report", type=Path, help="OCR CSV or prepared directory for --responses")
    parser.add_argument("output", type=Path)
    parser.add_argument("--replay", action="store_true", help="reorder existing OCR boxes")
    parser.add_argument("--responses", type=Path)
    parser.add_argument("--paired", action="store_true", help="reuse identical requests once")
    args = parser.parse_args()
    if args.responses:
        reconstruct(args.report, args.responses, args.output, args.program, args.fixtures, args.paired)
    else:
        prepare(args.fixtures, args.report, args.output, args.program, args.replay)
