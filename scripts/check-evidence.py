"""Offline CLI regression tests. All content and IDs are synthetic."""

import json
import os
import sqlite3
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

tool = Path(__file__).with_name("lss-evidence")
link = "https://www.youtube.com/watch?v=abc0123_-YZ"
clip = {
    "url": link + "&ref=tracking",
    "cues": [{"start_ms": 2345, "end_ms": 3250, "text": "piano hammer"}],
}
post = "https://www.reddit.com/r/test/comments/ab12/"
thread = {
    "post": {"url": post, "title": "Piano repair"},
    "comments": [{"id": "t1_c1", "body": "piano action hammer"}],
}


class Index(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.db = Path(tmp.name) / "index.db"

    def cli(self, *args, doc=None, ok=True):
        # Install an audit hook in the same interpreter before running the CLI.
        code = """import runpy,sys
def audit(event,args):
    if event.startswith('socket.'): raise AssertionError(event)
sys.addaudithook(audit)
sys.argv=sys.argv[1:]
runpy.run_path(sys.argv[0],run_name='__main__')"""
        result = subprocess.run(
            [sys.executable, "-I", "-c", code, tool, "--db", self.db, *args],
            input=doc if isinstance(doc, bytes) else json.dumps(doc).encode(),
            capture_output=True,
            timeout=10,
        )
        if not ok:
            self.assertEqual(result.returncode, 1)
            self.assertTrue(result.stderr.startswith(b"Check the LSS response"))
            self.assertNotIn(b"secretvalue", result.stderr)
            return
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertLessEqual(len(result.stdout), 16384)
        return json.loads(result.stdout)

    def test_citations_and_literal_query(self):
        self.cli("add", "lecture", doc=clip)
        self.cli("add", "discussion", doc=thread)
        results = self.cli("search", "piano hammer")["hits"]
        self.assertEqual({r["url"] for r in results}, {link + "&t=2s", post + "_/c1/"})
        self.assertEqual(
            self.cli("search", "piano hammer", "--phrase")["hits"][0]["locator"], "2345-3250 ms"
        )
        self.assertEqual(len(self.cli("search", "piano hammer", "--phrase")["hits"]), 1)
        self.assertEqual(len(self.cli("search", "piano", "--source", "youtube")["hits"]), 1)
        self.assertEqual(self.cli("search", "piano OR action")["hits"], [])

    def test_long_comment_id_survives_thread_and_link_import(self):
        cid = "c123456789012"
        doc = dict(thread, comments=[dict(id=cid, body="mallet")])
        self.cli("add", "thread", doc=doc)
        url = post + "_/" + cid + "/"
        self.cli("add", "links", doc=dict(hits=[dict(title="damper", url=url, snippet="felt")]))
        for term in ("mallet", "damper"):
            self.assertEqual(self.cli("search", term)["hits"][0]["url"], url)
        for invalid in ("../" + cid, cid + "abcd"):
            doc["comments"][0]["id"] = invalid
            self.cli("add", "thread", doc=doc, ok=False)
        self.assertTrue(self.cli("search", "mallet")["hits"])

    def test_atomic_replacement_and_deduplication(self):
        for name in ("copy", "original"):
            self.cli("add", name, doc=clip)
        self.assertEqual(len(self.cli("search", "hammer")["hits"]), 1)
        self.cli("add", "copy", doc={"hits": []})
        self.cli(
            "add",
            "original",
            doc={"hits": [{"url": post, "title": "stray", "snippet": "bad"}, {}]},
            ok=False,
        )
        self.assertFalse(self.cli("search", "stray")["hits"])
        self.assertEqual(self.cli("search", "hammer")["hits"][0]["batch"], "original")
        self.cli("add", "original", doc={"hits": []})
        self.assertFalse(self.cli("search", "hammer")["hits"])

    def test_bounds_and_sensitive_input(self):
        rows = [
            dict(
                title="music",
                snippet="piano " + ("音" * 490) + " password=secretvalue",
                url=f"https://example.org/{n}",
            )
            for n in range(25)
        ]
        self.cli("add", "sample", doc={"hits": rows})
        result = self.cli("search", "piano", "--limit", "20")
        self.assertTrue(result["more"])
        self.assertTrue(result["hits"])
        self.assertNotIn(b"secretvalue", self.db.read_bytes())
        for url in ["https://a:secretvalue@example.org/", "https://example.org/?secret=secretvalue"]:
            self.cli("add", "sample", doc={"hits": [dict(rows[0], url=url)]}, ok=False)
        self.cli("add", "sample", doc={"hits": [], "extra": "z" * (8 * 1024 * 1024)}, ok=False)
        self.assertTrue(self.cli("search", "piano")["hits"])

    def test_refresh_and_multiline_redaction(self):
        page = dict(
            status=200,
            title="Guide",
            final_url="https://example.org/guides/tokenization",
            markdown='{"password":\n "secretvalue"}\n[repair](/part?utm_source=campaign&gclid=12345)\n'
            + "x" * 600
            + " piano",
        )
        self.cli("add", "site", doc=page)
        for value in (float("nan"), float("inf"), float("-inf")):
            self.cli("add", "site", doc={"hits": [], "extra": value}, ok=False)
        self.cli("add", "site", doc=dict(page, status=200.5), ok=False)
        self.assertIn("[piano]", self.cli("search", "piano")["hits"][0]["excerpt"])
        for term in (b"secretvalue", b"utm_source", b"gclid", b"campaign"):
            self.assertNotIn(term, self.db.read_bytes())

    def load(self, fmt, raw, batch="tree", ok=True):
        return self.cli("import", batch, "--format", fmt, doc=raw, ok=ok)

    def test_follow_unique_tree_references(self):
        tree = b"""0 HEAD
1 GEDC
2 VERS 7.0
0 @I1@ INDI
1 NAME Ada /Example/
1 FAMC @F1@
0 @I10@ INDI
1 NAME Not Ada
0 @F1@ FAM
1 CHIL @I1@
1 SOUR @S1@
2 PAGE Folio 42
0 @S1@ SOUR
1 TITL Parish volume
1 NOTE @N1@
0 @M1@ OBJE
1 FILE https://example.org/secretvalue
0 TRLR
"""
        self.assertEqual(self.load("gedcom", tree)["indexed"], 4)
        self.load("gedcom", tree.replace(b"Ada", b"Beth"), "second")
        hit = self.cli("search", "Ada Example", "--local")["hits"][0]
        self.assertEqual((hit["batch"], hit["locator"]), ("tree", "@I1@"))
        def show(key, batch="tree"):
            return self.cli("show", batch, key)["record"]
        self.assertEqual(show("@I1@"), "0 @I1@ INDI\n1 NAME Ada /Example/\n1 FAMC @F1@")
        self.assertIn("Beth", show("@I1@", "second"))
        self.assertIn("1 SOUR @S1@\n2 PAGE Folio 42", show("@F1@"))
        self.assertIn("Parish volume", show("@S1@"))
        self.assertIsNone(show("@N1@"))
        self.assertIsNone(show("@M1@"))
        self.assertNotIn(b"secretvalue", self.db.read_bytes())
        for bad in [tree[:-7], tree + b"secretvalue", tree.replace(b"@I10@", b"@I1@"),
                    tree.replace(b"1 NAME", b"3 NAME"), tree.replace(b"0 HEAD", b"")]:
            self.load("gedcom", bad, ok=False)
        self.assertIn("Ada", show("@I1@"))

    def test_lines_and_separate_local_files(self):
        for batch in ["a", "b"]:
            self.load("notes", "\nLéon Łódź\n".encode(), batch)
        self.load("csv", b'Name,Note,password\r\nLeon,"one, two\nthree",secretvalue\r\nJane,other,none')
        hits = self.cli("search", "--local", "Leon")["hits"]
        self.assertEqual({(h["batch"], h["locator"]) for h in hits},
                         {("a", "line 2"), ("b", "line 2"), ("tree", "lines 2-3")})
        self.assertTrue(all(h["url"] is None for h in hits))
        self.assertEqual(self.cli("search", "--local", "Jane")["hits"][0]["locator"], "line 4")
        self.assertNotIn(b"secretvalue", self.db.read_bytes())
        self.load("notes", b"replacement", "b")
        self.assertFalse(self.cli("search", "--local", "--batch", "b", "Leon")["hits"])
        self.assertEqual(len(self.cli("search", "--local", "--source", "notes", "Łódź")["hits"]), 1)
        self.cli("search", "Leon", ok=False)
        self.cli("add", "b", doc=clip, ok=False)
        if os.name == "posix":
            self.assertFalse(self.db.stat().st_mode & 0o077)
            self.db.chmod(0o644)
            self.cli("search", "--local", "Jane", ok=False)
        self.db = self.db.with_name("public.db")
        self.cli("add", "a", doc=clip)
        self.load("notes", b"secretvalue", ok=False)
        self.cli("search", "--local", "piano", ok=False)
        self.cli("show", "a", "@I1@", ok=False)

    def test_local_bounds_and_transaction_rollback(self):
        self.load("notes", b"old record")
        for bad in [b"", b"x\n", b"x,Y\nz", b"a,A\n1,2", b"x,\ny,z", b'x\n"open', b"\xff", b"x\n\0"]:
            self.load("csv", bad, ok=False)
        with sqlite3.connect(self.db) as db:
            db.execute("""CREATE TRIGGER fail_insert BEFORE INSERT ON evidence_content
                          WHEN NEW.c3='fail' BEGIN SELECT RAISE(ABORT, 'secretvalue'); END""")
        self.load("notes", b"inserted\nfail", ok=False)
        self.assertTrue(self.cli("search", "--local", "old")["hits"])
        self.assertFalse(self.cli("search", "--local", "inserted")["hits"])
        self.load("notes", b"x\n" * 20000)
        self.load("notes", b"x\n" * 20001, ok=False)
        self.load("notes", b"x" * 12285)
        self.load("notes", b"x" * 12286, ok=False)
        for n in [128, 129]:
            self.load("csv", (",".join(map(str, range(n))) + "\n" + ",".join(["a"] * n)).encode(), ok=n == 128)
        for n in [2048, 2049]:
            self.load("csv", b"x" * n + b"\ny", ok=n == 2048)
        self.load("csv", b"x" * 2048 + b"\n" + b"y\n" * 8200, ok=False)

    def test_reject_malformed_exports_without_overwriting(self):
        self.load("csv", b'Name,Text\nAda,"a ""quoted""\nword"')
        for bad in [b'name\nstray"quote', b'na"me\nword', b'x\n"close"extra']:
            self.load("csv", bad, ok=False)
        self.assertEqual(self.cli("search", "--local", "quoted")["hits"][0]["locator"], "lines 2-3")
        tree = b"0 HEAD\n0 @www.example@ INDI\n1 NAME Ada\n0 @F@ FAM\n1 CHIL @www.example@\n0 TRLR"
        self.load("gedcom", tree)
        for bad in [tree.replace(b"0 @F@", b"00 @F@"), tree.replace(b"1 NAME", b"01 NAME")]:
            self.load("gedcom", bad, ok=False)
        self.assertIn("CHIL @www.example@", self.cli("show", "tree", "@F@")["record"])
        self.assertIn("NAME Ada", self.cli("show", "tree", "@www.example@")["record"])

    def test_redact_across_note_lines_and_on_parser_errors(self):
        self.load("notes", b'password:\r\nsecretvalue\r\n"token":\n\nsecretvalue\nlandmark')
        self.assertNotIn(b"secretvalue", self.db.read_bytes())
        self.assertEqual(self.cli("search", "--local", "secretvalue")["hits"], [])
        self.assertEqual(self.cli("search", "--local", "landmark")["hits"][0]["locator"], "line 6")
        self.cli("import", "a", "--format", "secretvalue", ok=False)
        for option in ["--source", "--limit"]:
            self.cli("search", "a", option, "secretvalue", ok=False)
        self.db = self.db.with_name("public.db")
        self.cli("add", "a", doc=clip)
        self.assertTrue(self.cli("search", "hammer", "--l", "1")["hits"])

    def test_csv_private_column_with_punctuation(self):
        for header in ["Password", "Password:", "API_KEY =", "Authorization:", "access_token"]:
            self.load("csv", f"Name,{header}\nAda,secretvalue\n".encode())
            self.assertTrue(self.cli("search", "--local", "Ada")["hits"])
            self.assertFalse(self.cli("search", "--local", "secretvalue")["hits"])
            self.assertNotIn(b"secretvalue", self.db.read_bytes())

    def test_gedcom_redacts_continued_values_as_one_field(self):
        for value in [b"password:\n1 CONT secretvalue", b"pass\n1 CONC word: secretvalue",
                      b"token=abc\n1 CONC secretvalue", b"bearer\n1 CONT secretvalue"]:
            self.load("gedcom", b"0 HEAD\n0 @N1@ NOTE " + value + b"\n1 SOUR @S1@\n0 TRLR")
            record = self.cli("show", "tree", "@N1@")["record"]
            self.assertIn("1 SOUR @S1@", record)
            self.assertNotIn("secretvalue", record)
            self.assertFalse(self.cli("search", "--local", "secretvalue")["hits"])
            self.assertNotIn(b"secretvalue", self.db.read_bytes())

    def test_nested_header_and_trailer_abort_replacement(self):
        tree = b"0 HEAD\n0 @I1@ INDI\n1 NAME Ada\n0 TRLR"
        self.load("gedcom", tree)
        for bad in [b"1 HEAD", b"1 TRLR", b"1 TRLR abc", b"1 HEAD\n2 VERS 7.0"]:
            self.load("gedcom", tree.replace(b"1 NAME Ada", bad), ok=False)
            self.assertIn("NAME Ada", self.cli("show", "tree", "@I1@")["record"])

    def test_ranking(self):
        self.cli(
            "add",
            "site",
            doc={
                "status": 200,
                "title": "Piano repair",
                "final_url": "https://zzz.example.org/tools",
                "markdown": "workshop",
            },
        )
        self.cli("add", "music", doc=clip)
        self.assertEqual(self.cli("search", "piano")["hits"][0]["source"], "web")

    def test_prose_credentials_and_comment_links(self):
        text = 'The token budget governs context.\n{"password":"secretvalue"}\n[x](//example.org/article?utm_source=campaign)'
        data = [dict(title="citation", snippet=text, url=post + "topic/" + c + "/") for c in ("c1", "c2")]
        self.cli("add", "comments", doc={"hits": data})
        hits = self.cli("search", "token budget")["hits"]
        self.assertEqual({x["url"] for x in hits}, {post + "_/c1/", post + "_/c2/"})
        for fragment in (b"secretvalue", b"utm_source"):
            self.assertNotIn(fragment, self.db.read_bytes())
        self.cli("add", "long", doc={"hits": [dict(data[0], snippet="a-" * 500000)]})


if __name__ == "__main__":
    unittest.main()
