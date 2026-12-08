import base64
import importlib.util
import io
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import patch

from PIL import Image
from pypdf import PdfReader, PdfWriter
from pypdf.generic import ArrayObject, NameObject, NullObject, NumberObject

ENGINE, FONT = map(Path, sys.argv[1:3])
module = importlib.util.spec_from_file_location('pdf_engine', ENGINE)
pdf = importlib.util.module_from_spec(module)
module.loader.exec_module(pdf)


def make_source(path, with_image=False, malformed=False, height=220):
    writer = PdfWriter()
    page = writer.add_blank_page(width=500, height=height)
    name = NameObject
    commands = 'BT /F1 16 Tf 40 160 Td (Hello) Tj ET'
    fonts = pdf.dictionary(F1=pdf.dictionary(Type=name('/Font'), Subtype=name('/Type1'),
                                               BaseFont=name('/Helvetica')))
    resources = pdf.dictionary(Font=fonts)
    if with_image:
        with Image.new('RGB', (2, 2), (255, 0, 0)) as image, io.BytesIO() as png:
            image.save(png, format='PNG')
            picture = writer._add_object(pdf.image_stream(writer, base64.b64encode(png.getvalue())))
        form_resources = writer._add_object(pdf.dictionary(XObject=writer._add_object(pdf.dictionary(Im=picture))))
        form = pdf.stream(writer, b'q 9 0 0 6 1 2 cm /Im Do Q')
        form.get_object().update(pdf.dictionary(Type=name('/XObject'), Subtype=name('/Form'),
            BBox=ArrayObject([NumberObject(n) for n in (0, 0, 10, 10)]), Resources=form_resources))
        resources[name('/XObject')] = writer._add_object(pdf.dictionary(Fm=form))
        commands += '\nq 2 0 0 3 50 40 cm /Fm Do Q'
    if malformed:
        commands = 'Q /Unknown Do\n' + commands
    page[name('/Resources')] = writer._add_object(resources)
    page[name('/Contents')] = pdf.stream(writer, commands.encode('ascii'))
    with path.open('wb') as file:
        writer.write(file)


class PdfEngineRegression(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.cwd())
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)

    def test_indirect_resources_and_unknown_xobjects(self):
        source = self.root / 'input.pdf'
        make_source(source, with_image=True, malformed=True)
        reader = PdfReader(source, strict=True)
        self.assertEqual({('/Fm', '/Im'): [[18, 0, 0, 18, 52, 46]]},
                         pdf.image_placements(reader.pages[0], reader))
        self.assertEqual([('/Fm', '/Im')], [key for key, _ in pdf.document_images(reader.pages[0], reader)])
        output = self.root / 'output.pdf'
        pdf.refill(source, output, {'Text': [], 'Images': []}, FONT)
        updated = PdfReader(output, strict=True).pages[0]
        self.assertNotIn('/Unknown', str(updated.get_contents().operations))
        self.assertEqual(1, len(pdf.image_placements(updated, updated.pdf)))

    def test_refill_treats_null_page_fonts_as_absent(self):
        source = self.root / 'input.pdf'
        writer = PdfWriter()
        page = writer.add_blank_page(width=300, height=200)
        form = pdf.stream(writer, b'BT /F1 16 Tf 40 100 Td (Hello) Tj ET')
        fonts = pdf.dictionary(F1=pdf.dictionary(Type=NameObject('/Font'), Subtype=NameObject('/Type1'),
                                                  BaseFont=NameObject('/Helvetica')))
        form.get_object().update(pdf.dictionary(Type=NameObject('/XObject'), Subtype=NameObject('/Form'),
            BBox=ArrayObject([NumberObject(n) for n in (0, 0, 300, 200)]), Resources=pdf.dictionary(Font=fonts)))
        page[NameObject('/Resources')] = pdf.dictionary(Font=NullObject(), XObject=pdf.dictionary(Fm=form))
        page[NameObject('/Contents')] = pdf.stream(writer, b'/Fm Do')
        with source.open('wb') as file:
            writer.write(file)
        self.assertIn('Hello', PdfReader(source, strict=True).pages[0].extract_text())

        output = self.root / 'output.pdf'
        unit = {'Id': '0:0', 'Text': 'Bonjour', 'SourceText': 'Hello', 'Bounds': [40, 98, 125, 118]}
        pdf.refill(source, output, {'Text': [unit], 'Images': []}, FONT)
        updated = PdfReader(output, strict=True).pages[0]
        self.assertEqual('Bonjour', updated.extract_text().strip())

    def test_korean_controls_replacement_and_compressed_font(self):
        source = self.root / 'input.pdf'
        make_source(source)
        output = self.root / 'output.pdf'
        translated = '한국어\u200b 번역\u00ad\ufeff\u200c\u200d \U0010fffd'
        unit = {'Id': '0:0', 'Text': translated, 'SourceText': 'Hello', 'Bounds': [40, 158, 125, 178]}
        pdf.refill(source, output, {'Text': [unit], 'Images': []}, FONT)
        self.assertLess(output.stat().st_size, 1_000_000)
        page = PdfReader(output, strict=True).pages[0]
        rendered = page.extract_text().strip()
        self.assertRegex(rendered, '^한국어 번역\u200c\u200d [□?]$')
        self.assertEqual('a\u200cb', pdf.sanitize_text('a\u200b\u2060\u200c\ufeff\u00adb'))
        for key, ref in page['/Resources']['/Font'].items():
            if not key.startswith('/BabelSnap'):
                continue
            font = ref.get_object()
            descendant = font['/DescendantFonts'][0].get_object()
            descriptor = descendant['/FontDescriptor']
            self.assertRegex(str(font['/BaseFont']), r'^/[A-Z]{6}\+.+$')
            self.assertEqual(font['/BaseFont'], descendant['/BaseFont'])
            self.assertEqual(font['/BaseFont'], descriptor['/FontName'])
            embedded = descriptor['/FontFile2']
            for stream in (embedded, descendant['/CIDToGIDMap'], font['/ToUnicode']):
                self.assertEqual('/FlateDecode', stream['/Filter'])
            self.assertEqual(embedded['/Length1'], len(embedded.get_data()))
        self.assertEqual('/FlateDecode', page['/Contents']['/Filter'])

    def test_subset_tags_are_deterministic_and_avoid_existing_page_fonts(self):
        first_writer = PdfWriter()
        first = pdf.Font(first_writer, FONT, ['same glyphs'])
        first_name = first.ref.get_object()['/BaseFont']
        second = pdf.Font(PdfWriter(), FONT, ['same glyphs'])
        self.assertEqual(first_name, second.ref.get_object()['/BaseFont'])

        source = first_writer.add_blank_page(100, 100)
        appearance = pdf.stream(first_writer, b'')
        appearance.get_object()[NameObject('/Resources')] = pdf.dictionary(Font=pdf.dictionary(F1=first.ref))
        source[NameObject('/Annots')] = ArrayObject([pdf.dictionary(AP=pdf.dictionary(N=appearance))])
        used = pdf.existing_subset_tags([source])
        third = pdf.Font(PdfWriter(), FONT, ['same glyphs'], used_tags=used)
        self.assertNotEqual(first_name, third.ref.get_object()['/BaseFont'])
        self.assertEqual(2, len(used))

    def test_merges_each_populated_page_once(self):
        source = self.root / 'input.pdf'
        make_source(source)
        output = self.root / 'output.pdf'
        notes = [f'Note {i:02} ' + 'long words ' * 9 for i in range(32)]
        units = [
            {'Id': '0:0', 'Text': 'First', 'Bounds': [40, 158, 125, 178]},
            {'Id': '0:1', 'Text': 'Second', 'Bounds': [40, 123, 125, 143]},
        ]
        merge = pdf.PageObject.merge_page
        merged = set()

        def track(page, overlay):
            self.assertNotIn(id(page), merged)
            if '/Contents' in page:
                self.assertNotIn('/Filter', page['/Contents'])
            merged.add(id(page))
            return merge(page, overlay)

        with patch.object(pdf.PageObject, 'merge_page', track):
            pdf.refill(source, output, {'Text': units, 'Images': [{'Id': '0:notes', 'Png': None,
                        'Continuation': notes}]}, FONT)
        result = PdfReader(output, strict=True)
        self.assertGreaterEqual(len(result.pages), 3)
        self.assertEqual(len(result.pages), len(merged))
        self.assertIn('Note 31', result.pages[-1].extract_text())

    def test_frame_restoration_compares_alpha_and_each_color_channel(self):
        with Image.new('RGBA', (6, 6), (10, 10, 10, 255)) as source, \
             Image.new('RGBA', (6, 6), (40, 70, 90, 255)) as translated, io.BytesIO() as png:
            source.paste((255, 255, 255, 255), (1, 1, 5, 5))
            source.putpixel((0, 2), (10, 10, 10, 254))
            source.putpixel((0, 3), (10, 10, 11, 255))
            translated.save(png, format='PNG')
            result = pdf.preserve_image_frame(source, base64.b64encode(png.getvalue()))
            with io.BytesIO(base64.b64decode(result)) as data, Image.open(data) as output:
                self.assertEqual(source.getpixel((0, 0)), output.getpixel((0, 0)))
                for point in [(0, 2), (0, 3), (2, 2)]:
                    self.assertEqual(translated.getpixel(point), output.getpixel(point))


def benchmark(folder):
    source, output = folder / 'benchmark-input.pdf', folder / 'benchmark-output.pdf'
    make_source(source, height=2800)
    units = [{'Id': f'0:{i}', 'Text': f'译文 {i:03} Latin text', 'Bounds': [40, 2700 - i*24, 200, 2719 - i*24]}
             for i in range(110)]
    started = time.perf_counter()
    pdf.refill(source, output, {'Text': units, 'Images': []}, FONT)
    elapsed = time.perf_counter() - started
    exported = PdfReader(output, strict=True).pages[0].extract_text()
    assert '译文 000 Latin text' in exported and '译文 109 Latin text' in exported
    print(f'{output.stat().st_size} bytes in {elapsed:.3f} seconds')


if __name__ == '__main__':
    if len(sys.argv) == 4:
        benchmark(Path(sys.argv[3]))
    else:
        unittest.main(argv=sys.argv[:1], verbosity=2)
