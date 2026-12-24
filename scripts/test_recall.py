"""Deterministic, offline retrieval checks."""
import argparse
import io
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).with_name("eval-recall.py")
api = runpy.run_path(str(SCRIPT))
CASE = api["CASES"][0]
URL = "https://arxiv.org/abs/1706.03762"
HIT = dict(url=URL, snippet="The TRANSFORMER uses attention-mechanisms.")
EMPTY = dict(query=CASE[0], elapsed_ms=11, diagnostics=[], hits=[])


class Recall(unittest.TestCase):
    def test_identity(self):
        def score(url):
            return api["score"](CASE, dict(EMPTY, hits=[dict(HIT, url=url)]))["status"]
        for path in ("abs/1706.03762", "pdf/1706.03762v7.pdf", "html/1706.03762v1#sec"):
            self.assertEqual(score("http://arxiv.org/" + path), "complete")
        for url in (URL.replace("/abs/", "/pdf/") + ".pdf/", URL + "0", URL + ".pdf", URL + "/other", URL.replace(".org", ".org.evil"),
                    URL.replace("arxiv", "arxıv"), URL.replace("1706", "1707") + "?id=1706.03762", URL.replace("//", "//user@")):
            self.assertEqual(score(url), "wrong")

    def test_attribution(self):
        wrong = dict(HIT, url=URL + "9")
        partial = dict(HIT, snippet="Transformer attention mechanismsX", meta={"highlights": ["attention mechanisms"]})
        hit = dict(partial, meta={"highlights": [HIT["snippet"]]})
        for hits, expected in (([wrong] * 5 + [hit], (None, None)), ([wrong, partial], (2, None)),
                               ([wrong, partial, hit], (2, 3))):
            r = api["score"](CASE, dict(EMPTY, hits=hits))
            self.assertEqual((r["rank"], r["passage_rank"]), expected)

    def test_live_requires_full_option(self):
        for option in ("--l", "--li", "--liv"):
            with patch("sys.argv", [str(SCRIPT), option]), patch("sys.stderr", io.StringIO()), \
                    patch("subprocess.run", side_effect=AssertionError("unexpected live search")) as run:
                with self.assertRaises(SystemExit) as err:
                    api["main"]()
                self.assertEqual(err.exception.code, 2)
                run.assert_not_called()

    def test_domain_operators_block_the_entire_batch(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "cases"
            argv = [str(SCRIPT), "--live", "--cases", str(path)]
            for query in ("SiTe:example.org topic", "topic site:example.org/p", "topic -SITE:arxiv.org"):
                path.write_text(json.dumps([CASE, [query, *CASE[1:]]]))
                with patch("sys.argv", argv), patch("sys.stderr", io.StringIO()), \
                        patch("subprocess.run", side_effect=AssertionError("unexpected search")) as run:
                    with self.assertRaises(SystemExit) as err:
                        api["main"]()
                    self.assertEqual(err.exception.code, 2)
                    run.assert_not_called()
            api["validate"]([["website: data", *CASE[1:]]])

    def test_timeout(self):
        with patch("subprocess.run", side_effect=subprocess.TimeoutExpired([], 15)) as run:
            result = api["live"](CASE, "lss", "arxiv", "/scratch")
        self.assertEqual(result["status"], "timeout")
        self.assertEqual(set(run.call_args.kwargs["env"]), {"HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "LSS_CONFIG"})
        self.assertIn("--no-cache", run.call_args.args[0])

    def test_outage_and_empty_are_distinct(self):
        for ok, status in [(True, "empty"), (False, "unavailable")]:
            raw = json.dumps(dict(EMPTY, diagnostics=[dict(ok=ok)])).encode()
            with patch("subprocess.run", return_value=subprocess.CompletedProcess([], 0, stdout=raw)):
                self.assertEqual(api["live"](CASE, "lss", "arxiv", "/scratch")["status"], status)

    def test_invalid_live_output_is_a_miss_and_stays_private(self):
        for raw in (b'{"hits": [], "hits": ["private"]}', b'{"error":"private"}', b'private'):
            run = subprocess.CompletedProcess([], 0, stdout=raw, stderr=b"private")
            with patch("subprocess.run", return_value=run):
                row = api["live"](CASE, "lss", "arxiv", "/scratch")
            self.assertEqual(row["status"], "invalid")
            self.assertNotIn("private", json.dumps(row))

    def test_reject_bad_baseline_before_live_search(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            args = argparse.Namespace(cases=p / "cases", sources="arxiv", baseline=p / "baseline",
                                      binary=p / "lss", replay=None, max_p95_ms=None)
            args.cases.write_text(json.dumps([CASE]))
            old = api["score"](CASE, dict(EMPTY, hits=[HIT]))
            base = dict(cases=[CASE], sources="arxiv", results=[old])
            for bad in (dict(base, sources="web,arxiv"), dict(base, results=[]),
                        dict(base, results=[dict(old, rank=None)]),
                        dict(base, results=[dict(old, status="empty")]),
                        dict(base, results=[dict(old, failed_sources=False)])):
                args.baseline.write_text(json.dumps(bad))
                with patch("subprocess.run", side_effect=OSError) as run:
                    with self.assertRaises(ValueError):
                        api["evaluate"](args)
                    run.assert_not_called()

    def test_replay_and_gate(self):
        with tempfile.TemporaryDirectory() as home:
            root = Path(home)
            def write(name, value):
                (root / name).write_text(json.dumps(value))
            def run(code, *args):
                p = subprocess.run([sys.executable, "-I", SCRIPT.resolve(), "--cases", "cases",
                                    "--replay", "data", *args], cwd=root, capture_output=True)
                self.assertEqual(p.returncode, code, p.stderr)
                return json.loads(p.stdout) if p.stdout else None
            second = ["alias", *CASE[1:]]
            write("cases", [CASE, second])
            match = dict(EMPTY, hits=[dict(HIT, url=URL + "9"), HIT])
            records = [match, dict(EMPTY, query="alias", elapsed_ms=21)]
            data = dict(sources="arxiv", results=records)
            for bad in ('"sources":"web,arxiv"', '"junk":NaN'):
                (root / "data").write_text("{" + bad + "," + json.dumps(data)[1:])
                run(2)
            write("data", data)
            base = run(0)
            self.assertEqual((base["mrr_at_5"], base["recall_at_5"], base["passage_at_5"]), (.25, .5, .5))
            self.assertEqual((base["median_ms"], base["p95_ms"], base["counts"]["empty"]), (16, 21, 1))
            outage = dict(EMPTY, diagnostics=[dict(ok=False)])
            write("data", dict(data, results=[outage, records[1]]))
            failed = run(1)
            self.assertEqual(failed["counts"], {"unavailable": 1, "empty": 1})
            self.assertEqual(failed["results"][0]["failed_sources"], 1)
            write("data", data)
            write("base", base)
            gate = ("--baseline", "base")
            self.assertEqual(run(0, *gate), base)
            run(1, "--max-p95-ms", "20")
            run(2, "--sources", "web,arxiv")
            for changed in ([CASE[0], "1406.2661", CASE[2]], [*CASE[:2], ["different"]]):
                write("cases", [changed, second])
                run(2, *gate)
            write("cases", [CASE, second])
            for altered in (dict(data, sources="web,arxiv"), dict(data, extra=[]), dict(data, results=[match]),
                            dict(data, results=records[::-1]), dict(data, results=[match, match])):
                write("data", altered)
                run(2, *gate)
            for invalid in (dict(match, failure="timeout"), dict(match, elapsed_ms=True), dict(match, hits=None)):
                write("data", dict(data, results=[invalid, records[1]]))
                run(2)
            for row in (dict(match, hits=[dict(HIT, snippet="")]), dict(match, diagnostics=[dict(ok=False)]),
                        dict(match, hits=[*match["hits"][:1], *match["hits"]]), EMPTY):
                write("data", dict(data, results=[row, records[1]]))
                run(1, *gate)
            records[0] = dict(query=CASE[0], failure="timeout", elapsed_ms=15000)
            write("data", data)
            self.assertEqual(run(1)["counts"], {"timeout": 1, "empty": 1})


if __name__ == "__main__":
    unittest.main()
