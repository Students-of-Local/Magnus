"""Build a local search database from the official rdf-files.tar.zip feed."""

import argparse
from datetime import date
import sys
import hashlib
import os
from pathlib import Path
import re
import sqlite3
import tarfile
import tempfile
import xml.etree.ElementTree as ET
import zipfile
import unicodedata

NS = {
    "dc": "http://purl.org/dc/terms/",
    "pg": "http://www.gutenberg.org/2009/pgterms/",
    "rdf": "http://www.w3.org/1999/02/22-rdf-syntax-ns#",
}
RIGHTS = "Public domain in the USA."
SOURCE = "https://www.gutenberg.org/cache/epub/feeds/rdf-files.tar.zip"


MIN_BOOKS = 10_000
MAX_PAGES = 65_536
MAX_ARCHIVE, MAX_TAR, MAX_RDF, MAX_MEMBERS = 350_000_000, 5_000_000_000, 8_000_000, 300_000
DB = Path(__file__).resolve().parents[1] / "data/gutenberg.db"


def record(raw, expected_id=None):
    if b"<!DOCTYPE" in raw or b"<!ENTITY" in raw or b"\0" in raw:
        raise ValueError("unsupported XML declaration or encoding")
    root = ET.fromstring(raw)
    items = root.findall("pg:ebook", NS)
    if len(items) != 1:
        raise ValueError("ambiguous record")
    item = items[0]
    identity = item.get("{" + NS["rdf"] + "}about", "")
    match = re.fullmatch(r"ebooks/([1-9][0-9]{0,8})", identity)
    if not match or (expected_id is not None and int(match[1]) != expected_id):
        raise ValueError("mismatched record identity")

    def read(path):
        return [
            " ".join("".join(c for c in x.text or "" if unicodedata.category(c) != "Cf").split())
            for x in item.findall(path, NS)
        ]

    # Accept only the documented feed shape. Do not infer or reconcile RDF
    # statements spread across nodes, attributes or embedded XML literals.
    rights = root.findall(".//dc:rights", NS)
    types = root.findall(".//dc:type", NS)
    values = item.findall("dc:type/rdf:Description/rdf:value", NS)
    if (
        root.tag != "{" + NS["rdf"] + "}RDF"
        or len(rights) != 1
        or len(types) != 1
        or rights[0].attrib
        or len(rights[0])
        or rights[0].text != RIGHTS
        or item.find("dc:rights", NS) is not rights[0]
        or types[0].attrib
        or len(types[0]) != 1
        or types[0][0].attrib.keys() - {"{" + NS["rdf"] + "}nodeID"}
        or len(values) != 1
        or values[0].attrib
        or len(values[0])
        or values[0].text != "Text"
    ):
        return
    forbidden = {"{" + NS["dc"] + "}" + name for name in ("rights", "type")}
    if any(forbidden.intersection(e.attrib) for e in root.iter()):
        return
    titles = read("dc:title")
    if not titles or not titles[0]:
        return
    return (
        int(match[1]),
        titles[0][:420],
        ", ".join(read("dc:creator/*/pg:name"))[:280],
        " / ".join(read("dc:subject/*/rdf:value"))[:800],
        ",".join(read("dc:language/*/rdf:value"))[:48],
        "".join(read("dc:issued"))[:10],
    )


def rows(archive):
    # Official feed uses regular RDF files in a single raw tar. No extraction.
    seen = set()
    with zipfile.ZipFile(archive) as z:
        (info,) = z.infolist()
        if not info.filename.endswith(".tar") or info.file_size > MAX_TAR:
            raise ValueError("unexpected Gutenberg archive")
        with z.open(info) as src:
            for i in range(MAX_MEMBERS + 1):
                block = src.read(512)
                if block == bytes(512):
                    if src.read(512) != bytes(512):
                        raise ValueError("truncated tar")
                    while tail := src.read(1024 * 1024):
                        if tail.strip(b"\0"):
                            raise ValueError("extra archive data")
                    if src.tell() != info.file_size:
                        raise ValueError("short member")
                    return
                if i == MAX_MEMBERS:
                    raise ValueError("too many members")
                entry = tarfile.TarInfo.frombuf(block, "utf-8", "strict")
                if entry.type not in (b"0", b"\0") or not 0 < entry.size <= MAX_RDF:
                    raise ValueError("invalid member")
                name = re.fullmatch(r"(?:cache/epub/)?([1-9][0-9]{0,8})/pg\1\.rdf", entry.name)
                if not name or name[1] in seen:
                    raise ValueError("duplicate or unexpected file")
                seen.add(name[1])
                size = (entry.size + 511) // 512 * 512
                data = src.read(size)
                if len(data) != size:
                    raise ValueError("truncated entry")
                row = record(data[: entry.size], int(name[1]))
                if row:
                    yield row


def build(archive, dest, snapshot):
    snapshot = date.fromisoformat(snapshot).isoformat()
    dest.parent.mkdir(parents=True, exist_ok=True)
    with archive.open("rb") as f:
        if os.fstat(f.fileno()).st_size > MAX_ARCHIVE:
            raise ValueError("oversize archive")
        sha = hashlib.sha256()
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            sha.update(chunk)
        f.seek(0)
        return populate(f, dest, snapshot, sha.hexdigest())


def populate(archive, dest, snapshot, digest):
    with tempfile.TemporaryDirectory(dir=dest.parent) as tmp:
        db = Path(tmp) / "index.db"
        c = sqlite3.connect(db)
        try:
            c.execute("PRAGMA page_size=4096")
            c.execute(f"PRAGMA max_page_count={MAX_PAGES}")
            c.execute(
                "CREATE VIRTUAL TABLE books USING fts5(title, author, subjects, languages, issued UNINDEXED, tokenize='unicode61 remove_diacritics 2')"
            )
            c.executemany(
                "INSERT INTO books(rowid,title,author,subjects,languages,issued) VALUES(?,?,?,?,?,?)",
                rows(archive),
            )
            count = c.execute("SELECT count(*) FROM books").fetchone()[0]
            if count < MIN_BOOKS:
                raise ValueError(f"incomplete feed with {count} eligible records")
            c.execute("INSERT INTO books(books) VALUES('optimize')")
            c.execute("INSERT INTO books(books) VALUES('integrity-check')")
            c.execute("CREATE TABLE catalog(source, snapshot, sha256, count, rights)")
            c.execute("INSERT INTO catalog VALUES(?,?,?,?,?)", (SOURCE, snapshot, digest, count, RIGHTS))
            c.commit()

        finally:
            c.close()
        os.replace(db, dest)
        return count, digest


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("snapshot", help="Last-Modified date of downloaded feed")
    args = parser.parse_args()
    try:
        print(*build(args.archive, DB, args.snapshot))
    except Exception:
        sys.exit(
            "Catalog update failed. Check the date, feed integrity, limits, disk and SQLite FTS5 support."
        )
