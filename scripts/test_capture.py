"""Offline export checks. Run with python3 -I scripts/test_capture.py."""
import csv
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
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
    assert b"ORANGE" in (out / "page-1.tsv").read_bytes()
    assert b"PLANET" in (out / "transcript.txt").read_bytes()
    capture(src, out, fails=True)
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
    assert capture(raster, table, "--table")["cells"] == 2
    rows = json.loads((table / "cells.json").read_text())
    assert [r["cell_in_row"] for r in rows] == [1, 2]
    cells = runpy.run_path(str(SCRIPT))["cells"]
    cells.__globals__["run"] = lambda *args, **kw: b" \t=1+1"
    cells(grid, root, "eng")
    with (root / "cells.csv").open() as f:
        assert list(csv.reader(f))[1][-1] == "'=1+1"
    bad = root / "bad"
    for args in (["--page", "0"], ["--pages", "25"], ["--pages", "3,1"], ["--table", "--pages", "2"],
                 ["--lang", "../"], ["--box", "0", "2", "0", "1"], ["--page", "2"]):
        capture(raster, bad, *args, fails=True)
        assert not bad.exists()
    raster.write_bytes(b"broken")
    capture(raster, bad, fails=True)
    with raster.open("wb") as f:
        f.truncate(128 * 1024 * 1024 + 1)
    capture(raster, bad, fails=True)
    assert not bad.exists()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp))
    print("Capture passed on synthetic pages, crops, ruled cells, invalid inputs and retry.")
