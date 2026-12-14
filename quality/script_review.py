"""Flag script mismatches for review. This does not measure translation accuracy."""
from collections import Counter, defaultdict
from pathlib import Path
import re

from blind import read

# Deliberately small set of distinct forms seen in the fixtures. Names, quotations
# and cross-language loanwords may legitimately retain a different script.
SIMPLIFIED = "译软档请关断缆电线开换载盘设动页链接认显输这选单务导图点复读签备时钟发网络简体储门话从头为个过应还后进经对吗条机实场览"
TRADITIONAL = "譯軟檔請關斷纜電線開換載盤設動頁鏈接認顯輸這選單務導圖點複讀簽備時鐘發網絡簡體儲門話從頭為個過應還後進經對嗎條機實場覽"
DIFFERENT = {
    "zh-Hans": set(TRADITIONAL) - set(SIMPLIFIED),
    "zh-Hant": set(SIMPLIFIED) - set(TRADITIONAL),
}
SCRIPTS = {
    "ja": r"[ぁ-ヿ一-鿿]",
    "ko": r"[가-힣ㄱ-ㆎ]",
    "ru": r"[А-яЁё]",
    "zh-Hans": r"[一-鿿]",
    "zh-Hant": r"[一-鿿]",
}
LATIN = r"[A-Za-zÀ-ÿ]"
# Look ahead so copied text is detected even inside a longer Han run.
HAN_PAIRS = re.compile(r"(?=([\u3400-\u4dbf\u4e00-\u9fff]{2}))")


def flags(row):
    if row.get("error") or not row.get("output", "").strip():
        return ["failed"]
    output = row["output"].strip()
    target = row["target"]
    reasons = []
    if output == row["text"].strip() and row["source"] != target:
        reasons.append("unchanged")
    if not re.search(SCRIPTS.get(target, LATIN), output):
        reasons.append("missing_script")
    if target in DIFFERENT and DIFFERENT[target].intersection(output):
        reasons.append("check_variant")
    if target in DIFFERENT and re.search(r"[ぁ-ゖァ-ヺ가-힣]", output):
        reasons.append("mixed_script")
    # Korean can include Hanja. Flag shared pairs for review, not as errors.
    if target == "ko" and re.search(SCRIPTS["ko"], output):
        if not set(HAN_PAIRS.findall(output)).isdisjoint(HAN_PAIRS.findall(row["text"])):
            reasons.append("mixed_script")
    if target not in SCRIPTS and re.search(r"[ぁ-ヿ一-鿿가-힣]{3,}", output):
        reasons.append("mixed_script")
    return reasons


def summarize(path, split):
    groups = defaultdict(Counter)
    records = read(path)
    for row in records.values():
        if row["split"] != split:
            continue
        pair = f"{row['source']}→{row['target']}"
        count = groups[pair]
        count["n"] += 1
        problems = flags(row)
        if problems:
            count["flagged"] += 1
            count.update(problems)
            print(row["id"], *problems)
    for pair, count in sorted(groups.items()):
        print(pair, dict(count))
    print("total", dict(sum(groups.values(), Counter())))
    if split == "regression":
        for ident, row in records.items():
            if row["split"] != split or ident.endswith(".contrast"):
                continue
            neighbour = records[ident + ".contrast"]
            if "failed" not in flags(row) and "failed" not in flags(neighbour):
                if row["output"].strip() == neighbour["output"].strip():
                    print(ident, "identical_outputs")


if __name__ == "__main__":
    from argparse import ArgumentParser

    parser = ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path)
    parser.add_argument("--split", required=True, choices=("dev", "test", "regression"))
    args = parser.parse_args()
    summarize(args.run, args.split)
