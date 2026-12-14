"""Blind pairwise review of two authorized text runs. No service connections."""
import json
import random
from collections import Counter, defaultdict
from math import isfinite
from pathlib import Path
from statistics import median

from fixtures import contrasts, texts

CRITERIA = ("fidelity", "completeness", "terminology", "fluency")
CRITICAL = {"negation", "condition", "number", "unit", "missing_step", "reversed", "language"}


def read(path):
    records = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        row = json.loads(line)
        if row["id"] in records:
            raise ValueError(f"duplicate id {row['id']}")
        records[row["id"]] = row
    return records


def write(path, rows):
    with path.open("x", encoding="utf-8") as stream:
        for row in rows:
            print(json.dumps(row, ensure_ascii=False), file=stream)


def prepare(first, second, output, split, rng):
    left, right = read(first), read(second)
    cases = contrasts() if split == "regression" else texts()
    source = {item["id"]: item for item in cases}
    if split == "regression":
        if set(left) != set(source) or set(right) != set(source):
            raise ValueError("regression runs must include all cases and neighbours")
        models = {(r.get("engine"), r.get("version")) for run in (left, right) for r in run.values()}
        if len(models) != 1:
            raise ValueError("regression requires the same engine and version")
        for run in (left, right):
            if len({r.get("strategy") for r in run.values()}) != 1:
                raise ValueError("mixed strategies in a single regression run")
            for ident, row in run.items():
                if row.get("split") != split or row.get("source") != source[ident]["source"]:
                    raise ValueError(f"mismatched regression input {ident}")
    if set(left) != set(right) or not set(left) <= source.keys():
        raise ValueError("runs must cover the same known ids, including explicit failures")
    review, key = [], []
    for ident in sorted(left):
        item = source[ident]
        if item["split"] != split:
            continue
        runs = [left[ident], right[ident]]
        if runs[0]["source"] != runs[1]["source"]:
            raise ValueError(f"cannot compare automatic and manual input {ident}")
        for record in runs:
            if record["source"] not in (item["source"], "auto") or any(
                    record.get(k) != item[k] for k in ("text", "target")):
                raise ValueError(f"mismatched input {ident}")
            if not all(record.get(k) for k in ("engine", "version", "privacy")):
                raise ValueError(f"missing engine, version or privacy scope {ident}")
            elapsed = record.get("ms")
            if record.get("cost") is None or not isinstance(elapsed, (int, float)) or not isfinite(elapsed) or elapsed < 0:
                raise ValueError(f"missing cost or latency {ident}")
            if bool(record.get("error")) == bool(record.get("output", "").strip()):
                raise ValueError(f"expected either an output or an error {ident}")
        flip = rng.choice([False, True])
        key.append(dict(id=ident, flip=flip, runs=runs, expected_source=item["source"]))
        if any(run.get("error") for run in runs):
            continue
        a, b = reversed(runs) if flip else runs
        review.append(dict(**item, A=a["output"], B=b["output"], reason="",
                           critical_A=[], critical_B=[], **dict.fromkeys(CRITERIA, "")))
    if not key:
        raise ValueError("no samples for split")
    rng.shuffle(review)
    output.mkdir(parents=True, exist_ok=True)
    write(output / "key.jsonl", key)
    write(output / "review.jsonl", review)
    print(f"ready={len(review)} failed_pairs={len(key) - len(review)}")


def summarize(directory):
    key = read(directory / "key.jsonl")
    reviews = read(directory / "review.jsonl")
    required = {k for k, entry in key.items() if not any(run.get("error") for run in entry["runs"])}
    if set(reviews) != required:
        raise ValueError("missing or extra review")
    counts, latency = defaultdict(Counter), defaultdict(list)
    for ident, entry in key.items():
        runs = entry["runs"]
        pair = entry["expected_source"] + "→" + runs[0]["target"]
        score = counts[pair]
        score["n"] += 1
        for side, run in enumerate(runs):
            if run.get("error"):
                score[f"failed_{side}"] += 1
            else:
                latency[pair, side].append(run["ms"])
                # Routers can echo the requested language when no detection
                # was returned. Never count a manual source as detection.
                if run["source"] == "auto":
                    score[f"auto_n_{side}"] += 1
                    if run.get("detected") and run["detected"] != "auto":
                        score[f"detected_n_{side}"] += 1
                        score[f"exact_detection_{side}"] += run["detected"] == entry["expected_source"]
        if ident not in reviews:
            continue
        row = reviews[ident]
        if row["source"] != entry["expected_source"] or any(
                row[k] != runs[0][k] for k in ("text", "target")):
            raise ValueError(f"altered input {ident}")
        if not row["reason"].strip():
            raise ValueError(f"missing reason {ident}")
        score["reviewed"] += 1
        mapping = {"A": int(entry["flip"]), "B": int(not entry["flip"]), "tie": "tie"}
        for side in ("A", "B"):
            if runs[mapping[side]]["output"] != row[side]:
                raise ValueError(f"altered output {ident}")
            errors = set(row[f"critical_{side}"])
            if not errors <= CRITICAL:
                raise ValueError(f"unknown critical error {ident}")
            score[f"critical_{mapping[side]}"] += bool(errors)
            score.update(f"{error}_{mapping[side]}" for error in errors)
        for criterion in CRITERIA:
            score[f"{criterion}_{mapping[row[criterion]]}"] += 1
    for pair, score in sorted(counts.items()):
        for side in (0, 1):
            if samples := latency[pair, side]:
                score[f"median_ms_{side}"] = median(samples)
        print(pair, json.dumps(score, ensure_ascii=False))


if __name__ == "__main__":
    from argparse import ArgumentParser

    parser = ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True)
    setup = commands.add_parser("prepare")
    for name in ("first", "second", "directory"):
        setup.add_argument(name, type=Path)
    setup.add_argument("--split", choices=["dev", "test", "regression"], required=True)
    result = commands.add_parser("summarize")
    result.add_argument("directory", type=Path)
    args = parser.parse_args()
    if hasattr(args, "split"):
        prepare(args.first, args.second, args.directory, args.split, random.SystemRandom())
    else:
        summarize(args.directory)
