"""Compare two local OCR score directories with an identical manifest."""
import json
import re
from pathlib import Path


def reports(directory):
    data = {}
    for file in sorted(directory.glob("*.json")):
        item = json.loads(file.read_text(encoding="utf-8"))
        if file.stem != item["engine"]:
            raise ValueError(f"unexpected report {file.name}")
        data[file.stem] = item
    return data


def compare(before, after):
    first, second = reports(before), reports(after)
    if not first or first.keys() != second.keys():
        raise ValueError("both reports must include the same engines")
    runs = [*first.values(), *second.values()]
    for run in runs:
        if not run.get("png_sha256") or not run.get("manifest_sha256"):
            raise ValueError("legacy OCR scores without input hashes, rerun recognition to compare")
        if run["png_sha256"].keys() != run["detail"].keys():
            raise ValueError("incomplete measured image hashes")
        if any(not isinstance(value, str) or not re.fullmatch("[0-9a-f]{64}", value)
               for value in [run["manifest_sha256"], *run["png_sha256"].values()]):
            raise ValueError("invalid measurement SHA-256")
    fingerprints = {run["manifest_sha256"] for run in runs}
    if len(fingerprints) != 1:
        raise ValueError("different image manifests")
    if any(run["png_sha256"] != runs[0]["png_sha256"] for run in runs[1:]):
        raise ValueError("different measured PNG hashes")

    print("# 同图 OCR 复测\n")
    print("已核对各引擎在识别时记录的每张 PNG 哈希。")
    print(f"图集与标注 SHA-256 为 `{fingerprints.pop()}`。\n")
    print("箭头左为改前，右为改后。失败调用单列，字错率只统计返回成功的图片。")
    print("错序按图片计，漏行、额外行和错框按行计。耗时单位为毫秒。")
    print("表内耗时含并行调度和机器负载影响，不能单凭差值归因。\n")
    for engine, old in first.items():
        new = second[engine]
        changes = [k for k, row in old["detail"].items() if row != new["detail"][k]]
        print(f"## {engine}\n")
        print("指标变化图号为 " + ("、".join(changes) or "无") + "。\n")
        print("| 分类 | 失败 | 字错数 / 字数 | 字错率 % | 漏行 | 额外行 | 错序 | 错框 |")
        print("|---|---|---|---|---|---|---|---|")
        for category, row in old["metrics"].items():
            pair = (row, new["metrics"][category])
            counts = " → ".join(f"{item.get('errors', 0)} / {item.get('chars', 0)}" for item in pair)
            rates = " → ".join(str(item.get("cer_pct", "—")) for item in pair)
            fields = [" → ".join(str(item.get(k, 0)) for item in pair)
                      for k in ("failed", "missing", "extra", "order", "boxes")]
            print("| " + " | ".join([category, fields[0], counts, rates, *fields[1:]]) + " |")
        print("\n| 请求 | 样本数 | 失败 | P50 | P95 | 最大 |")
        print("|---|---|---|---|---|---|")
        for step, row in old["timing"].items():
            pair = (row, new["timing"][step])
            fields = [" → ".join(str(item.get(k, "—")) for item in pair)
                      for k in ("n", "failures", "p50_ms", "p95_ms", "max_ms")]
            print("| " + " | ".join([step, *fields]) + " |")
        if "reload" in old["timing"]:
            print("\n逐次重新加载的总耗时为 " + " → ".join(
                str(run["timing"]["reload"]["runs_ms"]) for run in (old, new)) + "。")
        print()


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    args = parser.parse_args()
    compare(args.before, args.after)
