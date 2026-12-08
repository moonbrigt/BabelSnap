"""Local PDF extraction/composition. Never calls a network or translation service."""
import io
import base64
import hashlib
import json
import math
import os
import sys
import unicodedata
from ctypes import c_float
from contextlib import closing
from pathlib import Path

import pypdfium2 as pdfium
import pypdfium2.raw as raw
from fontTools.ttLib import TTFont
from fontTools import subset
from PIL import Image, ImageChops
from pypdf import PdfReader, PdfWriter, PageObject
from pypdf.generic import (ArrayObject, ContentStream, DecodedStreamObject,
                           DictionaryObject, FloatObject, NameObject, NumberObject, RectangleObject,
                           StreamObject, TextStringObject)


MAX_EXTRACT_BYTES = 180 * 1024 * 1024
MAX_PAGE_PIXELS = 32_000_000
MAX_DOCUMENT_PIXELS = 160_000_000


class ExtractionLimitError(ValueError):
    pass


def stream(writer, data, compress=False):
    obj = DecodedStreamObject()
    obj.set_data(data)
    return writer._add_object(obj.flate_encode() if compress else obj)


def dictionary(**values):
    return DictionaryObject({NameObject('/' + k): v for k, v in values.items()})


def multiply(c, m):
    return [c[0]*m[0]+c[2]*m[1], c[1]*m[0]+c[3]*m[1],
            c[0]*m[2]+c[2]*m[3], c[1]*m[2]+c[3]*m[3],
            c[0]*m[4]+c[2]*m[5]+c[4], c[1]*m[4]+c[3]*m[5]+c[5]]


# Recursive whitespace cuts: columns before rows, with spanning titles split into horizontal bands.
def order(items):
    if len(items) < 2:
        return items
    for axis in (0, 1):
        sorted_items = sorted(items, key=lambda u: u['Bounds'][axis])
        edge = sorted_items[0]['Bounds'][axis + 2]
        for i, item in enumerate(sorted_items[1:], 1):
            if item['Bounds'][axis] - edge > (12 if axis == 0 else 5):
                groups = [order(sorted_items[:i]), order(sorted_items[i:])]
                return sum(groups if axis == 0 else groups[::-1], [])
            edge = max(edge, item['Bounds'][axis + 2])
    return sorted(items, key=lambda u: (-u['Bounds'][3], u['Bounds'][0]))


def extract_text(path):
    unit_id = 0
    with pdfium.PdfDocument(str(path)) as document:
        for page_number in range(len(document)):
            units = []
            with closing(document[page_number]) as page, closing(page.get_textpage()) as text:
                line = []

                def flush():
                    nonlocal unit_id
                    if not line:
                        return
                    # Canonically equivalent CJK aliases from font maps are ordinary text to the translator.
                    # PDFium can expose supplementary characters as UTF-16 surrogate pairs.
                    value = ''.join(c[0] for c in line).encode('utf-16-le', 'surrogatepass').decode('utf-16-le')
                    value = unicodedata.normalize('NFC', value).strip()
                    if value:
                        boxes = [c[1] for c in line if not c[0].isspace()]
                        units.append(dict(Id=f'{page_number}:{unit_id}', Page=page_number,
                                          Text=value, Bounds=[min(b[0] for b in boxes), min(b[1] for b in boxes),
                                                             max(b[2] for b in boxes), max(b[3] for b in boxes)],
                                          Angle=line[0][2], RenderMode=line[0][3]))
                        unit_id += 1
                    line.clear()

                characters = text.count_chars()
                if characters > 1_000_000:
                    raise ExtractionLimitError('page text budget exceeded')
                for i in range(characters):
                    obj = raw.FPDFText_GetTextObject(text, i)
                    render_mode = raw.FPDFTextObj_GetTextRenderMode(obj) if obj else (line[-1][3] if line else 0)
                    if render_mode == 3:
                        continue  # Invisible OCR layers must not duplicate the image OCR pass.
                    code = raw.FPDFText_GetUnicode(text, i)
                    if not code:
                        continue
                    char = chr(code)
                    if char in '\r\n':
                        flush()
                        continue
                    box = text.get_charbox(i, loose=True)
                    # PDFium reports clockwise angles; content matrices use counterclockwise radians.
                    angle = (-float(raw.FPDFText_GetCharAngle(text, i))) % (2 * math.pi)
                    if line:
                        last = line[-1]
                        # A wide gutter is a column boundary even when the PDF text stream is row-major.
                        if render_mode != last[3] or abs(angle - last[2]) > .05 or (abs(angle) < .05 and
                            (abs(box[1] - last[1][1]) > max(4, box[3] - box[1]) or
                             box[0] - last[1][2] > max(14, 2 * (box[3] - box[1])))):
                            flush()
                    line.append((char, box, angle, render_mode))
                flush()
            print(json.dumps([page_number + 1, len(document)]), flush=True)
            yield page_number, order(units)


def image_placements(page, reader):
    placements = {}

    def walk(holder, resources, matrix, path, ancestors):
        source = holder.get_contents() if isinstance(holder, PageObject) else holder
        if source is None:
            return
        stack = []
        inline_index = 0
        resources = resources.get_object()
        objects = resources.get('/XObject', DictionaryObject()).get_object()
        for operands, op in ContentStream(source, reader).operations:
            if op == b'q':
                stack.append(matrix[:])
            elif op == b'Q' and stack:
                matrix = stack.pop()
            elif op == b'cm':
                matrix = multiply(matrix, [float(v) for v in operands])
            elif op == b'INLINE IMAGE':
                key = path + (f'~{inline_index}~',)
                placements.setdefault(key, []).append(matrix[:])
                inline_index += 1
            elif op == b'Do':
                name = str(operands[0])
                ref = objects.get(name)
                if ref is None:
                    continue
                obj = ref.get_object()
                key = path + (name,)
                if obj.get('/Subtype') == '/Image':
                    placements.setdefault(key, []).append(matrix[:])
                elif obj.get('/Subtype') == '/Form':
                    if id(obj) in ancestors:
                        raise ValueError('recursive form')
                    walk(obj, obj.get('/Resources', resources),
                         multiply(matrix, [float(v) for v in obj.get('/Matrix', [1, 0, 0, 1, 0, 0])]),
                         key, ancestors + (id(obj),))
    walk(page, page.get('/Resources', DictionaryObject()), [1, 0, 0, 1, 0, 0], (), ())
    return placements


def document_images(holder, pdf, inherited=None, path=(), ancestors=(), reserve=None):
    """Enumerate local images in each Form; pypdf's page iterator omits Form inline images."""
    resources = holder.get('/Resources', inherited or DictionaryObject()).get_object()
    source = holder.get_contents() if isinstance(holder, PageObject) else holder
    if source is None:
        return
    objects = resources.get('/XObject', DictionaryObject()).get_object()
    proxy = PageObject(pdf)
    local_resources = DictionaryObject(resources)
    local_resources[NameObject('/XObject')] = DictionaryObject({
        k: v for k, v in objects.items() if v.get_object().get('/Subtype') == '/Image'})
    proxy[NameObject('/Resources')] = local_resources
    proxy[NameObject('/Contents')] = source
    operations = ContentStream(source, pdf).operations
    if reserve:
        for obj in local_resources['/XObject'].values():
            image = obj.get_object()
            reserve(image['/Width'], image['/Height'])
        # pypdf decodes inline images while enumerating the keys.
        for operands, op in operations:
            if op == b'INLINE IMAGE':
                settings = operands['settings']
                reserve(settings.get('/W', settings.get('/Width')), settings.get('/H', settings.get('/Height')))
    for key in proxy.images.keys():
        yield path + (str(key),), proxy.images[key]
    visited = set()
    for operands, op in operations:
        if op != b'Do' or operands[0] in visited:
            continue
        name = operands[0]
        visited.add(name)
        ref = objects.get(name)
        if ref is None:
            continue
        obj = ref.get_object()
        if obj.get('/Subtype') == '/Form':
            if id(obj) in ancestors:
                raise ValueError('recursive form')
            yield from document_images(obj, pdf, resources, path + (str(name),), ancestors + (id(obj),), reserve)


def extract_images(path, text_pages):
    document_pixels = 0
    reader = PdfReader(path, strict=True)
    with pdfium.PdfDocument(str(path)) as document:
        for number, page in enumerate(reader.pages):
            page_pixels = 0

            def reserve(width, height):
                nonlocal page_pixels, document_pixels
                pixels = int(width) * int(height)
                if pixels <= 0 or page_pixels + pixels > MAX_PAGE_PIXELS:
                    raise ExtractionLimitError('page image pixel budget exceeded')
                if document_pixels + pixels > MAX_DOCUMENT_PIXELS:
                    raise ExtractionLimitError('document image pixel budget exceeded')
                page_pixels += pixels
                document_pixels += pixels

            if number not in text_pages:
                with closing(document[number]) as rendered:
                    reserve(math.ceil(rendered.get_width() * 2), math.ceil(rendered.get_height() * 2))
                    with closing(rendered.render(scale=2)) as bitmap, bitmap.to_pil() as image:
                        yield f'{number}:scan', number, image, []
            else:
                placements = image_placements(page, reader)
                for index, (key, image) in enumerate(document_images(page, reader, reserve=reserve)):
                    with image.image.convert('RGBA' if 'A' in image.image.getbands() else 'RGB') as converted:
                        yield f'{number}:image:{index}', number, converted, placements.get(key, [])


def write_extraction(source, target, max_bytes=MAX_EXTRACT_BYTES):
    written = 0
    try:
        with target.open('wb') as output:
            def write(data):
                nonlocal written
                if written + len(data) > max_bytes:
                    raise ExtractionLimitError('extracted JSON byte budget exceeded')
                output.write(data)
                written += len(data)

            def encode(value):
                return json.dumps(value, ensure_ascii=False, allow_nan=False).encode('utf-8')

            write(b'{"Units":[')
            first = True
            text_pages = set()
            count = 0
            with closing(extract_text(source)) as pages:
                for page, units in pages:
                    count += 1
                    if units:
                        text_pages.add(page)
                    for unit in units:
                        if not first:
                            write(b',')
                        write(encode(unit))
                        first = False
            write(b'],"PageCount":')
            write(encode(count))
            write(b',"Images":[')
            first = True
            with closing(extract_images(source, text_pages)) as images:
                for image_id, page, image, matrices in images:
                    with io.BytesIO() as png:
                        image.save(png, format='PNG')
                        with png.getbuffer() as pixels:
                            # Base64 adds four bytes for every three input bytes.
                            if written + 4 * ((len(pixels) + 2) // 3) > max_bytes:
                                raise ExtractionLimitError('extracted JSON byte budget exceeded')
                            if not first:
                                write(b',')
                            write(encode(dict(Id=image_id, Page=page, Matrices=matrices))[:-1])
                            write(b',"Png":"')
                            write(base64.b64encode(pixels))
                            write(b'"}')
                            first = False
            write(b']}')
    except Exception:
        target.unlink(missing_ok=True)
        raise


def preserve_image_frame(original, png):
    # A cropped OCR line can touch an image frame. Keep its surviving pixels, not cropped source glyphs.
    def matches(source, box, color):
        with source.crop(box) as strip, Image.new('RGBA', strip.size, color) as solid:
            with ImageChops.difference(strip, solid) as difference:
                return difference.getbbox(alpha_only=False) is None

    with original.convert('RGBA') as source, io.BytesIO(base64.b64decode(png)) as data:
        with Image.open(data) as translated:
            if source.size != translated.size:
                raise ValueError('translated image dimensions changed')
            width, height = source.size
            color = source.getpixel((0, 0))
            depth = 0
            for inset in range(min(width, height) // 2):
                edges = [(0, inset, width, inset+1), (0, height-inset-1, width, height-inset)]
                if not all(matches(source, box, color) for box in edges):
                    break
                depth += 1
            if depth == 0 or depth == min(width, height) // 2:
                return png
            sides = [(0, 0, depth, height), (width-depth, 0, width, height)]
            if not any(matches(source, box, color) for box in sides):
                return png
            inside = source.getpixel((depth, depth))
            if inside == color or not all(matches(source, box, inside)
                    for box in [(depth, depth, width-depth, depth+1),
                                (depth, height-depth-1, width-depth, height-depth)]):
                return png  # Uniform page margins are not a frame and must remain available for layout.
            horizontal = [(0, 0, width, depth), (0, height-depth, width, height)]
            with translated.convert('RGBA') as output, io.BytesIO() as buffer:
                for box in horizontal + sides:
                    with source.crop(box) as strip, Image.new('RGBA', strip.size, color) as solid:
                        with ImageChops.difference(strip, solid) as difference:
                            # Luminance would ignore alpha and round some nonzero RGB differences to zero.
                            with difference.getchannel('R') as red, difference.getchannel('G') as green, \
                                 difference.getchannel('B') as blue, difference.getchannel('A') as alpha:
                                with ImageChops.lighter(red, green) as rg, ImageChops.lighter(blue, alpha) as ba:
                                    with ImageChops.lighter(rg, ba) as combined, combined.point([255] + [0] * 255) as mask:
                                        output.paste(solid, box, mask)
                output.save(buffer, format='PNG')
                return base64.b64encode(buffer.getvalue()).decode()


def image_stream(writer, png):
    with Image.open(io.BytesIO(base64.b64decode(png))) as image:
        rgb = image.convert('RGB')
        obj = DecodedStreamObject()
        obj.update(dictionary(Type=NameObject('/XObject'), Subtype=NameObject('/Image'),
            Width=NumberObject(rgb.width), Height=NumberObject(rgb.height),
            ColorSpace=NameObject('/DeviceRGB'), BitsPerComponent=NumberObject(8)))
        obj.set_data(rgb.tobytes())
        if 'A' in image.getbands():
            alpha = DecodedStreamObject()
            alpha.update(dictionary(Type=NameObject('/XObject'), Subtype=NameObject('/Image'),
                Width=NumberObject(rgb.width), Height=NumberObject(rgb.height),
                ColorSpace=NameObject('/DeviceGray'), BitsPerComponent=NumberObject(8)))
            alpha.set_data(image.getchannel('A').tobytes())
            obj[NameObject('/SMask')] = writer._add_object(alpha.flate_encode())
        return obj.flate_encode()


DISCARDED_TEXT_CONTROLS = str.maketrans('', '', '\u200b\ufeff\u00ad\u2060')


def sanitize_text(text):
    return text.translate(DISCARDED_TEXT_CONTROLS)


def existing_subset_tags(pages):
    tags, seen = set(), set()
    pending = list(pages)

    def resource_values(holder, key):
        if not isinstance(holder, DictionaryObject):
            return ()
        entries = holder.get(key, DictionaryObject()).get_object()
        return entries.values() if isinstance(entries, DictionaryObject) else ()

    def array_values(holder, key):
        entries = holder.get(key, ArrayObject()).get_object()
        return entries if isinstance(entries, ArrayObject) else ()

    while pending:
        holder = pending.pop().get_object()
        if not isinstance(holder, DictionaryObject) or id(holder) in seen:
            continue
        seen.add(id(holder))
        for key in ('/BaseFont', '/FontName'):
            name = str(holder.get(key, '')).lstrip('/')
            tag, sep, _ = name.partition('+')
            if sep and len(tag) == 6 and all('A' <= char <= 'Z' for char in tag):
                tags.add(tag)
        if '/FontDescriptor' in holder:
            pending.append(holder['/FontDescriptor'])
        pending.extend(array_values(holder, '/DescendantFonts'))
        resources = holder.get('/Resources', DictionaryObject()).get_object()
        for key in ('/Font', '/XObject', '/Pattern'):
            pending.extend(resource_values(resources, key))
        for state in resource_values(resources, '/ExtGState'):
            state = state.get_object()
            font = array_values(state, '/Font') if isinstance(state, DictionaryObject) else ()
            if font:
                pending.append(font[0])
        for annotation in array_values(holder, '/Annots'):
            for appearance in resource_values(annotation.get_object(), '/AP'):
                appearance = appearance.get_object()
                if isinstance(appearance, StreamObject):
                    pending.append(appearance)
                elif isinstance(appearance, DictionaryObject):
                    pending.extend(appearance.values())
    return tags


def reserve_subset_tag(data, used):
    value = int.from_bytes(hashlib.sha256(data).digest()[:8], 'big') % (26 ** 6)
    while True:
        number = value
        letters = []
        for _ in range(6):
            number, digit = divmod(number, 26)
            letters.append(chr(ord('A') + digit))
        tag = ''.join(reversed(letters))
        if tag not in used:
            used.add(tag)
            return tag
        value = (value + 1) % (26 ** 6)


class Font:
    def __init__(self, writer, path, texts, primary=True, used_tags=None):
        with TTFont(path, recalcTimestamp=False) as font:
            self._embed(writer, font, texts, primary, set() if used_tags is None else used_tags)

    def _embed(self, writer, font, texts, primary, used_tags):
        if 'fvar' in font or font['OS/2'].usWeightClass != 400:
            raise ValueError('static regular font required')
        cmap = font.getBestCmap()
        upm = font['head'].unitsPerEm
        chars = set(sanitize_text(''.join(texts)) + '0123456789[] ') - set('\r\n\t')
        self.fallbacks = {}
        # Format controls have their own CIDs and Unicode mappings but no visible ink or advance.
        controls = {char for char in chars if unicodedata.category(char) == 'Cf'}
        missing = {char for char in chars - controls if ord(char) not in cmap}
        if missing and primary:
            # Windows supplied fonts stay on the machine; only permitted document embedding is used.
            directory = Path(os.environ.get('WINDIR', 'C:/Windows')) / 'Fonts'
            for name in ('malgun.ttf', 'segoeui.ttf', 'simsunb.ttf', 'SimsunExtG.ttf', 'seguisym.ttf', 'arial.ttf'):
                candidate = directory / name
                if not candidate.exists():
                    continue
                with TTFont(candidate) as other:
                    if ('fvar' in other or 'glyf' not in other or 'OS/2' not in other or
                            other['OS/2'].usWeightClass != 400 or other['OS/2'].fsType & (0x0002 | 0x0200)):
                        continue
                    other_cmap = other.getBestCmap() or {}
                    supported = {char for char in missing if ord(char) in other_cmap}
                if not supported:
                    continue
                fallback = Font(writer, candidate, [''.join(sorted(supported))], primary=False, used_tags=used_tags)
                self.fallbacks.update({char: fallback for char in supported})
                missing -= supported
                if not missing:
                    break
        replacement = next((char for char in ('□', '?') if ord(char) in cmap), None)
        if missing and primary and replacement is None:
            raise ValueError('font has no replacement glyph')
        self.replacements = dict.fromkeys(missing, replacement) if primary else {}
        chars = (chars - self.fallbacks.keys() - missing)
        if self.replacements:
            chars.add(replacement)
        chars = sorted(chars)
        subsetted = not font['OS/2'].fsType & 0x0100
        if subsetted:
            options = subset.Options()
            options.name_IDs = ['*']  # Keep copyright, license and embedding notices in the document.
            options.name_legacy = True
            options.no_subset_tables += ['meta']  # Font-wide metadata has no glyph indices.
            options.drop_tables += ['MERG']  # Font editor metadata is not used by PDF renderers.
            subsetter = subset.Subsetter(options=options)
            subsetter.populate(unicodes=[ord(char) for char in chars])
            subsetter.subset(font)
            cmap = font.getBestCmap()
        postscript_name = (font['name'].getDebugName(6) or 'BabelSnapFallback').replace(' ', '-')
        with io.BytesIO() as font_bytes:
            font.save(font_bytes)
            data = font_bytes.getvalue()
        if subsetted:
            postscript_name = reserve_subset_tag(data, used_tags) + '+' + postscript_name
        font_name = NameObject('/' + postscript_name)
        font_file = stream(writer, data, compress=True)
        font_file.get_object()[NameObject('/Length1')] = NumberObject(len(data))
        if len(chars) > 65535:
            raise ValueError('too many distinct glyphs')
        self.cids = {char: cid for cid, char in enumerate(chars, 1)}
        self.widths = {}
        gids = bytearray((len(chars) + 1) * 2)
        widths = ArrayObject()
        mappings = []
        for char in chars:
            cp = ord(char)
            cid = self.cids[char]
            name = cmap[ord(' ')] if char in controls else cmap[cp]
            width = 0 if char in controls else font['hmtx'][name][0] * 1000 / upm
            self.widths[char] = width / 1000
            gids[cid * 2:cid * 2 + 2] = font.getGlyphID(name).to_bytes(2, 'big')
            widths.extend([NumberObject(cid), ArrayObject([FloatObject(width)])])
            mappings.append(f'<{cid:04x}> <{char.encode("utf-16-be").hex()}>')
        descriptor = writer._add_object(dictionary(Type=NameObject('/FontDescriptor'),
            FontName=font_name, Flags=NumberObject(4),
            FontBBox=ArrayObject([NumberObject(x) for x in (-1000, -1000, 3000, 3000)]),
            ItalicAngle=NumberObject(0), Ascent=NumberObject(1160), Descent=NumberObject(-288),
            CapHeight=NumberObject(733), StemV=NumberObject(80),
            FontFile2=font_file))
        descendant = writer._add_object(dictionary(Type=NameObject('/Font'),
            Subtype=NameObject('/CIDFontType2'), BaseFont=font_name,
            CIDSystemInfo=dictionary(Registry=TextStringObject('Adobe'),
                                     Ordering=TextStringObject('Identity'),
                                     Supplement=NumberObject(0)),
            FontDescriptor=descriptor, DW=NumberObject(1000), W=widths,
            CIDToGIDMap=stream(writer, bytes(gids), compress=True)))
        cm = '/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /BabelSnap def /CMapType 2 def\n1 begincodespacerange <0000> <FFFF> endcodespacerange\n'
        for offset in range(0, len(mappings), 100):
            batch = mappings[offset:offset + 100]
            cm += f'{len(batch)} beginbfchar\n' + '\n'.join(batch) + '\nendbfchar\n'
        cm += 'endcmap CMapName currentdict /CMap defineresource pop end end'
        self.ref = writer._add_object(dictionary(Type=NameObject('/Font'), Subtype=NameObject('/Type0'),
            BaseFont=font_name, Encoding=NameObject('/Identity-H'),
            DescendantFonts=ArrayObject([descendant]), ToUnicode=stream(writer, cm.encode('ascii'), compress=True)))
        self.widths.update({char: fallback.widths[char] for char, fallback in self.fallbacks.items()})

    def drawable_text(self, text):
        return ''.join(self.replacements.get(char, char) for char in sanitize_text(text))

    def wrap(self, text, size, width):
        lines = []
        for paragraph in self.drawable_text(text).replace('\r', '').replace('\t', ' ').split('\n'):
            line, used = '', 0
            for char in paragraph:
                advance = self.widths[char] * size
                if advance > width:
                    raise ValueError('layout too narrow')
                if used + advance > width:
                    # Keep Latin words together where possible; CJK can wrap between characters.
                    split = line.rfind(' ')
                    if split > 0:
                        lines.append(line[:split])
                        line = line[split + 1:]
                        used = sum(self.widths[c] * size for c in line)
                    else:
                        lines.append(line)
                        line, used = '', 0
                    if line and used + advance > width:
                        lines.append(line)
                        line, used = '', 0
                line += char
                used += advance
            lines.append(line)
        return lines


def text_commands(resources, font, text, x, y, size, angle=0):
    fonts = resources.setdefault(NameObject('/Font'), DictionaryObject()).get_object()
    chunks = []
    for char in font.drawable_text(text).replace('\r', '').replace('\n', '').replace('\t', ' '):
        selected = font.fallbacks.get(char, font)
        key = NameObject(f'/BabelSnap{selected.ref.idnum}')
        fonts[key] = selected.ref
        if not chunks or chunks[-1][0] != key:
            chunks.append((key, []))
        chunks[-1][1].append(f'{selected.cids[char]:04x}')
    a, b = math.cos(angle), math.sin(angle)
    command = f'0 Ts 0 Tc 0 Tw 100 Tz {a:.7f} {b:.7f} {-b:.7f} {a:.7f} {x:.5f} {y:.5f} Tm '
    return command + ' '.join(f'{key} {size:.5f} Tf <{"".join(encoded)}> Tj' for key, encoded in chunks)


def clipped_text(block, resources, writer, matrix, mode, context):
    # Decode the complete text object, including TJ and font switches, before replacing its clip.
    proxy = PageObject(writer)
    proxy[NameObject('/Resources')] = resources
    source = ContentStream(None, writer)
    source.operations = block
    proxy[NameObject('/Contents')] = source
    origins = []
    def visit(text, cm, tm, font_dict, size):
        if text.strip():
            origins.append(multiply(matrix, multiply(cm, tm))[4:6])
    value = ''.join(unicodedata.normalize('NFC', proxy.extract_text(visitor_text=visit)).split())
    candidates = [u for u in context['units'] if u['Id'] not in context['handled']]
    matches = []
    for start in range(len(candidates)):
        joined = ''
        for end in range(start, len(candidates)):
            joined += ''.join(candidates[end]['Text'].split())
            if joined == value:
                matches.append(candidates[start:end + 1])
                break
            if not value.startswith(joined):
                break
    if not matches:
        raise ValueError('cannot map clipped text to extracted content')
    origin = origins[0] if origins else matrix[4:6]
    units = min(matches, key=lambda group: sum((group[0]['Bounds'][i] - origin[i]) ** 2 for i in (0, 1)))
    a, b, c, d, tx, ty = matrix
    determinant = a*d - b*c
    scale = math.hypot(a, b)
    if abs(determinant) < 1e-10 or scale == 0:
        raise ValueError('singular text clipping matrix')
    def local(x, y):
        return ((d*(x-tx)-c*(y-ty))/determinant, (-b*(x-tx)+a*(y-ty))/determinant)
    content = 'BT '
    for unit in units:
        context['handled'].add(unit['Id'])
        text = context['replacements'][unit['Id']]
        if not text:
            continue
        l, bottom, r, top = unit['Bounds']
        angle = unit['Angle']
        vertical = abs(math.sin(angle)) > .7
        width, height = (top-bottom, r-l) if vertical else (r-l, top-bottom)
        size = max(10, min(18, height / 1.3))
        if len(context['font'].wrap(text, size, max(width, 20))) > 1:
            context['overflow'].append(text)
            text = f'[{len(context["overflow"])}]'
            size = min(10, max(6, height))
        quadrant = round(angle / (math.pi / 2)) % 4
        x, y = [(l, bottom+size*.25), (r-size*.25, bottom),
                (r, top-size*.25), (l+size*.25, top)][quadrant]
        x, y = local(x, y)
        content += f'{unit.get("RenderMode", mode)} Tr ' + text_commands(resources, context['font'], text, x, y, size/scale,
                                 angle-math.atan2(b, a)) + ' '
    # All glyphs stay in one BT/ET: PDF clipping uses their union, not successive intersections.
    content += 'ET'
    if not any(context['replacements'][unit['Id']] for unit in units):
        content += ' 0 0 m W n'
    rewritten = DecodedStreamObject()
    rewritten.set_data(content.encode('ascii'))
    return ContentStream(rewritten, writer).operations


def strip_text(holder, writer, inherited=None, ancestors=(), resource_replacements=None, path=(),
               context=None, matrix=None, mode=0):
    matrix = matrix or [1, 0, 0, 1, 0, 0]
    resources = DictionaryObject(holder.get('/Resources', inherited or DictionaryObject()).get_object())
    holder[NameObject('/Resources')] = resources
    font_entry = resources.pop('/Font', None)
    fonts = font_entry.get_object() if font_entry is not None else None
    if isinstance(fonts, DictionaryObject):
        resources[NameObject('/Font')] = DictionaryObject(fonts)
    source = holder.get_contents() if isinstance(holder, PageObject) else holder
    if source is None:
        return
    cs = ContentStream(source, writer)
    operations = []
    objects = DictionaryObject(resources.get('/XObject', DictionaryObject()).get_object())
    resources[NameObject('/XObject')] = objects
    inline_index = 0
    replaced_images = set()
    stack = []
    iterator = iter(cs.operations)
    for operands, op in iterator:
        if op == b'q':
            stack.append((matrix[:], mode))
        elif op == b'Q':
            if not stack:
                continue
            matrix, mode = stack.pop()
        elif op == b'cm':
            matrix = multiply(matrix, [float(v) for v in operands])
        elif op == b'Tr':
            mode = int(operands[0])
        elif op == b'BT':
            block = [(operands, op)]
            clipped = mode >= 4
            for args, operator in iterator:
                block.append((args, operator))
                if operator == b'Tr':
                    mode = int(args[0])
                    clipped |= mode >= 4
                if operator == b'ET':
                    break
            if clipped:
                operations.extend(clipped_text(block, resources, writer, matrix, mode, context))
                operations.append(([NumberObject(mode)], b'Tr'))
            else:
                operations.extend((args, operator) for args, operator in block
                                  if operator not in (b'Tj', b'TJ', b"'", b'"'))
            continue
        if op == b'INLINE IMAGE':
            image_key = path + (f'~{inline_index}~',)
            inline_index += 1
            replacement = (resource_replacements or {}).get(image_key)
            if replacement is not None:
                key = NameObject(f'/BabelSnapInline{len(objects)}')
                while key in objects:
                    key = NameObject(str(key) + '_')
                objects[key] = writer._add_object(image_stream(writer, replacement))
                operands, op = [key], b'Do'
        if op in (b'Tj', b'TJ', b"'", b'"'):
            # All source text is replaced, so there are no retained text advances to compensate.
            continue
        if op == b'Do':
            ref = objects.get(operands[0])
            if ref is None:
                continue
            obj = ref.get_object()
            replacement = (resource_replacements or {}).get(path + (str(operands[0]),))
            if obj.get('/Subtype') == '/Image' and replacement is not None:
                # Rebind this invocation, never mutate the shared indirect image object.
                replaced_images.add(operands[0])
                key = NameObject(f'/BabelSnapImage{len(objects)}')
                while key in objects:
                    key = NameObject(str(key) + '_')
                objects[key] = writer._add_object(image_stream(writer, replacement))
                operands = [key]
            elif obj.get('/Subtype') == '/Form':
                identity = id(obj)
                if identity in ancestors:
                    raise ValueError('recursive form')
                clone = obj.clone(writer, force_duplicate=True)
                strip_text(clone, writer, resources, ancestors + (identity,),
                           resource_replacements, path + (str(operands[0]),), context,
                           multiply(matrix, [float(v) for v in obj.get('/Matrix', [1, 0, 0, 1, 0, 0])]), mode)
                key = NameObject(f'/BabelSnapForm{len(objects)}')
                objects[key] = writer._add_object(clone)
                operands = [key]
        operations.append((operands, op))
    referenced = {args[0] for args, op in operations if op == b'Do'}
    for key in replaced_images - referenced:
        del objects[key]
    cs.operations = operations
    if isinstance(holder, PageObject):
        holder[NameObject('/Contents')] = cs
    else:
        # A decoded stream is required when rewriting formerly compressed Form objects.
        holder.set_data(cs.get_data())


class PageOverlay:
    def __init__(self):
        self.commands = []
        self.resources = DictionaryObject()

    def add(self, font, text, x, y, size, angle=0):
        if text:
            command = text_commands(self.resources, font, text, x, y, size, angle)
            self.commands.append(f'q BT 0 g 0 Tr {command} ET Q')

    def commit(self, page):
        if self.commands:
            overlay = PageObject.create_blank_page(width=float(page.mediabox.width), height=float(page.mediabox.height))
            overlay.mediabox = RectangleObject(page.mediabox)
            overlay.cropbox = RectangleObject(page.cropbox)
            overlay[NameObject('/Resources')] = self.resources
            content = DecodedStreamObject()
            content.set_data('\n'.join(self.commands).encode('ascii'))
            overlay[NameObject('/Contents')] = content
            page.merge_page(overlay)
        if '/Contents' in page:
            page.compress_content_streams()


def append_continuation(writer, font, texts):
    continuation = None
    overlay = PageOverlay()
    y = 0
    for index, text in enumerate(texts, 1):
        for line in font.wrap(f'[{index}] {text}', 12, 499):
            if y < 48:
                if continuation is not None:
                    overlay.commit(continuation)
                    overlay = PageOverlay()
                continuation = writer.add_blank_page(width=595, height=842)
                y = 790
            overlay.add(font, line, 48, y, 12)
            y -= 18
        y -= 12
    if continuation is not None:
        overlay.commit(continuation)


def page_obstacles(page):
    """Keep path edges separate: a table rectangle encloses usable space, not a solid obstacle."""
    obstacles = []
    for obj in page.get_objects():
        if obj.type in (raw.FPDF_PAGEOBJ_TEXT, raw.FPDF_PAGEOBJ_FORM):
            continue
        parent = [1, 0, 0, 1, 0, 0]
        container = obj.container
        while container is not None:
            parent = multiply(container.get_matrix().get(), parent)
            container = container.container
        def point(x, y, matrix=parent):
            a, b, c, d, e, f = matrix
            return (a*x+c*y+e, b*x+d*y+f)
        if obj.type != raw.FPDF_PAGEOBJ_PATH:
            l, b, r, t = obj.get_bounds()
            corners = [point(x, y) for x in (l, r) for y in (b, t)]
            obstacles.append([min(p[0] for p in corners), min(p[1] for p in corners),
                              max(p[0] for p in corners), max(p[1] for p in corners)])
            continue
        matrix = multiply(parent, obj.get_matrix().get())
        stroke = c_float()
        if not raw.FPDFPageObj_GetStrokeWidth(obj, stroke):
            raise ValueError('cannot read path stroke width')
        padding = max(.5, stroke.value * max(math.hypot(matrix[0], matrix[1]),
                                            math.hypot(matrix[2], matrix[3])) / 2)
        start = previous = None
        for index in range(raw.FPDFPath_CountSegments(obj)):
            segment = raw.FPDFPath_GetPathSegment(obj, index)
            x, y = c_float(), c_float()
            if not raw.FPDFPathSegment_GetPoint(segment, x, y):
                raise ValueError('cannot read path point')
            current = point(x.value, y.value, matrix)
            kind = raw.FPDFPathSegment_GetType(segment)
            if kind == raw.FPDF_SEGMENT_MOVETO:
                start = current
            elif previous is not None:
                # Curve control polygons conservatively reserve the curve's occupied region.
                obstacles.append([min(previous[0], current[0])-padding, min(previous[1], current[1])-padding,
                                  max(previous[0], current[0])+padding, max(previous[1], current[1])+padding])
            if raw.FPDFPathSegment_GetClose(segment) and start is not None:
                obstacles.append([min(start[0], current[0])-padding, min(start[1], current[1])-padding,
                                  max(start[0], current[0])+padding, max(start[1], current[1])+padding])
            previous = current
    return obstacles


def available_text_area(unit, cropbox, obstacles):
    # Work in the text's axes so vertical/rotated notes expand in their reading direction.
    angle = unit['Angle']
    a, b = math.cos(angle), math.sin(angle)
    def project(box):
        points = [(a*x+b*y, -b*x+a*y) for x in (box[0], box[2]) for y in (box[1], box[3])]
        return [min(p[0] for p in points), min(p[1] for p in points),
                max(p[0] for p in points), max(p[1] for p in points)]
    left, bottom, right, top = project(unit['Bounds'])
    bounds = project(cropbox)
    # Non-orthogonal text keeps its existing box; a projected page bounding box is not an inset.
    if abs(math.sin(angle * 2)) > .01:
        return left, bottom, right, top
    blockers = [project(box) for box in obstacles]
    edge = bounds[2] - 3
    for l, low, r, high in blockers:
        if low < top and high > bottom and l >= right - .5:
            edge = min(edge, l - 2)
    right = max(right, edge)
    floor = bounds[1] + 3
    for l, low, r, high in blockers:
        if l < right and r > left and high <= bottom + .5:
            floor = max(floor, high + 2)
    return left, min(bottom, floor), right, top


def refill(path, target, plan, font_path):
    replacements = {u['Id']: sanitize_text(u['Text']) for u in plan['Text']}
    image_replacements = {u['Id']: u['Png'] for u in plan['Images']}
    image_notes = {u['Id']: u.get('Continuation') or [] for u in plan['Images']}
    units = [dict(Id=u['Id'], Page=u.get('Page', int(u['Id'].split(':', 1)[0])),
                  Text=u.get('SourceText', u['Text']), Bounds=u['Bounds'],
                  Angle=u.get('Angle', 0.0), RenderMode=u.get('RenderMode', 0))
             for u in plan['Text']]
    reader = PdfReader(path, strict=True)
    if reader.is_encrypted:
        raise ValueError('encrypted PDF')
    writer = PdfWriter()
    all_text = list(replacements.values()) + [text for notes in image_notes.values() for text in notes]
    font = Font(writer, font_path, all_text, used_tags=existing_subset_tags(reader.pages)) if any(all_text) else None
    with pdfium.PdfDocument(str(path)) as document:
        obstacles = []
        for number in range(len(document)):
            with closing(document[number]) as geometry_page:
                obstacles.append(page_obstacles(geometry_page))
    for number, source in enumerate(reader.pages):
        page = writer.add_page(source)
        overflow = [text for key, notes in image_notes.items() if key.startswith(f'{number}:') for text in notes]
        if f'{number}:scan' in image_replacements:
            ref = writer._add_object(image_stream(writer, image_replacements[f'{number}:scan']))
            # Rasterized scan is already display-oriented; reset rotation and crop accordingly.
            rotation = page.rotation
            width, height = float(page.cropbox.width), float(page.cropbox.height)
            if rotation in (90, 270):
                width, height = height, width
            page[NameObject('/Rotate')] = NumberObject(0)
            page[NameObject('/MediaBox')] = ArrayObject([NumberObject(0), NumberObject(0), FloatObject(width), FloatObject(height)])
            page[NameObject('/CropBox')] = page['/MediaBox']
            page[NameObject('/Resources')] = dictionary(XObject=dictionary(Scan=ref))
            page[NameObject('/Contents')] = stream(writer, f'q {width} 0 0 {height} 0 0 cm /Scan Do Q'.encode())
            append_continuation(writer, font, overflow)
            print(json.dumps([number + 1, len(reader.pages)]), flush=True)
            continue
        resource_replacements = {}
        for index, (image_key, image) in enumerate(document_images(page, writer)):
            key = f'{number}:image:{index}'
            if key in image_replacements:
                replacement = preserve_image_frame(image.image, image_replacements[key])
                resource_replacements[image_key] = replacement
        page_units = [u for u in units if u['Page'] == number]
        context = dict(units=page_units,
                       handled=set(), replacements=replacements, font=font, overflow=overflow)
        strip_text(page, writer, resource_replacements=resource_replacements, context=context)
        overlay = PageOverlay()
        for unit in page_units:
            if unit['Id'] in context['handled']:
                continue
            text = replacements[unit['Id']]
            if not text:
                continue
            neighbors = [u['Bounds'] for u in context['units'] if u['Id'] != unit['Id']]
            l, bottom, r, top = available_text_area(unit, list(page.cropbox), obstacles[number] + neighbors)
            angle = unit['Angle']
            vertical = abs(math.sin(angle)) > .7
            box = unit['Bounds']
            source_height = box[2]-box[0] if vertical else box[3]-box[1]
            width, height = r-l, top-bottom
            size = max(10, min(18, source_height / 1.448))
            widest = max((font.widths[c] for c in font.drawable_text(text) if c not in '\r\n\t'), default=0) * size
            lines = font.wrap(text, size, width) if widest <= width else []
            if lines and len(lines) * size * 1.448 <= height + .01:
                a, b = math.cos(angle), math.sin(angle)
                y = top-size*1.16
                for line in lines:
                    overlay.add(font, line, a*l-b*y, b*l+a*y, size, angle)
                    y -= size*1.448
                # Later units must avoid the actual translated footprint as well as original text.
                used_right = l + max(sum(font.widths[c] for c in line) * size for line in lines)
                used_bottom = top-len(lines)*size*1.448
                corners = [(a*x-b*y, b*x+a*y) for x in (l, used_right) for y in (used_bottom, top)]
                obstacles[number].append([min(p[0] for p in corners), min(p[1] for p in corners),
                                          max(p[0] for p in corners), max(p[1] for p in corners)])
            else:
                overflow.append(text)
                marker = f'[{len(overflow)}]'
                overlay.add(font, marker, box[0], box[1], min(10, max(6, source_height)))
        overlay.commit(page)
        # Continuation pages are inserted immediately after their source page, in reading order.
        append_continuation(writer, font, overflow)
        print(json.dumps([number + 1, len(reader.pages)]), flush=True)
    with open(target, 'wb') as output:
        writer.write(output)
    if Path(target).stat().st_size > 192 * 1024 * 1024:
        Path(target).unlink()
        raise ValueError('output too large')


def main():
    root, operation, font_path = sys.argv[1:]
    root = Path(root)
    source = root / 'input.pdf'
    if not 0 < source.stat().st_size <= 64 * 1024 * 1024:
        raise ValueError('input too large')
    reader = PdfReader(source, strict=True)
    if reader.is_encrypted:
        raise ValueError('encrypted PDF')
    if operation == 'extract-pdf':
        write_extraction(source, root / 'result.json')
    elif operation == 'refill-pdf':
        plan = json.loads((root / 'plan.json').read_text(encoding='utf-8-sig'))
        refill(source, root / 'output.pdf', plan, font_path)
    else:
        raise ValueError('unknown operation')


if __name__ == '__main__':
    try:
        main()
    except ExtractionLimitError as error:
        print(json.dumps({'code': 'extraction_budget_exceeded', 'message': str(error)}), file=sys.stderr)
        sys.exit(3)
