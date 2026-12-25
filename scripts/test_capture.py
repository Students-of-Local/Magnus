"""Offline export checks. Run with python3 -I scripts/test_capture.py."""
import csv
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
from unittest.mock import patch
import tempfile

from PIL import Image, ImageDraw, ImageFont

SCRIPT = Path(__file__).resolve().parents[1] / "crates/lss-cli/src/local/capture.py"


def capture(source, dest, *args, fails=False, embedded=False, env=None):
    entry = ["-c", SCRIPT.read_text()] if embedded else [SCRIPT]
    result = subprocess.run([sys.executable, "-I", *entry, source, dest, *args],
                            env=env, capture_output=True, timeout=60)
    assert not result.stderr and len(result.stdout) <= 512, result
    data = json.loads(result.stdout)
    if fails:
        assert result.returncode and data["error"] and str(source) not in data["error"], data
    else:
        assert result.returncode == 0, data
    return data


def scan(word):
    page = Image.new("RGB", (1000, 400), "white")
    ImageDraw.Draw(page).text((150, 100), word, font=ImageFont.load_default(size=96), fill="black")
    return page


def test_reading_copy(root):
    path = root / "layout.tsv"
    rows = [(1, 1, 1, "low-"), (1, 1, 2, "income"), (1, 1, 2, "scholar\u00ad"),
            (1, 1, 3, "ships"), (1, 1, 4, "available"), (1, 2, 1, "Second-"),
            (2, 2, 2, "column"), (2, 2, 2, "=test"), (2, 2, 2, "well-"), (2, 2, 2, "known"),
            (2, 2, 2, "same\u00ad"), (2, 2, 2, "line")]
    path.write_text("".join(f"5\t1\t{b}\t{p}\t{n}\t1\t0\t0\t1\t1\t90\t{w}\n"
                            for b, p, n, w in rows), encoding="utf8")
    assert runpy.run_path(str(SCRIPT))["write_words"](path) == (
        "low-income scholarships available\n\nSecond-\n\ncolumn =test well- known same\u00ad line")


def test_quoted_word(root):
    path = root / "words.tsv"
    path.write_text('1\t'*11 + '"=1+1"\n' + '2\t'*11 + '=1+1\n')
    runpy.run_path(str(SCRIPT))["write_words"](path)
    with path.open(newline="") as f:
        quoted, formula = csv.reader(f, delimiter="\t")
    assert quoted[-1] == '"=1+1"' and formula[-1] == "'=1+1"


def check_rollback(root):
    publish = runpy.run_path(str(SCRIPT))["publish"]
    work, output = root / "staged", root / "published"
    work.mkdir()
    (work / "page.png").write_bytes(b"pixels")
    link = os.link

    def interrupt(*args):
        link(*args)
        raise TimeoutError

    with patch("os.link", interrupt):
        try:
            publish(work, output)
        except TimeoutError:
            pass
    assert not output.exists()
    publish(work, output)
    assert (output / "page.png").read_bytes() == b"pixels"


def check(root):
    src, out = root / "scan.pdf", root / "book"
    scan("ORANGE").save(src, save_all=True, append_images=[scan("PLANET"), scan("")])
    original = src.read_bytes()
    capture(src, out, "--page", "3", "--pages", "2", fails=True)
    assert list(root.iterdir()) == [src] and src.read_bytes() == original
    result = capture(src, out, "--pages", "3", "--ocr", embedded=True)
    assert result["empty_ocr_pages"] == [3] and result["pages"] == 3
    words = subprocess.check_output(["pdftotext", out / "searchable.pdf", "-"]).split(b"\f")
    assert len(words) == 4 and b"ORANGE" in words[0] and b"PLANET" in words[1] and not words[2].strip()
    proof = json.loads((out / "provenance.json").read_text())
    assert proof["source_sha256"] == hashlib.sha256(original).hexdigest()
    assert [p["page"] for p in proof["pages"]] == [1, 2, 3]
    with (out / "page-1.tsv").open(newline="") as f:
        word = next(r for r in csv.DictReader(f, delimiter="\t") if r["text"] == "ORANGE")
    assert 420 < int(word["left"]) < 520 and 300 <= int(word["top"]) < 420
    assert b"PLANET" in (out / "transcript.txt").read_bytes()
    assert (out / "reading.txt").read_text().split("\f")[1].strip() == "PLANET"
    capture(src, out, fails=True)
    artifacts = {p.name for p in out.iterdir()} - {"provenance.json"}
    assert set(proof["outputs"]) == artifacts and len(artifacts) == result["files"]
    assert all(hashlib.sha256((out / f).read_bytes()).hexdigest() == h for f, h in proof["outputs"].items())
    assert src.read_bytes() == original
    retry = root / "retry"
    capture(src, retry, fails=True, env={**os.environ, "PATH": str(root)})
    assert not retry.exists()
    capture(src, retry, "--page", "3")
    assert (retry / "page-3.png").exists()
    raster, crop = root / "grid.png", root / "crop"
    grid = scan("")
    draw = ImageDraw.Draw(grid)
    draw.rectangle((100, 50, 900, 350), outline="black", width=5)
    draw.line((500, 50, 500, 350), fill="black", width=5)
    grid.save(raster)
    capture(raster, crop, "--box", "101", "125", "600", "501")
    with Image.open(crop / "page-1.png") as region:
        assert region.tobytes() == grid.crop((101, 50, 600, 201)).tobytes()
    table = root / "table"
    summary = capture(raster, table, "--table")
    assert summary["cells"] == 2 and summary["empty_table_ocr"]
    assert json.loads((table / "provenance.json").read_text())["empty_table_ocr"]
    rows = json.loads((table / "cells.json").read_text())
    assert [r["cell_in_row"] for r in rows] == [1, 2]
    cells = runpy.run_path(str(SCRIPT))["cells"]
    cells.__globals__["run"] = lambda *args, **kw: b" \t=1+1"
    cells(grid, root, "eng")
    with (root / "cells.csv").open() as f:
        assert list(csv.reader(f))[1][-1] == "'=1+1"
    draw.text((160, 130), "HELLO", font=ImageFont.load_default(size=64), fill="black")
    grid.save(raster)
    assert not capture(raster, root / "filled", "--table")["empty_table_ocr"]
    bad = root / "bad"
    for mode in ("--ocr", "--table"):
        capture(raster, bad, mode, "--lang", "eng+missing_lang", fails=True)
        assert not bad.exists()
    assert "1 to 24" in capture(src, bad, "--pages", "25", fails=True)["error"]
    assert "one page" in capture(src, bad, "--table", "--pages", "2", fails=True)["error"]
    for args in (["--page", "0"], ["--pages", "3,1"],
                 ["--lang", "../"], ["--box", "0", "2", "0", "1"], ["--page", "2"]):
        capture(raster, bad, *args, fails=True)
        assert not bad.exists()
    raster.write_bytes(b"broken")
    capture(raster, bad, fails=True)
    gray = Image.new("I;16", (2, 1))
    gray.putpixel((0, 0), 1000)
    gray.putpixel((1, 0), 60000)
    gray.save(raster)
    with raster.open("ab") as f:
        f.truncate(128 * 1024 * 1024)
    capture(raster, root / "gray")
    with Image.open(root / "gray" / "page-1.png") as page:
        assert page.convert("L").getextrema() == (4, 233)
    with raster.open("ab") as f:
        f.write(b"x")
    assert "128 MiB" in capture(raster, bad, fails=True)["error"]
    assert not bad.exists()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp))
        check_rollback(Path(tmp))
        test_quoted_word(Path(tmp))
        test_reading_copy(Path(tmp))
    print("Capture passed on synthetic pages, crops, ruled cells, invalid inputs and retry.")
