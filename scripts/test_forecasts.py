"""Offline regression cases for matched forecast records."""

from datetime import datetime, timezone
import json
from pathlib import Path
import runpy
import subprocess
import sys
import unittest

SCRIPT = Path(__file__).with_name("lss-forecasts")
lib = runpy.run_path(str(SCRIPT))
now = datetime(2025, 1, 5, tzinfo=timezone.utc)


def row(name="a", event="e", p=0.2, **overrides):
    entry = dict(
        analyst=name,
        event=event,
        p=p,
        outcome=1,
        issued="2025-01-01T00:00:00Z",
        deadline="2025-01-02T00:00:00Z",
        resolved="2025-01-03T00:00:00Z",
        forecast_url="https://example.org/q/" + name,
        result_url="https://example.org/results",
    )
    return entry | overrides


def archive(rows):
    return b"".join(json.dumps(r, separators=(",", ":")).encode() + b"\n" for r in rows)


def run(raw, who=None):
    return json.loads(lib["compare"](raw, who, now))


class Compare(unittest.TestCase):
    def test_exact_ranking(self):
        records = [
            row("b", "e", 0.7),
            row("a", "e", 0.9),
            row("b", "f", 0.9),
            row("a", "f", 0.7),
            row("c", "e", 0.6),
            row("c", "f", 0.6),
        ]
        report = run(archive(records), "b")
        self.assertEqual(report, run(archive(reversed(records)), "b"))
        self.assertEqual([r["rank"] for r in report["analysts"]], [1, 1, 3])
        self.assertEqual(report["analysts"][0]["brier"], 0.05)
        self.assertEqual(report["evidence"][1]["forecast_url"], records[2]["forecast_url"])
        close = run(archive([row("b", p=1), row("a", p=0.999999)]))
        self.assertEqual([r["rank"] for r in close["analysts"]], [1, 2])
        self.assertEqual(close["analysts"][1]["squared_error_sum"], 1)
        no = run(archive([row("a", p=0.9, outcome=0), row("b", p=0.2, outcome=0)]))
        self.assertEqual(no["denominator"], 10**12)
        self.assertEqual(
            [(h["analyst"], h["squared_error_sum"]) for h in no["analysts"]],
            [("b", 4 * 10**10), ("a", 81 * 10**10)],
        )

    def test_mismatch(self):
        rows = [row(), row("b")]
        for bad in [
            rows[:1],
            rows + [row()],
            rows + [row("b", "f")],
            *[
                [row(), row("b", **kw)]
                for kw in [
                    dict(outcome=0),
                    dict(result_url="https://example.org/other"),
                    dict(resolved="2025-01-04T00:00:00Z"),
                    dict(deadline="2025-01-02T12:00:00Z"),
                ]
            ],
        ]:
            with self.assertRaises(ValueError):
                run(archive(bad))
        with self.assertRaises(ValueError):
            run(archive(rows), "absent")

    def test_timing(self):
        def evaluate(
            issued="2025-01-02T23:59:59Z", deadline="2025-01-03T00:00:00Z", resolved="2025-01-03T00:00:00Z"
        ):
            return run(archive(row(a, issued=issued, deadline=deadline, resolved=resolved) for a in "ab"))

        self.assertEqual(evaluate()["events"], 1)
        self.assertEqual(
            evaluate(issued="2025-01-02T00:00:00Z", deadline="2025-01-02T00:00:00Z")["events"], 1
        )
        for bad in [
            dict(issued="2025-01-03T00:00:00Z"),
            dict(issued="2025-01-03T00:00:01Z"),
            dict(issued="2025-01-01T00:00:00Z", deadline="2025-01-04T00:00:00Z"),
            dict(issued="2025-01-03T00:00:01Z", deadline="2025-01-04T00:00:00Z"),
            dict(issued="2025-01-01"),
            dict(resolved="2025-01-06T00:00:00Z"),
            dict(deadline="2025-01-02T23:59:58Z"),
        ]:
            with self.assertRaises(ValueError):
                evaluate(**bad)

    def test_hostile(self):
        bad_rows = [row(p=p) for p in ("0.1", True, 1.01, -1, 0.1234567, float("nan"), float("inf"))]
        bad_rows += [
            row(forecast_url=url)
            for url in (
                "file:///path",
                "https://a@host.net",
                "https://localhost/foo",
                "https://127.0.0.1",
                "https://[::1]/",
                "https://a.test/%tt",
            )
        ]
        for bad in bad_rows + [row(outcome=True), row(outcome=1.0), row(event=0.3)]:
            with self.assertRaises(ValueError):
                run(archive([bad, row("b")]))
        for suffix in ("test", "example"):
            for key in ("forecast_url", "result_url"):
                with self.assertRaises(ValueError):
                    run(archive(row(a, **{key: "https://archive." + suffix + "/page"}) for a in ("a", "b")))
        for invalid in [b"{", b"\xff", archive([row(), row("b")]).replace(b'"p":', b'"p":0,"p":')]:
            with self.assertRaises(ValueError):
                run(invalid)

    def test_limits(self):
        def panel(a, b):
            return archive(row(str(i), str(j)) for i in range(a) for j in range(b))

        raw = panel(16, 128)
        self.assertEqual(run(raw)["events"], 128)
        self.assertEqual(len(run(panel(64, 1))["analysts"]), 64)
        padded = panel(2, 1).rstrip().ljust(lib["LIMIT"])
        self.assertEqual(run(padded)["events"], 1)
        for extra in [raw + archive([row()]), panel(2, 129), panel(65, 1), panel(41, 50), padded + b" "]:
            with self.assertRaises(ValueError):
                run(extra)
        limit = lib["OUTPUT"]
        self.assertEqual(len(lib["encode"]('"' + ("a" * (limit - 5)))), limit)
        with self.assertRaises(ValueError):
            lib["encode"]('"' + ("a" * (limit - 4)))

    def test_pipe(self):
        for data, rc in [(archive([row(), row("b")]), 0), (b"private-example", 1)]:
            r = subprocess.run(
                [sys.executable, "-I", SCRIPT, "a"], input=data, capture_output=True, timeout=10
            )
            self.assertEqual(r.returncode, rc)
            if rc:
                self.assertEqual(r.stdout, b"")
                self.assertNotIn(data, r.stderr)
            else:
                self.assertEqual(json.loads(r.stdout)["selected"], "a")


if __name__ == "__main__":
    unittest.main()
