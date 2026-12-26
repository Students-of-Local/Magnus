"""Offline CLI regression tests. All content and IDs are synthetic."""

from contextlib import closing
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
            self.assertEqual(result.stdout, b"")
            self.assertEqual(result.returncode, 1)
            self.assertTrue(result.stderr.startswith(b"Check the LSS response"))
            self.assertNotIn(b"secretvalue", result.stderr)
            return result.stderr
        self.assertEqual(result.returncode, 0, result.stderr)
        if args[0] == "search-many":
            self.assertTrue(result.stdout.endswith(b"\n"))
            lines = result.stdout.splitlines(keepends=True)
            self.assertTrue(all(len(line) <= 16384 for line in lines))
            return list(map(json.loads, lines))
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

    def test_page_citations_preserve_physical_locations(self):
        data = "\ufeff\fThe lunar\r\nsurface.\f \r\n\fÉva visits the lunar\nsurface in May.\f"
        self.assertEqual(self.load("pages", data.encode()), {"indexed": 2, "pages": 4})
        self.load("notes", b"lunar surface", "notes")
        self.load("pages", b"lunar surface", "other")
        opts = ["--local", "--source", "pages", "--batch", "tree"]
        first, missing = self.cli("search-many", *opts, "--phrase", "--order", "index",
                                  doc=["lunar surface", "surface Eva"])
        self.assertEqual([h["locator"] for h in first["hits"]], ["page 2", "page 4"])
        self.assertEqual(missing["hits"], [])
        self.assertFalse(self.cli("search", "surface Eva", *opts, "--near", "0")["hits"])
        hit, = self.cli("search", "Eva lunar", *opts, "--near", "2")["hits"]
        self.assertEqual(hit, self.cli("search", "Eva lunar", *opts, "--near", "2",
                                       "--order", "index")["hits"][0])
        self.assertIn("[Éva]", hit["excerpt"])
        page = self.cli("show-page", hit["page_ref"])
        self.assertEqual(page, dict(safety_notice=first["safety_notice"], batch="tree",
                                    locator="page 4", record="Éva visits the lunar surface in May."))
        self.assertNotIn("page_ref", self.cli("search", "--local", "--source", "notes",
                                             "surface")["hits"][0])

    def test_page_ref_fails_closed_on_replacement(self):
        def resolve(ref):
            return self.cli("show-page", ref)["record"]
        self.load("pages", b"alpha")
        ref = self.cli("search", "alpha", "--local")["hits"][0]["page_ref"]
        for bad in ["secretvalue", "0." + "a" * 64, f"{2**63}." + "b" * 64, ref + "x"]:
            self.cli("show-page", bad, ok=False)
        for fmt, text in [("pages", b"changed"), ("pages", b"\falpha"), ("notes", b"alpha")]:
            self.load(fmt, text)
            self.assertIsNone(resolve(ref))
        import runpy
        page_ref = runpy.run_path(str(tool))["page_ref"]
        self.assertIsNone(resolve(page_ref(1, ("tree", "line 1", "alpha"))))
        self.assertIsNone(resolve(page_ref(2, ("tree", "page 1", "alpha"))))
        self.db = self.db.with_name("other.db")
        self.load("pages", b"alpha", "different")
        self.assertIsNone(resolve(ref))
        self.db = self.db.with_name("public.db")
        self.cli("add", "public", doc=clip)
        self.cli("show-page", ref, ok=False)
        self.load("pages", b"alpha", ok=False)
        self.cli("search", "--source", "pages", "alpha", ok=False)

    def test_page_redaction_bounds_and_atomicity(self):
        self.load("pages", b"password:\r\n\f\fsecretvalue\nalpha\nBearer\nsecretvalue\fomega")
        self.assertNotIn(b"secretvalue", self.db.read_bytes())
        for query, locator in [("alpha", "page 3"), ("omega", "page 4")]:
            self.assertEqual(self.cli("search", query, "--local")["hits"][0]["locator"], locator)
        full = b"alpha" + b'"' * 6140
        loaded = self.load("pages", b"\f" * 19999 + full + b"\f")
        self.assertEqual(loaded, dict(pages=20000, indexed=1))
        ref = self.cli("search", "alpha", "--local")["hits"][0]["page_ref"]
        for bad in [b"\f" * 20000 + b"x", b"x\n\f" + full + b'"', b"\f \f", b"x\0",
                    b"\xff", b"%PDF-1.7\n", b"x" + b" " * (8 * 1024 * 1024)]:
            self.load("pages", bad, ok=False)
        self.assertEqual(self.cli("show-page", ref)["record"], full.decode())

    def test_wrapped_authorization_values_never_reach_citations(self):
        for gap, page in [(b"\n", 1), (b"\r\n", 1), (b"\f", 2), (b"\n\f\f\n", 3)]:
            data = b"Authorization: Bearer" + gap + b"secretvalue\nlandmark"
            self.load("pages", data)
            self.assertNotIn(b"secretvalue", self.db.read_bytes())
            self.assertFalse(self.cli("search", "--local", "secretvalue")["hits"])
            hit, = self.cli("search", "--local", "landmark")["hits"]
            self.assertEqual(hit["locator"], f"page {page}")
            self.assertNotIn("secretvalue", hit["excerpt"])
            self.assertNotIn("secretvalue", self.cli("show-page", hit["page_ref"])["record"])
            self.load("pages", data.replace(b"secretvalue", b"alternate"))
            self.assertIsNotNone(self.cli("show-page", hit["page_ref"])["record"])

    def test_query_string_mask_handles_repeated_question_marks(self):
        self.load("pages", b"landmark ??keep ?outer?inner=secretvalue] tail")
        self.load("pages", b"?" * (1024 * 1024), ok=False)
        hit, = self.cli("search", "--local", "landmark")["hits"]
        page = self.cli("show-page", hit["page_ref"])
        self.assertEqual(page["record"], "landmark ??keep [link]] tail")
        self.assertNotIn(b"secretvalue", self.db.read_bytes())

    def test_overlapping_and_quoted_page_fields(self):
        for label in [b'password: "', b"token='", b'password: first token:',
                      b"cookie: first secret: second Authorization: Basic", b"Bearer token: '"]:
            for gap in [b"\f", b" \r\n", b"\n\f\f\n"]:
                data = label + gap + b'secretvalue"\nlandmark'
                self.load("pages", data)
                self.assertNotIn(b"secretvalue", self.db.read_bytes())
                self.assertFalse(self.cli("search", "--local", "secretvalue")["hits"])
                hit, = self.cli("search", "--local", "landmark")["hits"]
                self.assertEqual(hit["locator"], "page " + str(1 + gap.count(b"\f")))
                self.assertNotIn("secretvalue", self.cli("show-page", hit["page_ref"])["record"])
                self.load("pages", data.replace(b"secretvalue", b"another"))
                self.assertIsNotNone(self.cli("show-page", hit["page_ref"])["record"])
        self.load("notes", b"Authorization: Basic\nlandmark")
        self.assertEqual(self.cli("search", "--local", "landmark")["hits"][0]["locator"], "line 2")

    def test_page_stream_and_indexed_reopening(self):
        import runpy
        self.load("pages", b"ordinary\f" * 10000 + b"needle\nhere\fneedle\nthere")
        query = dict(query="needle", order="index", limit=1, source="pages")
        proc = subprocess.run([sys.executable, "-I", tool, "--db", self.db, "search-stream"],
                              input=b"".join(json.dumps(q).encode() + b"\n" for q in
                                             [query, dict(query, after=10001)]),
                              capture_output=True, timeout=5, check=True)
        first, last = map(json.loads, proc.stdout.splitlines())
        self.assertEqual(first["next_after"], 10001)
        self.assertFalse(last["more"])
        last_hit, = last["hits"]
        self.assertEqual(last_hit["locator"], "page 10002")
        self.assertEqual(self.cli("show-page", last_hit["page_ref"])["record"], "needle there")
        with closing(sqlite3.connect(self.db)) as db:
            ticks = []
            db.set_progress_handler(lambda: ticks.append(1), 100)
            read = runpy.run_path(str(tool))["read_page"]
            self.assertEqual(read(db, 10002, last_hit["page_ref"])["record"], "needle there")
            self.assertLess(len(ticks), 20)
            db.execute("SELECT body FROM evidence WHERE locator='page 10002'").fetchall()
            self.assertGreater(len(ticks), 100)

    def test_page_references_fit_the_stream_budget(self):
        text = "needle " + "雪" * 4092
        self.load("pages", ((text + "\f") * 20).encode(), "x" * 48)
        query = dict(query="needle", limit=20, order="index")
        found = []
        while True:
            result = self.cli("search-stream", doc=json.dumps(query).encode() + b"\n")
            self.assertTrue(result["hits"])
            self.assertLess(len(result["hits"]), 20)
            found.extend(h["locator"] for h in result["hits"])
            self.assertLessEqual(len(found), 20)
            if not result["more"]:
                break
            query["after"] = result["next_after"]
        self.assertEqual(found, [f"page {n}" for n in range(1, 21)])
        request = {"page_ref": result["hits"][-1]["page_ref"]}
        page = self.cli("search-stream", doc=json.dumps(request).encode() + b"\n")
        self.assertEqual((page["record"], page["locator"]), (text, "page 20"))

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

    def abort_on_fail(self):
        with closing(sqlite3.connect(self.db)) as db, db:
            db.execute("""CREATE TRIGGER fail_insert BEFORE INSERT ON evidence_content
                          WHEN NEW.c3='fail' BEGIN SELECT RAISE(ABORT, 'secretvalue'); END""")

    def test_local_bounds_and_transaction_rollback(self):
        self.load("notes", b"old record")
        for bad in [b"", b"x\n", b"x,Y\nz", b"a,A\n1,2", b"x,\ny,z", b'x\n"open', b"\xff", b"x\n\0"]:
            self.load("csv", bad, ok=False)
        self.abort_on_fail()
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

    def test_relatives_are_explicit_typed_and_batch_local(self):
        raw = """0 HEAD
0 @I@ INDI
1 FAMC @F@
1 FAMS @F@
1 NOTE @N@
1 CHIL @decoy@
2 FAMS @nested@
1 NOTE text\u20281 FAMS @nested@
0 @F@ FAM
1 CHIL @I@
1 HUSB @P@
1 WIFE @Q@
1 CHIL @sibling@
1 CHIL @missing@
1 CHIL @N@
1 NOTE "1 CHIL @decoy@"
1 FAMS @nested@
0 @P@ INDI
1 NAME First
1 FAMC @G@
0 @Q@ INDI
1 NAME Second
0 @sibling@ INDI
1 NAME Third
0 @G@ FAM
1 CHIL @P@
0 @N@ NOTE No family here
1 CHIL @decoy@
0 @decoy@ INDI
1 NAME Unrelated
0 @nested@ FAM
1 CHIL @decoy@
0 TRLR"""
        self.load("gedcom", raw.encode())
        self.load("gedcom", raw.replace("First", "Wrong").replace("@decoy@", "@missing@").encode(), "other")
        def people(key):
            return self.cli("show", "tree", key, "--relatives")
        result = people("@I@")
        self.assertTrue(result["more"])
        links = result["linked"]
        self.assertEqual([(r["from"], r["tag"], r["locator"]) for r in links],
                         [("@I@", "FAMC", "@F@"), ("@F@", "HUSB", "@P@"), ("@F@", "WIFE", "@Q@"),
                          ("@F@", "CHIL", "@sibling@"), ("@F@", "CHIL", "@missing@"),
                          ("@F@", "CHIL", "@N@")])
        self.assertIn("NAME First", links[1]["record"])
        self.assertEqual([r["record"] for r in links[-2:]], [None, None])
        family = people("@F@")
        self.assertFalse(family["more"])
        self.assertEqual([r["locator"] for r in family["linked"]],
                         ["@I@", "@P@", "@Q@", "@sibling@", "@missing@", "@N@", "@G@"])
        self.assertEqual(family["linked"][-1]["from"], "@P@")
        self.assertEqual(people("@N@")["linked"], [])
        self.assertEqual(people("@absent@")["linked"], [])
        self.assertNotIn("linked", self.cli("show", "tree", "@I@"))
        self.assertNotIn("NAME First", json.dumps(self.cli("show", "tree", "@I@", "--follow")))
        self.cli("show", "tree", "@I@", "--follow", "--relatives", ok=False)

    def test_void_link_never_resolves_to_a_person(self):
        tree = b"0 HEAD\n0 @F@ FAM\n1 CHIL @VOID@\n0 @VOID@ INDI\n1 NAME Unrelated\n0 TRLR"
        self.load("gedcom", tree)
        item, = self.cli("show", "tree", "@F@", "--relatives")["linked"]
        self.assertIsNone(item["record"])

    def test_relatives_require_exact_original_pointers(self):
        raw = "0 HEAD\n0 @F@ FAM\n1 CHIL @I\u200b1@\n0 @I1@ INDI\n1 NAME Unrelated\n0 TRLR"
        self.load("gedcom", raw.encode())
        self.assertEqual(self.cli("show", "tree", "@F@", "--relatives")["linked"], [])
        with closing(sqlite3.connect(self.db)) as db, db:
            db.execute("UPDATE evidence SET url=NULL,body=? WHERE locator='@F@'",
                       ("0 @F@ FAM\n1 CHIL @I1@",))
        self.assertIn("Reimport", self.cli("show", "tree", "@F@", "--relatives", ok=False).decode())
        self.assertIn("CHIL", self.cli("show", "tree", "@F@", "--fol")["record"])
        self.cli("show", "tree", "@F@", "--rel", ok=False)
        raw = b"0 HEAD\n0 @I@ INDI\n1 FAMC @C@\n1 FAMS @S@\n0 @C@ FAM\n1 CHIL @I@\n0 @S@ FAM\n1 HUSB @I@\n0 TRLR"
        self.load("gedcom", raw)
        self.assertEqual([r["tag"] for r in self.cli("show", "tree", "@I@", "--relatives")["linked"]],
                         ["FAMC", "FAMS"])

    def test_relatives_reject_continuations_and_preserve_legacy_modes(self):
        raw = "0 HEAD\n0 @I@ INDI\n1 FAMC @F\u200b1@\n0 @F1@ FAM\n1 CHIL @I@\n0 TRLR"
        self.load("gedcom", raw.encode())
        self.assertIn("1 FAMC @F1@", self.cli("show", "tree", "@I@")["record"])
        self.assertEqual(self.cli("show", "tree", "@I@", "--follow")["linked"][0]["locator"], "@F1@")
        self.assertEqual(self.cli("show", "tree", "@I@", "--relatives")["linked"], [])
        hit, = self.cli("search", "--local", "FAMC")["hits"]
        self.assertEqual(hit["title"], "@I@ INDI")
        self.assertIsNone(hit["url"])
        for tag in ("CONT", "CONC", "PEDI"):
            raw = f"0 HEAD\n0 @F@ FAM\n1 CHIL @I@\n2 {tag} suffix\n0 @I@ INDI\n1 NAME Name\n0 TRLR"
            self.load("gedcom", raw.encode())
            self.assertEqual(len(self.cli("show", "tree", "@F@", "--relatives")["linked"]),
                             int(tag == "PEDI"))

    def test_relatives_exact_budget(self):
        root = "0 HEAD\n0 @F@ FAM\n"
        self.load("gedcom", (root + "".join(f"1 CHIL @I{i}@\n" for i in range(8)) + "0 TRLR").encode())
        reply = self.cli("show", "tree", "@F@", "--relatives")
        self.assertEqual(len(reply["linked"]), 8)
        self.assertFalse(reply["more"])
        template = root + "1 CHIL @I@\n1 NOTE {}\n0 @I@ INDI\n1 NAME " + "a"*8000 + "\n0 TRLR"
        self.load("gedcom", template.format("x").encode())
        reply = self.cli("show", "tree", "@F@", "--relatives")
        size = len(json.dumps(reply, ensure_ascii=False, separators=(",", ":")).encode()) + 1
        for extra in (0, 1):
            self.load("gedcom", template.format("x" * (16385 - size + extra)).encode())
            reply = self.cli("show", "tree", "@F@", "--relatives")
            self.assertEqual(reply["more"], bool(extra))
            self.assertEqual(len(reply["linked"]), 1 - extra)

    def test_relatives_enforce_limits(self):
        root = "0 HEAD\n0 @F@ FAM\n"
        self.load("gedcom", (root + "".join(f"1 CHIL @I{i}@\n" for i in range(9)) + "0 TRLR").encode())
        many = self.cli("show", "tree", "@F@", "--relatives")
        self.assertEqual(len(many["linked"]), 8)
        self.assertTrue(many["more"])
        big = root + "1 CHIL @I@\n1 NOTE " + "林"*3000 + "\n0 @I@ INDI\n1 NAME " + "a"*8000 + "\n0 TRLR"
        self.load("gedcom", big.encode())
        clipped = self.cli("show", "tree", "@F@", "--relatives")
        self.assertTrue(clipped["more"])
        self.assertEqual(clipped["linked"], [])
        with closing(sqlite3.connect(self.db)) as db, db:
            db.execute("UPDATE evidence SET body=? WHERE locator='@F@'", ("x" * 16384,))
        self.cli("show", "tree", "@F@", "--relatives", ok=False)

    def test_follow_citations_once_and_only_in_this_tree(self):
        tree = b"""0 HEAD
0 @I1@ INDI
1 FAMC @F1@
1 FAMS @F1@
1 NOTE @N1@
1 NOTE see @N2@
1 FILE @N2@
0 @F1@ FAM
1 CHIL @I1@
1 NOTE @N1@
1 SOUR @S1@
2 PAGE Folio 42
0 @S1@ SOUR
1 TITL Register
1 NOTE @N1@
0 @N1@ NOTE Original
1 SOUR @missing@
0 @N2@ NOTE Separate
0 TRLR"""
        self.load("gedcom", tree)
        self.load("gedcom", tree.replace(b"@missing@", b"@S1@").replace(b"Register", b"Wrong"), "other")
        self.assertNotIn("linked", self.cli("show", "tree", "@I1@"))
        result = self.cli("show", "tree", "@I1@", "--follow")
        self.assertFalse(result["more"])
        links = result["linked"]
        self.assertEqual([r["locator"] for r in links], ["@F1@", "@N1@", "@S1@", "@missing@"])
        self.assertIn("Folio 42", links[0]["record"])
        self.assertEqual(links[1]["from"], "@I1@")
        self.assertEqual((links[2]["from"], links[2]["tag"]), ("@F1@", "SOUR"))
        self.assertIn("TITL Register", links[2]["record"])
        self.assertIsNone(links[3]["record"])
        self.assertEqual(self.cli("show", "tree", "@absent@", "--follow")["linked"], [])
        self.db = self.db.with_name("public.db")
        self.cli("add", "tree", doc=clip)
        self.cli("show", "tree", "@I1@", "--follow", ok=False)

    def test_pointer_type_and_first_reference(self):
        for tags in ["NOTE SNOTE", "SNOTE NOTE"]:
            first, second = tags.split()
            for target in [first, second]:
                tree = f"0 HEAD\n0 @I@ INDI\n1 {first} @N@\n1 {second} @N@\n0 @N@ {target} one\n0 TRLR"
                self.load("gedcom", tree.encode())
                ref, = self.cli("show", "tree", "@I@", "--follow")["linked"]
                self.assertEqual(ref["tag"], first)
                self.assertEqual(ref["record"] is not None, first == target)

    def test_follow_caps_and_depth(self):
        def follow(parts):
            self.load("gedcom", ("0 HEAD\n0 @I@ INDI\n" + parts + "0 TRLR").encode())
            return self.cli("show", "tree", "@I@", "--follow")
        result = follow("".join(f"1 SOUR @S{n}@\n" for n in range(9)))
        self.assertTrue(result["more"])
        self.assertEqual(len(result["linked"]), 8)
        deep = "1 FAMS @F@\n0 @F@ FAM\n1 SOUR @S@\n0 @S@ SOUR\n1 NOTE @N@\n"
        self.assertTrue(follow(deep)["more"])
        large = follow("1 NAME " + "海" * 3500 + "\n1 NOTE @N@\n0 @N@ NOTE " + "é" * 5000 + "\n")
        self.assertIn("海" * 3500, large["record"])
        self.assertEqual(large["linked"], [])
        self.assertTrue(large["more"])

    def test_follow_limits_encoded_bytes_including_newline(self):
        import runpy
        lib = runpy.run_path(str(tool))
        root = "0 @I@ INDI\n1 NOTE @N@\n1 NAME " + "林" * 2500
        def load_size(n):
            self.load("gedcom", (f"0 HEAD\n{root}\n0 @N@ NOTE " + "x" * n + "\n0 TRLR").encode())
            return self.cli("show", "tree", "@I@", "--follow")
        n = 1 + 16384 - len(lib["encode"](load_size(1)))
        full = load_size(n)
        self.assertEqual(len(lib["encode"](full)), 16384)
        self.assertFalse(full["more"])
        overflow = load_size(n + 1)
        self.assertTrue(overflow["more"])
        self.assertEqual(overflow["linked"], [])
        self.assertEqual(overflow["record"], root)
        with closing(sqlite3.connect(self.db)) as db, db:
            db.execute("UPDATE evidence SET body=? WHERE locator='@I@'", ("x" * 16384,))
        self.cli("show", "tree", "@I@", "--follow", ok=False)

    def test_indexed_lookup_keeps_exact_case_and_punctuation(self):
        import runpy
        lookup = runpy.run_path(str(tool))["record_by_id"]
        ids = ["a-b", "a.b", "A-B", "a_b", "---", "a-bc", ".x1", "0"]
        tree = "0 HEAD\n" + "".join(f"0 @I{i}@ INDI\n1 NAME Test\n" for i in range(5000))
        tree += "".join(f"0 @{key}@ NOTE value{n}\n" for n, key in enumerate(ids)) + "0 TRLR"
        self.load("gedcom", tree.encode())
        with closing(sqlite3.connect(self.db)) as db, db:
            for n, key in enumerate(ids):
                self.assertIn(f"value{n}", lookup(db, "tree", f"@{key}@"))
            db.set_progress_handler(lambda: 1, 5000)
            self.assertIn("@I4999@", lookup(db, "tree", "@I4999@"))

    def test_follow_keeps_one_snapshot(self):
        import runpy
        from unittest.mock import patch
        self.load("gedcom", b"0 HEAD\n0 @I@ INDI\n1 SOUR @S@\n0 @S@ SOUR\n1 TITL Old\n0 TRLR")
        with closing(sqlite3.connect(self.db)) as writer, writer:
            writer.execute("PRAGMA journal_mode=WAL")
            show = runpy.run_path(str(tool))["show"]
            original = show.__globals__["record_by_id"]
            def swap(db, batch, key):
                record = original(db, batch, key)
                if key == "@I@":
                    writer.execute("UPDATE evidence SET body='0 @S@ SOUR' WHERE locator='@S@'")
                    writer.commit()
                return record
            with patch.dict(show.__globals__, record_by_id=swap):
                result = show(self.db, "tree", "@I@", True)
            self.assertIn("Old", result["linked"][0]["record"])
            self.assertNotIn("Old", show(self.db, "tree", "@S@")["record"])

    def test_many_matches_singles_and_applies_limits_after_ranking(self):
        self.load("notes", b"Lyon register\nLyon parish\nLyon parish\nLyon parish\nLyon Lyon Lyon\n")
        self.load("csv", b"City\nLyon\n", "other")
        queries = ["Lyon", "missing", "Lyon parish", "Lyon"]
        flags = ["--local", "--phrase", "--source", "notes", "--batch", "tree", "--limit", "2"]
        rows = self.cli("search-many", *flags, doc=queries)
        self.assertEqual(rows, [self.cli("search", *flags, q) for q in queries])
        self.assertEqual(rows[0]["hits"][0]["locator"], "line 5")
        self.assertTrue(rows[0]["more"])
        self.assertFalse(rows[1]["more"])
        self.assertTrue(rows[2]["more"])
        ties = self.cli("search-many", "--local", "--limit", "3", doc=["Lyon parish"])[0]
        self.assertEqual([h["locator"] for h in ties["hits"]], ["line 2", "line 3", "line 4"])
        self.assertFalse(ties["more"])
        self.assertEqual(len(self.cli("search-many", "--local", doc=["Lyon"] * 32)), 32)
        self.cli("search-many", doc=queries, ok=False)

    def test_many_skips_repeated_public_citations_before_limiting(self):
        for i in range(6):
            self.cli("add", f"same{i}", doc=clip)
        for i in range(2):
            self.cli("add", f"other{i}", doc=dict(clip, url=f"https://www.youtube.com/watch?v=zbc0123_-Y{i}"))
        result, = self.cli("search-many", "--limit", "2", "--source", "youtube", doc=["piano"])
        self.assertEqual(result, self.cli("search", "--limit", "2", "piano"))
        self.assertEqual(len({h["url"] for h in result["hits"]}), 2)
        self.assertTrue(result["more"])
        self.cli("search-many", "--local", doc=["piano"], ok=False)

    def test_only_visible_public_hits_need_excerpts(self):
        import runpy
        from types import SimpleNamespace

        cue = clip["cues"][0]
        # The second cue has the same URL, including the rounded start second.
        self.cli("add", "sample", doc=dict(clip, cues=[cue] * 200 + [
            dict(cue, start_ms=2800), dict(cue, start_ms=3900, end_ms=4100)]))
        self.cli("add", "post", doc=thread)
        args = SimpleNamespace(local=False, source="youtube", batch=None, limit=2)
        lookup = runpy.run_path(str(tool))["lookup"]
        marks = []
        with closing(sqlite3.connect(self.db)) as db:
            db.execute("BEGIN")
            # Count highlight delimiters without relying on a time threshold.
            db.create_function("char", 1, lambda n: marks.append(n) or chr(n))
            result = lookup(db, args, '"piano hammer"')
        self.assertEqual([h["locator"] for h in result["hits"]], ["2345-3250 ms", "2800-3250 ms"])
        self.assertTrue(result["more"])
        self.assertEqual(marks.count(1), 2)
        self.assertEqual(marks.count(2), 2)
        query = ["--source", "youtube", "--phrase", "--limit", "2"]
        self.assertEqual(result, self.cli("search", *query, "piano hammer"))
        self.assertEqual([result], self.cli("search-many", *query, doc=["piano hammer"]))
        full = self.cli("search", "piano hammer", "--source", "youtube", "--limit", "3")
        self.assertEqual(len(full["hits"]), 3)
        self.assertFalse(full["more"])

    def test_saved_search_exact_byte_limit(self):
        import runpy
        from types import SimpleNamespace
        from unittest.mock import patch

        self.cli("add", "saved", doc={"hits": [
            dict(url=f"https://example.org/{i}", title="Piano", snippet="Été") for i in range(4)]})
        module = runpy.run_path(str(tool))
        lookup, encode = module["lookup"], module["encode"]
        args = SimpleNamespace(local=False, source="web", batch=None, limit=4)
        with closing(sqlite3.connect(self.db)) as db:
            db.execute("BEGIN")
            def read():
                return lookup(db, args, '"Piano"')
            full = read()
            size = len(encode(full))
            with patch.dict(lookup.__globals__, MAX_OUTPUT=size):
                self.assertEqual(read(), full)
            with patch.dict(lookup.__globals__, MAX_OUTPUT=size - 1):
                self.assertEqual(read(), dict(full, hits=full["hits"][:-1], more=True))

    def test_many_rejects_bad_input_without_emitting_earlier_hits(self):
        self.load("notes", b"record secretvalue")
        for bad in [
            b"", b'["record", "\xff"]', b'["record"]' + b" " * 65536,
            "record", [], ["record"] * 33, ["record", None], ["record", True],
            ["record", ""], ["record", "x" * 481], ["record", "word " * 25],
            ["record", "\ud800secretvalue"],
        ]:
            self.cli("search-many", "--local", doc=bad, ok=False)
        error = self.cli("search-many", "--local", doc=["record", "?!"], ok=False)
        self.assertIn(b"query 2", error)
        self.cli("search-many", "secretvalue", "--local", doc=["record"], ok=False)
        self.cli("search-many", "--local", "--limit", "21", doc=["record"], ok=False)

    def test_many_reads_one_snapshot_with_a_bounded_local_sort(self):
        import io
        import runpy
        from unittest.mock import patch

        self.load("notes", b"melrose\n" * 500)
        main = runpy.run_path(str(tool))["main"]
        lookup = main.__globals__["lookup"]
        with closing(sqlite3.connect(self.db)) as writer, writer:
            writer.execute("PRAGMA journal_mode=WAL")
            statements = []
            def swap(db, args, text):
                db.set_trace_callback(statements.append)
                row = lookup(db, args, text)
                if text == '"first"':
                    writer.execute("DELETE FROM evidence")
                    writer.commit()
                return row

            def exercise(function):
                with patch.dict(main.__globals__, lookup=function), \
                     patch.object(sys, "argv", [str(tool), "--db", str(self.db), "search-many", "--local"]), \
                     patch.object(sys, "stdin", io.TextIOWrapper(io.BytesIO(b'["first","melrose"]'))), \
                     patch.object(sys, "stdout", io.TextIOWrapper(io.BytesIO())) as output:
                    try:
                        main()
                    except SystemExit as error:
                        self.assertEqual(output.buffer.getvalue(), b"")
                        self.assertTrue(str(error).startswith("Check the LSS response"))
                        raise
                    return list(map(json.loads, output.buffer.getvalue().splitlines()))

            for failure in [sqlite3.OperationalError("secretvalue"), "x" * 16384]:
                def fail_second(db, args, text):
                    if text == '"first"':
                        return lookup(db, args, text)
                    if isinstance(failure, Exception):
                        raise failure
                    return failure
                with self.assertRaises(SystemExit):
                    exercise(fail_second)
            first, second = exercise(swap)
            self.assertEqual(first["hits"], [])
            self.assertEqual(len(second["hits"]), 4)
            self.assertTrue(second["more"])
            selects = [q for q in statements if "ORDER BY bm25" in q]
            self.assertEqual(len(selects), 2)
            self.assertTrue(all("LIMIT 5" in q for q in selects))
        self.assertFalse(self.cli("search", "--local", "melrose")["hits"])

    def test_index_order_pages_do_not_skip_matches(self):
        self.load("notes", "Éva Oak\nother\nOak Eva\nÉva Oak\nEva Oak\n".encode())
        self.load("csv", b"name,street\nEva,Oak\n", "register")
        self.load("gedcom", b"0 HEAD\n0 @I1@ INDI\n1 NAME Eva Oak\n0 TRLR", "family")
        flags = ["--local", "--order", "index", "--limit", "2"]
        query = "Eva Oak"
        first = self.cli("search", query, *flags)
        self.assertEqual((first["order"], first["next_after"], first["more"]), ("index", 3, True))
        mid = self.cli("search", query, *flags, "--after", str(first["next_after"]))
        last = self.cli("search", query, *flags, "--after", str(mid["next_after"]))
        self.assertFalse(last["more"])
        self.assertNotIn("next_after", last)
        self.assertEqual([(h["batch"], h["locator"]) for h in first["hits"] + mid["hits"] + last["hits"]],
                         [("tree", f"line {i}") for i in (1, 3, 4, 5)] + [("register", "line 2"), ("family", "@I1@")])
        rows = self.cli("search-many", *flags, doc=[query, "missing", query])
        self.assertEqual(rows, [first, self.cli("search", query, *flags, "--after", str(2**63 - 1)), first])
        csv = self.cli("search", query, *flags, "--batch", "register", "--source", "csv")
        self.assertEqual(csv["hits"], last["hits"][:1])
        self.assertFalse(csv["more"])
        phrase = self.cli("search", query, *flags, "--phrase", "--after", "1")
        self.assertEqual([h["locator"] for h in phrase["hits"]], ["line 4", "line 5"])
        self.assertEqual(phrase["hits"][0]["excerpt"], "[Éva Oak]")
        near = self.cli("search", query, *flags, "--near", "0", "--after", "1")
        self.assertEqual([h["locator"] for h in near["hits"]], ["line 3", "line 4"])
        self.assertIn("[Oak]", near["hits"][0]["excerpt"])
        ranked = self.cli("search", query, "--local")
        self.assertEqual(self.cli("search", query, "--local", "--order", "ranked"), ranked)
        self.assertNotIn("order", ranked)

    def test_index_order_recovers_at_byte_cap(self):
        text = "needle " + "雪" * 4092
        self.load("notes", ((text + "\n") * 24).encode(), "x" * 48)
        request = dict(query="needle", order="index", limit=20)
        locators = []
        while True:
            page = self.cli("search-stream", doc=json.dumps(request).encode() + b"\n")
            self.assertGreater(len(page["hits"]), 0)
            self.assertLess(len(page["hits"]), 20)
            locators.extend(h["locator"] for h in page["hits"])
            self.assertLessEqual(len(locators), 24)
            if not page["more"]:
                self.assertNotIn("next_after", page)
                break
            self.assertEqual(page["next_after"], len(locators))
            request["after"] = page["next_after"]
        self.assertEqual(locators, [f"line {n}" for n in range(1, 25)])

    def test_index_order_rejects_bad_cursors_and_public_reads(self):
        self.cli("add", "a", doc=clip)
        self.cli("search", "piano", "--order", "index", ok=False)
        self.cli("search-many", "--order", "index", doc=["piano"], ok=False)
        self.db = self.db.with_name("private.db")
        self.load("notes", b"piano\npiano")
        self.cli("search-many", "--local", "--order", "index", "--after", "1", doc=["piano"], ok=False)
        self.cli("search", "piano", "--local", "--after", "1", ok=False)
        for value in ("0", "-1", str(2**63), "secretvalue"):
            self.cli("search", "piano", "--local", "--order", "index", "--after", value, ok=False)
        bad = [dict(order=o) for o in ["secretvalue", None, []]] + [dict(after=1)]
        bad.extend(dict(order="index", after=v) for v in [None, 0, -1, 2**63, "1", 1.5, True])
        inputs = [*bad, dict(order="index", after=1)]
        data = "".join(json.dumps(dict(query="piano", **options))+"\n" for options in inputs).encode()
        p = subprocess.run([sys.executable, "-I", tool, "--db", self.db, "search-stream"],
                           input=data, capture_output=True, timeout=5, check=True)
        self.assertEqual(p.stderr, b"")
        replies = list(map(json.loads, p.stdout.splitlines()))
        self.assertEqual(replies[:-1], [{"error":"invalid_request"}] * len(bad))
        self.assertEqual(replies[-1]["hits"][0]["locator"], "line 2")

    def test_index_order_seek_skips_earlier_hits(self):
        import runpy
        from types import SimpleNamespace
        self.load("notes", b"ledger\n" * 10000)
        lookup = runpy.run_path(str(tool))["lookup"]
        args = SimpleNamespace(local=True, batch=None, source=None, limit=4, after=0)
        with closing(sqlite3.connect(self.db)) as db:
            ticks = []
            db.set_progress_handler(lambda: ticks.append(1), 100)
            for after in (0, 4000, 9900):
                ticks.clear()
                args.after = after
                page = lookup(db, args, '"ledger"')
                self.assertEqual(page["next_after"], after + 4)
                self.assertLess(len(ticks), 50)
            ticks.clear()
            db.execute("SELECT rowid FROM evidence WHERE evidence MATCH 'ledger' ORDER BY rowid LIMIT 5 OFFSET 9900").fetchall()
            self.assertGreater(len(ticks), 100)

    def test_near_respects_gap_order_field_and_filters(self):
        self.load("notes", "Éva Oak\nOak Éva\nOak near Éva\nÉva one two Oak".encode(), "village")

        def lines(*flags):
            found = self.cli("search", "--local", "Eva Oak", *flags)
            return {h["locator"] for h in found["hits"]}
        self.assertEqual(lines("--phrase"), {"line 1"})
        self.assertEqual(lines("--near", "0"), {"line 1", "line 2"})
        self.assertEqual(lines("--near", "1"), {"line 1", "line 2", "line 3"})
        self.assertEqual(lines("--near", "2"), {f"line {n}" for n in range(1, 5)})
        result = self.cli("search-many", "--local", "--near", "1", doc=["Eva Oak"])
        self.assertEqual(result, [self.cli("search", "--local", "Eva Oak", "--near", "1")])
        self.cli("search", "--local", "Eva", "--near", "0", ok=False)
        for options in [["--near", "0", "--phrase"], ["--near", "51"], ["--near", "-1"]]:
            self.cli("search-many", "--local", *options, doc=["Eva Oak"], ok=False)

    def test_near_never_crosses_title_and_body(self):
        self.cli("add", "sample", doc={"hits": [
            dict(url="https://example.org/register", title="Eva", snippet="Oak")]})
        self.assertEqual(len(self.cli("search", "Eva Oak")["hits"]), 1)
        self.assertFalse(self.cli("search", "Eva Oak", "--near", "50")["hits"])

    def test_stream_observes_refresh_and_rechecks_index(self):
        self.load("notes", b"Oak near Eva", "village")
        self.load("csv", b"entry\n\"Oak near\nEva\"\n", "register")
        self.load("gedcom", "0 HEAD\n0 @I9666@ INDI\n1 NAME Léonore Miraflores\n0 TRLR".encode())
        code = """import runpy,sys,signal
if hasattr(signal, "alarm"): signal.alarm(15)
def audit(event, args):
    if event.startswith('socket.'): raise AssertionError(event)
sys.addaudithook(audit)
sys.argv=sys.argv[1:]
runpy.run_path(sys.argv[0], run_name='__main__')"""
        with subprocess.Popen([sys.executable, "-I", "-c", code, tool, "--db", self.db, "search-stream"],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            def ask(data):
                proc.stdin.write((data if isinstance(data, bytes) else json.dumps(data).encode()) + b"\n")
                proc.stdin.flush()
                line = proc.stdout.readline()
                self.assertTrue(line.endswith(b"\n") and len(line) <= 16384)
                return json.loads(line)
            try:
                self.load("pages", b"lunar\nsurface", "book")
                ref = ask({"query": "lunar surface", "source": "pages"})["hits"][0]["page_ref"]
                for bad in [{"page_ref": None}, {"page_ref": "secretvalue"}, {"page_ref": ref, "query": "lunar"}]:
                    self.assertEqual(ask(bad), {"error": "invalid_request"})
                self.assertEqual(ask({"page_ref": ref}), self.cli("show-page", ref))
                self.load("pages", b"updated", "book")
                self.assertIsNone(ask({"page_ref": ref})["record"])
                query = dict(query="Eva Oak", near=1, batch="village", source="notes", limit=1)
                self.assertEqual(ask(query)["hits"][0]["locator"], "line 1")
                self.assertFalse(ask(dict(query, near=0))["hits"])
                for raw in (b'{"query":"secretvalue","phrase":1}', b'{"query":"secretvalue","near":1}'):
                    self.assertEqual(ask(raw), {"error":"invalid_request"})
                self.assertEqual(ask(dict(query="Oak Eva", source="csv", near=1))["hits"][0]["locator"], "lines 2-3")
                self.assertEqual(ask(dict(query="Léonore Miraflores", phrase=True))["hits"][0]["locator"], "@I9666@")
                with closing(sqlite3.connect(self.db, timeout=0)) as writer:
                    writer.execute("BEGIN EXCLUSIVE")
                    writer.rollback()
                self.abort_on_fail()
                self.load("notes", b"inserted\nfail", "village", ok=False)
                self.assertEqual(len(ask(query)["hits"]), 1)
                self.assertFalse(ask({"query":"inserted"})["hits"])
                self.load("notes", b"Pine", "village")
                self.assertEqual(ask(query)["hits"], [])
                self.assertEqual(ask({"query":"Pine"}), self.cli("search", "--local", "Pine"))
                if os.name == "posix":
                    self.db.chmod(0o644)
                    self.assertEqual(ask({"query":"Pine"}), {"error":"index_unavailable"})
                    self.assertEqual(ask({"page_ref": ref}), {"error":"index_unavailable"})
                    self.db.chmod(0o600)
                self.assertTrue(ask({"query":"Pine"})["hits"])
                self.db.rename(self.db.with_name("saved.db"))
                self.cli("add", "sample", doc=clip)
                self.assertEqual(ask({"query":"piano"}), {"error":"index_unavailable"})
                self.assertEqual(ask({"page_ref": ref}), {"error":"index_unavailable"})
            finally:
                proc.stdin.close()
                status = proc.wait(timeout=5)
            self.assertEqual((status, proc.stdout.read(), proc.stderr.read()), (0, b"", b""))

    def test_stream_requires_pipe(self):
        self.load("notes", b"Oak")
        cmd = [sys.executable, "-I", tool, "--db", self.db, "search-stream"]
        with tempfile.TemporaryFile() as data:
            data.write(b'{"query":"Oak"}\n')
            data.seek(0)
            result = subprocess.run(cmd, stdin=data, capture_output=True, timeout=5)
        self.assertEqual((result.returncode, result.stdout), (1, b""))
        self.assertTrue(result.stderr.startswith(b"Check the LSS response"))

    @unittest.skipUnless(os.name == "posix", "rename an open working directory")
    def test_stream_pins_relative_path_at_startup(self):
        original = self.db.parent / "records"
        moved = self.db.parent / "moved"
        original.mkdir()
        self.db = original / self.db.name
        self.load("notes", b"Oak")
        cmd = [sys.executable, "-I", tool.absolute(), "--db", self.db.name, "search-stream"]
        with subprocess.Popen(cmd, cwd=original, stdin=-1, stdout=-1, stderr=-1) as proc:
            def probe():
                proc.stdin.write(b'{"query":"Oak"}\n')
                proc.stdin.flush()
                return json.loads(proc.stdout.readline())
            self.assertTrue(probe()["hits"])
            original.rename(moved)
            self.assertEqual(probe(), {"error":"index_unavailable"})
            moved.rename(original)
            self.assertTrue(probe()["hits"])
            self.assertEqual(proc.communicate(timeout=5), (b"", b""))
            self.assertEqual(proc.returncode, 0)

    def test_stream_rejects_full_line_without_waiting_for_eof(self):
        cmd = [sys.executable, "-I", tool, "--db", self.db, "search-stream"]
        with subprocess.Popen(cmd, stdin=-1, stdout=-1, stderr=-1) as proc:
            proc.stdin.write(b'{"query":"secretvalue"}'.ljust(4096))
            proc.stdin.flush()
            try:
                self.assertEqual(proc.wait(timeout=5), 1)
            finally:
                if proc.poll() is None:
                    proc.kill()
            self.assertEqual(proc.stdout.read(), b"")
            self.assertNotIn(b"secretvalue", proc.stderr.read())

    def test_stream_invalid_input_and_frame_boundaries(self):
        self.load("notes", b"Oak Street")
        cmd = [sys.executable, "-I", tool, "--db", self.db, "search-stream"]
        bad = [b'\xff', b'{"query":"first","query":"secretvalue"}', b'{"query":NaN}', b'',
               b'['*1500 + b']'*1500, b'{"query":"\\ud800"}', b"null", b"{}"]
        for opt in [dict(batch=False), dict(batch=""), dict(query=[]), dict(query=""), dict(limit=True),
                    dict(phrase=1), dict(near=True), dict(near=0, phrase=True), dict(source="web"),
                    dict(source=None), dict(near=None), dict(batch="../secretvalue"), dict(db="secretvalue")]:
            bad.append(json.dumps({"query":"Oak Street", **opt}).encode())
        final = b'{"query":"Oak"}'.ljust(4095) + b'\n'
        def run(data):
            return subprocess.run(cmd, input=data, capture_output=True, timeout=5)
        response = run(b"\n".join(bad) + b"\n" + final)
        self.assertEqual((response.returncode, response.stderr), (0, b""))
        replies = list(map(json.loads, response.stdout.splitlines()))
        self.assertEqual(replies[:-1], [{"error":"invalid_request"}] * len(bad))
        self.assertEqual(len(replies[-1]["hits"]), 1)
        for bad_frame in (final[:-1], b' ' + final + final, b'x'*5000 + final):
            r = run(bad_frame)
            self.assertEqual((r.returncode, r.stdout), (1, b""))
            self.assertTrue(r.stderr.startswith(b"Check the LSS response"))

    def test_many_runs_identical_expressions_once(self):
        import io
        import runpy
        from unittest.mock import Mock, patch
        self.load("notes", b"oak tree")
        main = runpy.run_path(str(tool))["main"]
        spy = Mock(wraps=main.__globals__["lookup"])
        with (
            patch.object(sys, "argv", [str(tool), "--db", str(self.db), "search-many", "--local"]),
            patch.object(sys, "stdin", io.TextIOWrapper(io.BytesIO(b'["oak","pine","oak!","pine"]'))),
            patch.object(sys, "stdout", io.TextIOWrapper(io.BytesIO())) as output,
            patch.dict(main.__globals__, lookup=spy),
        ):
            main()
            lines = output.buffer.getvalue().splitlines()
        self.assertEqual(spy.call_count, 2)
        self.assertEqual(len(lines), 4)
        self.assertEqual(lines[:2], lines[2:])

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
