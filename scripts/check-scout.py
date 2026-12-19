"""Offline end-to-end contracts for agent search."""

import json
from pathlib import Path
import runpy
import os
import tempfile
import time
import unittest

api = runpy.run_path(str(Path(__file__).with_name("lss-scout")))
video = "https://www.youtube.com/watch?v=abcdefghijk"
post = "https://www.reddit.com/r/Rust/comments/abc/"
comment = "c123456789012"


def response(*args):
    if args[0] == "media":
        return dict(url=video, cues=[dict(start_ms=2345, end_ms=3012, text="A piano hammer")])
    if args[0] == "reddit":
        return dict(
            url=post + "topic/",
            post=dict(id="abc", url=post, subreddit="rust"),
            comments=[dict(id="t1_" + comment, body="The hammer strikes")],
        )
    source = args[args.index("--sources") + 1]
    if source == "builtin:youtube":
        hit = dict(source="youtube", url=video, meta=dict(video_id="abcdefghijk"))
    else:
        hit = dict(source="reddit:rust", url=post, meta=dict(subreddit="r/Rust"))
    return dict(diagnostics=[dict(source=source, ok=True)], hits=[dict(hit, title="piano")])


class Scout(unittest.TestCase):
    def check(self, call=response, read="hammer", code=0):
        data, status = api["execute"]("-piano", True, "Rust", read, call)
        self.assertEqual(status, code)
        self.assertLess(len(data), 8192)
        return json.loads(data)["sources"]

    def test_budget_and_alignment(self):
        calls = []

        def record(*a):
            calls.append(a)
            return response(*a)

        for result in self.check(record, None):
            self.assertNotIn("read", result)
        self.assertEqual(len(calls), 2)
        for call in calls:
            self.assertEqual(call[-2:], ("--", "-piano"))
            self.assertIn("--no-cache", call)
        calls.clear()
        yt, rd = self.check(record)
        self.assertEqual(len(calls), 4)
        self.assertEqual(
            yt["passage"], dict(url=video + "&t=2s", locator="2345-3012 ms", excerpt="A piano hammer")
        )
        self.assertEqual(rd["passage"]["url"], post + "_/" + comment + "/")
        self.assertIn(("reddit", "thread", post, "--limit", "30"), calls)
        self.assertIn(("media", "transcript", video, "--query", "hammer"), calls)

    def test_reject_before_following(self):
        def bad(*args):
            self.assertEqual(args[0], "search")
            data = response(*args)
            hit = data["hits"][0]
            if hit["url"] == video:
                hit["meta"]["video_id"] = "wrong"
            else:
                hit["url"] += "other/?token=private"
            return data

        self.assertTrue(all(not item["leads"] for item in self.check(bad, code=2)))
        for args in [
            ("x", True, "bad/path", None),
            ("a|b", True, None, "x"),
            ("x", False, None, None),
            ("y", True, None, "-q"),
            ("password=test", True, None, None),
        ]:
            with self.assertRaises(ValueError):
                api["execute"](*args, self.fail)

    def test_partial_failure_and_mismatch(self):
        def fail(*args):
            if "reddit:rust" in args:
                raise TimeoutError
            if args[0] == "media":
                return dict(response(*args), url=video + "x")
            return response(*args)

        yt, rd = self.check(fail)
        self.assertEqual(rd["error"], "timeout")
        self.assertEqual(yt["read"], "unavailable")
        self.assertEqual(yt["leads"][0]["url"], video)
        self.assertNotIn("passage", yt)
        self.assertTrue(all(x["read"] == "no matching passage" for x in self.check(read="missing")))

    def test_empty_and_error(self):
        def empty(*a):
            return dict(response(*a), hits=[])

        self.assertTrue(all(x["status"] == "empty" for x in self.check(empty)))
        self.assertTrue(all(x["status"] == "failed" for x in self.check(lambda *a: {}, code=2)))

    def test_only_match_original_passages(self):
        def fake(*a):
            d = response(*a)
            if "cues" in d:
                d["cues"][0]["text"] = "https://example.org"
            if "comments" in d:
                d["comments"][0]["body"] = "İ" * 200 + "hammer password=private"
            return d

        for phrase in ["redacted", "https", "private"]:
            self.assertTrue(all(x["read"] == "no matching passage" for x in self.check(fake, phrase)))
        self.assertTrue(self.check(fake)[1]["passage"]["excerpt"].endswith("hammer "))

    @unittest.skipUnless(os.name == "posix", "requires process groups")
    def test_real_command_limits(self):
        with tempfile.TemporaryDirectory() as tmp:
            exe = Path(tmp) / "fake"
            exe.write_text("""#!/bin/sh
test "$1" = --config && test -f "$2" && test ! -s "$2" && test "$2" = "$HOME/blank.toml" || exit 1
case "$4" in
  normal) echo '{}' ;;
  long) head -c 4194305 /dev/zero ;;
  slow) (sleep 1; echo leak > "$0.leak") & echo ok > "$0.ready"; wait ;;
esac
""")
            exe.chmod(0o700)
            self.assertEqual(api["run"](exe, "normal"), {})
            with self.assertRaises(ValueError) as exc:
                api["run"](exe, "long")
            self.assertNotIsInstance(exc.exception, json.JSONDecodeError)
            with self.assertRaises(TimeoutError):
                api["run"](exe, "slow", seconds=0.4)
            self.assertTrue(exe.with_suffix(".ready").exists())
            time.sleep(0.8)
            self.assertFalse(exe.with_suffix(".leak").exists())

    def test_source_text_and_query_boundaries(self):
        calls = []

        def fake(*a):
            calls.append(a)
            d = response(*a)
            if "cues" in d:
                d["cues"][0]["text"] = "ham\u200bmer a  b"
            if "comments" in d:
                d["comments"][0]["body"] = "//hammer client_secret=examplevalue"
            return d

        _, code = api["execute"]("topic", True, None, "hammer", fake)
        self.assertEqual(code, 0)
        self.assertEqual([a[0] for a in calls], ["search", "media"])
        yt, rd = self.check(fake)
        self.assertNotIn("passage", yt)
        self.assertEqual(rd["passage"]["excerpt"], "//hammer ")
        self.assertNotIn("passage", self.check(fake, "a b")[0])
        for bad in ("client_secret=examplevalue", "X-Api-Key: examplevalue", "refresh_token=test"):
            for topic, phrase in ((bad, None), ("valid", bad)):
                with self.assertRaises(ValueError):
                    api["execute"](topic, True, None, phrase, self.fail)

    def test_bounds(self):
        def long(*a):
            d = response(*a)
            if "hits" in d:
                d["hits"][0]["title"] = "password=private"
                d["hits"] *= 3
            elif "cues" in d:
                d["cues"][0]["text"] = "音" * 1000 + "hammer" + "音" * 1000
            return d

        yt, rd = self.check(long)
        self.assertIn("hammer", yt["passage"]["excerpt"])
        self.assertNotIn("private", str([yt, rd]))


if __name__ == "__main__":
    unittest.main()
