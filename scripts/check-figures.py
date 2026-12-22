"""Offline fixture for lss-figures. Requires Pillow in addition to the search dependencies."""
import hashlib
import io
import json
from pathlib import Path
import random
import sqlite3
import subprocess
import sys
import tempfile
import warnings
import zipfile

from PIL import Image, ImageDraw

TOOL = Path(__file__).with_name("lss-figures").resolve()


def plate(seed):
    rng = random.Random(seed)
    im = Image.new("L", (800, 1000), 250)
    pen = ImageDraw.Draw(im)
    for _ in range(420):
        x, y = rng.randrange(780), rng.randrange(980)
        d = rng.randrange(5, 55)
        pen.ellipse((x, y, x+d, y+d), fill=rng.randrange(230), outline=10)
    return im


def png(im):
    b = io.BytesIO()
    im.save(b, "PNG")
    return b.getvalue()


def epub(path, rows):
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED) as book:
        book.writestr("mimetype", "application/epub+zip")
        book.writestr("META-INF/container.xml", '<container><rootfiles><rootfile full-path="book.opf"/></rootfiles></container>')
        items = "".join(f'<item media-type="image/{("jpeg" if n.endswith(".jpg") else Path(n).suffix[1:]) or "png"}" href="{n}"/>' for n, _ in rows)
        book.writestr("book.opf", f"<package><manifest>{items}</manifest></package>")
        for name, data in rows:
            book.writestr(name, data)


def iou(a, b):
    def area(r):
        return max(0, r[2]-r[0]) * max(0, r[3]-r[1])
    common = area([max(a[0], b[0]), max(a[1], b[1]), min(a[2], b[2]), min(a[3], b[3])])
    return common / (area(a)+area(b)-common)


def check(root):
    def run(*args, db="book.db", fail=False):
        p = subprocess.run([sys.executable, "-I", TOOL, "--db", db, *args], cwd=root,
                           capture_output=True, timeout=45, umask=0)
        if fail:
            assert p.returncode and not p.stdout and b"Traceback" not in p.stderr
            return
        assert not p.returncode and not p.stderr, p.stderr
        return json.loads(p.stdout)

    def find(image):
        image.save(root/"query.png")
        return run("find", "query.png")["hits"]

    pdf, book = root/"plates.pdf", root/"tales.epub"
    a, b, c, d = map(plate, range(4))
    a.save(pdf, "PDF", save_all=True, append_images=[b], quality=95)
    epub(book, [("p1.png", png(c)), ("img/leaf.png", png(d))])
    assert run("add", "scans", pdf)["indexed"] == 2
    assert run("add", "pictures", book)["indexed"] == 2
    assert not (root/"book.db").stat().st_mode & 0o077
    original = hashlib.sha256(book.read_bytes()).hexdigest()
    assert find(c)[0]["member"] == "p1.png"
    crop = (160, 250, 520, 630)
    for image, key, loc, sha in [(b, "page", 2, hashlib.sha256(pdf.read_bytes()).hexdigest()),
                                 (d, "member", "img/leaf.png", original)]:
        hit = find(image.crop(crop).resize((450, 475)))[0]
        assert hit[key] == loc and hit["sha256"] == sha
        assert iou(hit["box_1000"], [200, 250, 650, 630]) > 0.90
    assert not find(plate(43)) and not find(Image.new("L", (200, 200)))
    link = root/"alias"
    link.symlink_to(pdf)
    run("add", "scans", link, fail=True)
    (root/"alias-dir").symlink_to(root)
    run("add", "scans", "alias-dir/plates.pdf", fail=True)
    run("find", "alias-dir/query.png", fail=True)
    run("find", "query.png", db="alias-dir/book.db", fail=True)
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", UserWarning)
        for tail in [("bad.png", b"broken"), ("new.png", png(d)), ("big.jpg", bytes(17<<20)),
                     ("bad.gif", b"GIF89a"), ("../a.png", png(c)), ("fake.jpg", b"P5\n2 2\n255\n1234")]:
            epub(book, [("new.png", png(plate(43))), tail])
            run("add", "pictures", book, fail=True)
            assert find(c)[0]["sha256"] == original and not find(plate(43))
    epub(book, [("new", png(plate(43)))])
    assert run("add", "pictures", book)["indexed"] == 1
    assert not find(c) and find(plate(43))[0]["member"] == "new"
    assert find(b)[0]["page"] == 2
    invalid = root/"other"
    invalid.write_bytes(b"other data")
    invalid.chmod(0o600)
    run("add", "scans", pdf, db=invalid, fail=True)
    assert invalid.read_bytes() == b"other data"
    with sqlite3.connect(root/"book.db") as db:
        db.execute("CREATE TRIGGER stray AFTER DELETE ON images BEGIN DELETE FROM images; END")
        before = db.execute("SELECT book,sha,locator FROM images").fetchall()
    run("add", "scans", pdf, fail=True)
    assert db.execute("SELECT book,sha,locator FROM images").fetchall() == before
    db.close()
    (root/"book.db").chmod(0o644)
    run("find", "query.png", fail=True)
    print("Full image, two resized crops, overlap, distractors, rollback and permissions passed.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp))
