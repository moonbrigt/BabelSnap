"""Additional local OCR samples. Never reads screenshots or history."""
import json
from hashlib import sha256
from pathlib import Path
from time import perf_counter_ns

# Synthetic text. These snippets exercise the reported words and their
# near-neighbours. They make no assertion about the original post or its ending.
TOPICS = [
    ("technical", "en", ["Do not raise throughput by 10x", "unless storage has 40 GB free."]),
    ("code", "en", ["if (slot_1 != slot_O) {", "return buf[0] / 10.5;", "}"]),
    ("tokens", "en", ["10x  1/O/0  X Article  10X", "https://example.org/a_1?x=0&y=O"]),
    ("menu", "zh-Hans", ["新建文档", "打开最近使用的文件", "关闭当前窗口"]),
    ("chat", "zh-Hant", ["有收到轉帳通知嗎？", "還沒有，請再等五分鐘。"]),
    ("chat", "ko", ["파일을 받았어요?", "아직 받지 못했어요."]),
    ("web", "ja", ["画像を選択してください", "対応する形式は PNG と JPEG です。"]),
    ("technical", "de", ["Trennen Sie das Gerät nicht,", "bis die Übertragung beendet ist."]),
    ("technical", "fr", ["Ne débranchez pas le câble", "avant la fin de la copie."]),
    ("web", "es", ["¿Desea guardar los cambios?", "Hay 2 páginas sin guardar."]),
    ("menu", "ru", ["Открыть папку", "Показать скрытые файлы", "Закрыть окно"]),
]
FONTS = {"zh-Hans": "msyh.ttc", "zh-Hant": "msjh.ttc",
         "ja": "YuGothM.ttc", "ko": "malgun.ttf"}


class Sample:
    def __init__(self, fonts, scene, size, language="en", dark=False, split="regression"):
        from PIL import Image, ImageDraw

        self.fonts = fonts
        self.fg, self.bg = ("#f1f2f3", "#1c2228") if dark else ("#20252a", "#fafbfc")
        self.image = Image.new("RGB", size, self.bg)
        self.draw = ImageDraw.Draw(self.image)
        self.labels = dict(scene=scene, language=language, split=split, lines=[], protected=[])

    def line(self, text, x, y, size=20, font=None, role="text", fg=None):
        from PIL import ImageFont

        name = font or FONTS.get(self.labels["language"], "segoeui.ttf")
        face = ImageFont.truetype(str(self.fonts / name), size)
        box = self.draw.textbbox((x, y), text, font=face)
        if box[2] >= self.image.width or box[3] >= self.image.height:
            raise ValueError(f"text does not fit: {text}")
        self.draw.text((x, y), text, font=face, fill=fg or self.fg)
        self.labels["lines"].append(dict(text=text, box=box, font=name, role=role))
        return box

    def protect(self, role, box):
        self.labels["protected"].append(dict(role=role, box=box))


def posts(fonts):
    for dark in (False, True):
        sample = Sample(fonts, "post-dark" if dark else "post-light", (610, 288), dark=dark)
        draw = sample.draw
        draw.ellipse((18, 11, 68, 61), fill="#256773")
        draw.ellipse((26, 17, 53, 41), fill="#ffbe86")
        draw.ellipse((32, 40, 61, 51), fill="#ef9e50")
        sample.protect("avatar", [17, 10, 70, 63])
        sample.protect("handle", sample.line("@sample_author", 84, 18, 21, role="handle"))
        draw.ellipse((260, 26, 274, 40), fill="#198fc8")
        draw.line((263, 32, 266, 36, 271, 29), fill="#ffffff", width=2)
        sample.protect("badge", [259, 25, 276, 42])
        sample.line("X Article", 84, 62, 28, "segoeuib.ttf", "heading")
        sample.line("i told ai to compare prompt hacks with", 84, 111)
        sample.line("one master prompt, not summaries.", 84, 141)
        sample.line("Check for a strong recency bias", 84, 193)
        sample.line("before increasing the sample size by 10x.", 84, 223)
        yield sample


def layouts(fonts):
    yield from posts(fonts)
    for scene, lang, texts in TOPICS:
        sample = Sample(fonts, scene, (520, 158), lang,
                        split="test" if lang in ("fr", "ko", "es", "ru") else "regression")
        for index, text in enumerate(texts):
            sample.line(text, 52 if scene == "code" and index == 1 else 24,
                        12 + (32 if scene in ("code", "technical") else 46) * index, 20,
                        "consola.ttf" if scene == "code" else None, scene)
        yield sample
    sample = Sample(fonts, "columns-heading", (680, 208), split="test")
    sample.line("Device specifications and compatibility", 22, 4, 26, "segoeuib.ttf", "heading")
    for x, y, text in [(24, 58, "Colour displays support"), (24, 90, "a high contrast mode."),
                       (24, 147, "Viewing angles"), (385, 59, "Remote access"),
                       (385, 106, "Connect the cable"), (385, 137, "before signing in.")]:
        sample.line(text, x, y)
    sample.draw.line((350, 48, 350, 190), fill="#afafaf", width=2)
    sample.protect("divider", [350, 48, 352, 191])
    yield sample
    sample = Sample(fonts, "borderless-table", (540, 162), split="test")
    for i, text in enumerate(("Model", "Power", "North", "15 W", "South", "25 W")):
        sample.line(text, 20 + 256 * (i % 2), 14 + 44 * (i // 2), role="cell")
    yield sample
    sample = Sample(fonts, "button", (303, 91))
    sample.draw.rounded_rectangle((16, 16, 160, 72), 7, outline="#898989", width=2)
    sample.draw.rectangle((32, 37, 49, 54), fill="#3e9771")
    sample.protect("icon", [32, 37, 50, 55])
    for bounds in ([16, 16, 161, 19], [16, 70, 161, 73], [158, 16, 161, 73]):
        sample.protect("outline", bounds)
    sample.line("Send", 66, 30, role="button")
    sample.line("Cancel", 195, 30, role="button")
    yield sample


def patches(fonts):
    # One bounded text region per image. Only the previous pixels are
    # available to the transforms, never the original font or vector text.
    from PIL import Image, ImageOps

    for size, dark, antialias, weak, scale in [
        (10, False, True, True, 100), (11, True, True, True, 125),
        (12, False, False, False, 100), (20, False, True, False, 150),
    ]:
        for treatment in ("original", "contrast", "enlarge"):
            sample = Sample(fonts, "patch-" + treatment, (420, 88), dark=dark)
            sample.draw.fontmode = "L" if antialias else "1"
            color = ("#575d63" if dark else "#c0c1c2") if weak else sample.fg
            sample.line("Mode O1  10x  125 MB", 14, 22, round(size * scale / 100), fg=color)
            begin = perf_counter_ns()
            if treatment == "contrast":
                sample.image = ImageOps.autocontrast(sample.image)
            elif treatment == "enlarge":
                sample.image = sample.image.resize((840, 176), Image.Resampling.BICUBIC)
            sample.preprocess_us = (perf_counter_ns() - begin) / 1000
            if treatment == "enlarge":
                for line in sample.labels["lines"]:
                    line["box"] = [x * 2 for x in line["box"]]
            sample.labels["patch"] = dict(treatment=treatment, size=size, dark=dark,
                                          antialias=antialias, low_contrast=weak, scale=scale)
            yield sample


def multilingual_cases():
    """One prose, menu and notice per source, then matched target checks."""
    from fixtures import LANGUAGES, rows

    yield from rows("layout_languages.tsv")
    for target in sorted(LANGUAGES):
        source = "zh-Hans" if target == "en" else "en"
        text = "9 处更改中只保存了 4 处。" if target == "en" else "Only 4 of 9 changes were saved."
        yield dict(language=source, scene="target", first=text, second="", target=target,
                   check="共9处更改，只保存了4处，目标语及字形正确")


def multilingual_layouts(fonts):
    for case in multilingual_cases():
        scene = case["scene"]
        sample = Sample(fonts, scene, (600, 160), case["language"],
                        dark=scene == "menu", split="test")
        sample.labels.update(target=case["target"], check=case["check"])
        # A status indicator outside the text columns must survive both modes.
        sample.draw.ellipse((16, 22, 42, 48), fill="#358566")
        sample.protect("indicator", [15, 21, 44, 50])
        sample.line(case["first"], 68, 20, 21)
        if case["second"]:
            sample.line(case["second"], 68, 93 if scene == "menu" else 53, 21)
        yield sample


def generate(output, fonts, multilingual=False):
    output.mkdir(parents=True, exist_ok=False)
    with (output / "images.jsonl").open("x", encoding="utf-8") as manifest, (
            output / "preprocessing.jsonl").open("x", encoding="utf-8") as timings:
        extra = multilingual_layouts(fonts) if multilingual else ()
        for i, sample in enumerate((*layouts(fonts), *patches(fonts), *extra), 1):
            ident = f"L{i:02}"
            path = output / f"{ident}.png"
            sample.image.save(path)
            item = dict(id=ident, sha256=sha256(path.read_bytes()).hexdigest(), **sample.labels)
            print(json.dumps(item, ensure_ascii=False), file=manifest)
            if "patch" in item:
                print(json.dumps(dict(id=ident, microseconds=sample.preprocess_us)), file=timings)


if __name__ == "__main__":
    from argparse import ArgumentParser

    parser = ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--fonts", type=Path, default=Path("C:/Windows/Fonts"))
    parser.add_argument("--multilingual", action="store_true", help="append L29–64 language cases")
    args = parser.parse_args()
    generate(args.output, args.fonts, args.multilingual)
