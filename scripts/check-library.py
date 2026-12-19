"""Offline tests. Run with python3 -B scripts/check-library.py."""

import hashlib
import io
import json
import runpy
import sqlite3
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

import build_catalog as cat

cli = runpy.run_path(str(Path(__file__).with_name("lss-library")))


def rdf(n=1, rights=cat.RIGHTS, kind="Text"):
    return f"""<rdf:RDF xmlns:rdf="{cat.NS["rdf"]}" xmlns:d="{cat.NS["dc"]}" xmlns:p="{cat.NS["pg"]}">
    <p:ebook rdf:about="ebooks/{n}"><d:title>Maps &amp; voyages</d:title><d:rights>{rights}</d:rights>
    <d:type><rdf:Description><rdf:value>{kind}</rdf:value></rdf:Description></d:type>
    <d:creator><p:agent><p:name>Waters, José</p:name></p:agent></d:creator>
    <d:language><rdf:Description><rdf:value>en</rdf:value></rdf:Description></d:language>
    </p:ebook></rdf:RDF>""".encode()


class Library(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.db = Path(tmp.name) / "a b.db"
        self.archive = Path(tmp.name) / "in.zip"

    def load(self, entries, truncate=False):
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w") as t:
            for n, raw in entries:
                info = tarfile.TarInfo(f"cache/epub/{n}/pg{n}.rdf")
                info.size = len(raw)
                t.addfile(info, io.BytesIO(raw))
            size = t.offset
        with zipfile.ZipFile(self.archive, "w") as z:
            z.writestr("rdf-files.tar", buf.getvalue()[: size if truncate else None])
        return cat.build(self.archive, self.db, "2026-01-02")

    def test_lookup(self):
        def find(q, **kw):
            return cli["search"](q, 1, path=self.db, **kw)

        with self.assertRaises(sqlite3.Error):
            find("maps")
        self.assertFalse(self.db.exists())
        with patch.object(cat, "MIN_BOOKS", 1):
            count, digest = self.load(
                [(1, rdf()), (2, rdf(2)), (3, rdf(3, "unknown")), (4, rdf(4, kind="Sound"))]
            )
        self.assertEqual((count, len(digest)), (2, 64))
        self.assertEqual(digest, hashlib.sha256(self.archive.read_bytes()).hexdigest())
        with sqlite3.connect(self.db) as c:
            self.assertEqual(c.execute("select sha256 from catalog").fetchone(), (digest,))
        c.close()
        data = find("maps", author="Waters Jose\u0301", language="en")
        self.assertEqual((data["snapshot"], data["catalog_count"], len(data["hits"])), ("2026-01-02", 2, 1))
        self.assertEqual(find("id:2")["hits"][0]["url"], "https://www.gutenberg.org/ebooks/2")
        self.assertFalse(find("maps", author="Smith")["hits"])
        self.assertFalse(find("maps", language="fr")["hits"])
        self.assertFalse(find('maps" OR nonexistent')["hits"])
        with self.assertRaises(ValueError):
            find("id:2x")
        data["hits"] = [{"title": '🙂"' * 400}] * 20
        encoded = cli["bounded"](data)
        self.assertLessEqual(len(encoded.encode()) + 1, 16384)
        parsed = json.loads(encoded)
        self.assertIn("BEGIN UNTRUSTED", parsed["begin"])
        self.assertIn("END UNTRUSTED", parsed["end"])
        self.assertTrue(0 < parsed["omitted"] < 20)

    def test_reject_conflicting_identity_even_on_excluded_work(self):
        self.db.write_bytes(b"old")
        with patch.object(cat, "MIN_BOOKS", 1), self.assertRaises(ValueError):
            self.load([(1, rdf()), (2, rdf(1, rights="Restricted"))])
        self.assertEqual(self.db.read_bytes(), b"old")

    def test_reject_type_attribute(self):
        self.assertIsNone(
            cat.record(rdf().replace(b"<rdf:Description>", b'<rdf:Description rdf:value="Sound">', 1))
        )

    def test_exact_limits(self):
        entries = [(1, rdf())]
        with patch.object(cat, "MIN_BOOKS", 1):
            self.load(entries)
            with patch.multiple(
                cat, MAX_MEMBERS=1, MAX_RDF=len(rdf()), MAX_TAR=10240, MAX_ARCHIVE=self.archive.stat().st_size
            ):
                self.assertEqual(self.load(entries)[0], 1)

    def test_unambiguous_literals(self):
        sibling = b'<rdf:Description rdf:about="ebooks/1"><d:rights>Restricted</d:rights></rdf:Description>'
        for raw in [
            rdf().replace(b"</rdf:RDF>", sibling + b"</rdf:RDF>"),
            rdf().replace(b"</d:rights>", b"<b>Except this edition</b></d:rights>"),
            rdf().replace(b"<d:rights>", b'<d:rights rdf:parseType="Literal">'),
            rdf().replace(b"</d:type>", b'</d:type><d:type rdf:resource="Sound"/>'),
            rdf().replace(b"<d:title>", b'<d:title d:rights="restricted">'),
            rdf().replace(b"Text", b"Text<b>and sound</b>"),
        ]:
            self.assertIsNone(cat.record(raw))

    def test_reject_and_retain(self):
        old = b"previous"
        self.db.write_bytes(old)
        good = [(1, rdf())]
        for entries, cut, limits in [
            ([], False, {}),
            (good, False, {}),
            ([(1, rdf(rights="unknown"))], False, {"MIN_BOOKS": 1}),
            (good * 2, False, {"MIN_BOOKS": 1}),
            (good + [(1, rdf(rights="restricted"))], False, {"MIN_BOOKS": 1}),
            (good + [(2, b"<not-xml")], False, {"MIN_BOOKS": 1}),
            (good, False, {"MAX_PAGES": 1, "MIN_BOOKS": 1}),
            (good, True, {"MIN_BOOKS": 1}),
            ([(1, rdf(2))], False, {"MIN_BOOKS": 1}),
            *(
                (good, False, {"MIN_BOOKS": 1, key: 0})
                for key in ["MAX_ARCHIVE", "MAX_TAR", "MAX_RDF", "MAX_MEMBERS"]
            ),
        ]:
            with self.subTest(limits=limits, cut=cut), patch.multiple(cat, **{"MIN_BOOKS": 10000, **limits}):
                with self.assertRaises(
                    (ValueError, tarfile.TarError, cat.ET.ParseError, sqlite3.DatabaseError)
                ):
                    self.load(entries, cut)
                self.assertEqual(self.db.read_bytes(), old)


if __name__ == "__main__":
    unittest.main()
