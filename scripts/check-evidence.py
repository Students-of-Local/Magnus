"""Offline CLI regression tests. All content and IDs are synthetic."""

import json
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
            input=json.dumps(doc).encode(),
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
