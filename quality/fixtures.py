"""Offline text and OCR fixtures. No network access or application data."""
import csv
import json
from hashlib import sha256
from itertools import permutations
from pathlib import Path

ROOT = Path(__file__).parent
LANGUAGES = {"zh-Hans", "zh-Hant", "en", "ja", "ko", "fr", "de", "es", "ru"}


def rows(name):
    with (ROOT / name).open(encoding="utf-8", newline="") as stream:
        yield from csv.DictReader(stream, delimiter="\t")


def texts():
    for filename in ("text.tsv", "languages.tsv"):
        for row in rows(filename):
            languages = sorted(k for k in LANGUAGES if row.get(k))
            for src, dst in permutations(languages, 2):
                if filename == "languages.tsv" and "en" not in (src, dst) and {src, dst} != {"zh-Hans", "zh-Hant"}:
                    continue
                yield {
                    "id": f"{row['group']}.{src}.{dst}",
                    "split": row["split"], "domain": row["domain"],
                    "source": src, "target": dst,
                    "text": row[src], "reference": row[dst], "check": row["check"],
                }


def _contrast_pairs():
    originals = {item["id"]: item for item in texts()}
    for row in rows("contrasts.tsv"):
        item = dict(originals[row["case"]], split="regression", check=row["check"])
        yield item, row["contrast"], row["reference"]
    # Standalone pairs must not change the development and test corpus.
    for row in rows("semantic_pairs.tsv"):
        _, source, target = row["case"].split(".")
        item = dict(id=row["case"], split="regression", domain=row["domain"],
                    source=source, target=target, text=row["text"],
                    reference=row["reference"], check=row["check"])
        yield item, row["contrast"], row["contrast_reference"]


def contrasts():
    """Previously reviewed examples and their neighbours are never held out."""
    for item, text, reference in _contrast_pairs():
        yield item
        yield dict(item, id=item["id"] + ".contrast", text=text, reference=reference)


def images():
    return rows("images.tsv")


def linebreaks():
    """Matched line/paragraph breaks, including UI labels and continuous prose."""
    for row in images():
        if row["scene"] not in ("technical", "ui"):
            continue
        source, target = ("zh-Hans", "en") if row["id"] == "I09" else ("en", "zh-Hans")
        for kind, separator in (("line", "\n"), ("paragraph", "\n\n")):
            yield dict(id=f"{row['id']}.{kind}", split=row["split"], source=source, target=target,
                       text=row["labels"].replace("|", separator))


def render(row, output, font_dir):
    from PIL import Image, ImageDraw, ImageFont

    scene = row["scene"]
    scale = int(scene.removeprefix("scale")) / 100 if scene.startswith("scale") else 1
    dark = scene == "dark"
    bg, fg = ("#272727", "#fafafa") if dark else ("#fafafa", "#202020")
    size = round(12 if scene == "small" else 20 * scale)
    picture = Image.new("RGB", (round(550 * scale), round(126 * scale)), bg)
    draw = ImageDraw.Draw(picture)
    if scene == "table":
        for y in (12, 61, 112):
            draw.line((12, y, 534, y), fill="#c9c9c9")
        for x in (12, 268, 534):
            draw.line((x, 12, x, 112), fill="#c9c9c9")
    elif scene == "columns":
        draw.line((268, 12, 268, 112), fill="#dedede")

    lines = []
    for i, label in enumerate(row["labels"].split("|")):
        if scene == "table":
            y, x = divmod(i, 2)
        else:
            x, y = divmod(i, 2)
        pos = round((24 + 260 * x) * scale), round((26 + 48 * y) * scale)
        font_file = "segoeui.ttf"
        if any("\uac00" <= c <= "\ud7a3" for c in label):
            font_file = "malgun.ttf"
        elif any("\u3040" <= c <= "\u30ff" for c in label):
            font_file = "YuGothM.ttc"
        elif not label.isascii():
            font_file = "msyh.ttc"
        font = ImageFont.truetype(str(font_dir / font_file), size)
        box = draw.textbbox(pos, label, font=font)
        if box[2] >= picture.width or box[3] >= picture.height or (x == 0 and scene in {"table", "columns"} and box[2] >= 268):
            raise ValueError(f"label does not fit: {row['id']}")
        draw.text(pos, label, fill=fg, font=font)
        lines.append(dict(text=label, box=box, font=font_file))

    path = output / (row["id"] + ".png")
    picture.save(path)
    return dict(id=row["id"], split=row["split"], scene=scene, lines=lines,
                sha256=sha256(path.read_bytes()).hexdigest())


def generate(output, font_dir):
    output.mkdir(parents=True, exist_ok=True)
    manual = list(texts())
    automatic = [dict(row, source="auto") for row in manual]
    for stem, data in (("text", manual), ("auto", automatic), ("linebreaks", list(linebreaks())),
                       ("contrasts", list(contrasts())),
                       ("images", [render(row, output, font_dir) for row in images()])):
        with (output / f"{stem}.jsonl").open("w", encoding="utf-8") as stream:
            for item in data:
                print(json.dumps(item, ensure_ascii=False), file=stream)
        print(f"{stem} count={len(data)} test={sum(r['split'] == 'test' for r in data)}")


if __name__ == "__main__":
    from argparse import ArgumentParser

    parser = ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--font-dir", type=Path, default=Path("C:/Windows/Fonts"))
    args = parser.parse_args()
    generate(args.output, args.font_dir)
