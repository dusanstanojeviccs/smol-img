"""Regression tests for the compiled, single-file WebAssembly site.

Run after scripts/build_demo.py with Pillow, Playwright and Chrome/Chromium installed.
Set SMOL_DEMO_URL to test the deployed page instead of docs/index.html.
"""

import os
import random
import shutil
import unittest
from io import BytesIO
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile

from PIL import Image, ImageDraw, ImageOps
from playwright.sync_api import sync_playwright

DEMO = Path(__file__).resolve().parents[1] / "docs" / "index.html"


def jpeg(orientation=None):
    """High-entropy 4:4:4 JPEG with a sharp red/cyan pattern, as in issue #2."""
    noise = random.Random(42).randbytes(640 * 400 * 3)
    image = Image.frombytes("RGB", (640, 400), noise)
    draw = ImageDraw.Draw(image)
    draw.rectangle((0, 0, 320, 160), fill="#ff1833")
    for x in range(0, 320, 4):
        draw.line((x, 0, x, 160), fill="#00ccff")
    exif = image.getexif()
    if orientation:
        exif[274] = orientation
    buf = BytesIO()
    image.save(buf, "JPEG", quality=100, subsampling=0, exif=exif if orientation else b"")
    return buf.getvalue()


def png(color):
    buf = BytesIO()
    Image.new("RGB", (64, 64), color).save(buf, "PNG", compress_level=0)
    return buf.getvalue()


class DemoTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        pw = sync_playwright().start()
        cls.addClassCleanup(pw.stop)
        chrome = shutil.which("google-chrome") or shutil.which("chromium")
        cls.browser = pw.chromium.launch(executable_path=chrome)
        cls.addClassCleanup(cls.browser.close)

    def setUp(self):
        self.page = self.browser.new_page()
        self.addCleanup(self.page.close)
        self.page.goto(os.environ.get("SMOL_DEMO_URL", DEMO.as_uri()))
        self.page.wait_for_function("state.wasmReady")

    def upload(self, files, count):
        self.page.set_input_files("#fileInput", files)
        self.page.wait_for_function(
            "n => state.items.length === n && state.items.every(i => i.status !== 'processing')",
            arg=count,
            timeout=120_000,
        )
        self.assertEqual(self.page.locator("#queue .err").all_text_contents(), [])

    def test_jpeg_quality_in_worker(self):
        self.upload([dict(name="synthetic.jpg", mimeType="image/jpeg", buffer=jpeg())], 1)
        # The UI uses Balanced. Exercise the other settings on the same live worker.
        for options in ({"preset": "lossless"}, {"min_ssim2": 99.9, "max_butteraugli": 0.01}):
            with self.subTest(options=options):
                result, identical = self.page.evaluate(
                    """async opts => {
                        const src = state.items[0].origBytes;
                        const {result, bytes} = await callWorker({type:'minify', bytes:src.buffer, opts});
                        const dst = new Uint8Array(bytes);
                        return [result, src.length === dst.length && src.every((b, i) => b === dst[i])];
                    }""",
                    options,
                )
                self.assertTrue(result["kept_original"])
                self.assertTrue(identical)
                self.assertEqual(result["score"]["ssimulacra2"], 100)
                self.assertEqual(result["score"]["butteraugli_pnorm3"], 0)

    def test_orientation_in_download_and_comparison(self):
        source = jpeg(6)
        self.upload([dict(name="oriented.jpg", mimeType="image/jpeg", buffer=source)], 1)
        with self.page.expect_download() as downloaded:
            self.page.locator("#queue .dl-btn").click()
        path = downloaded.value.path()
        self.assertLess(path.stat().st_size, len(source))
        with Image.open(path) as image:
            displayed = ImageOps.exif_transpose(image)
            self.assertEqual(displayed.size, (400, 640))
            # The cyan line and red area now lie in the top right, running horizontally.
            self.assertGreater(displayed.getpixel((320, 100))[2], 180)
            self.assertGreater(displayed.getpixel((320, 102))[0], 180)
        result = self.page.evaluate("state.items[0].result")
        self.assertEqual((result["width"], result["height"]), (400, 640))
        self.assertGreaterEqual(result["score"]["ssimulacra2"], 82)
        self.assertLessEqual(result["score"]["butteraugli_pnorm3"], 1.55)
        self.assertLessEqual(result["score"]["butteraugli_max"], 5)
        self.page.locator("[data-inspect]").click()
        self.page.locator("#heatmapToggle").click()
        self.page.wait_for_function("state.activeItem.heatmapUrl !== null", timeout=60_000)
        size = self.page.evaluate("""async () => {
            const img = document.getElementById('imgAfter');
            await img.decode();
            return [img.naturalWidth, img.naturalHeight];
        }""")
        self.assertEqual(size, [400, 640])

    def test_download_all_keeps_paths_duplicates_and_unicode(self):
        name = "α" * 15 + "x.png"
        nested = BytesIO()
        with ZipFile(nested, "w", ZIP_DEFLATED) as archive:
            archive.writestr("a/same.png", png("red"))
            archive.writestr("b/same.png", png("blue"))
        files = [
            dict(name=filename, mimeType="image/png", buffer=png(color))
            for filename, color in [
                ("same.png", "red"), ("same.png", "blue"), ("2_same.png", "lime"), (name, "red")
            ]
        ]
        files.append(dict(name="nested.zip", mimeType="application/zip", buffer=nested.getvalue()))
        self.upload(files, 6)
        self.assertIn(name, self.page.locator(".file-name").all_text_contents())
        with self.page.expect_download() as downloaded:
            self.page.locator("#downloadAllBtn").click()
        with ZipFile(downloaded.value.path()) as archive:
            self.assertCountEqual(
                archive.namelist(),
                ["a/same.png", "b/same.png", "same.png", "2_same.png", "3_same.png", name],
            )

            def pixel(filename):
                with Image.open(BytesIO(archive.read(filename))) as image:
                    return image.convert("RGB").getpixel((0, 0))

            self.assertEqual(pixel("a/same.png"), (255, 0, 0))
            self.assertEqual(pixel("b/same.png"), (0, 0, 255))
            self.assertEqual(pixel("2_same.png"), (0, 255, 0))
            self.assertCountEqual([pixel("same.png"), pixel("3_same.png")], [(255, 0, 0), (0, 0, 255)])


if __name__ == "__main__":
    unittest.main(verbosity=2)
