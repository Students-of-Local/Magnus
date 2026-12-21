"""Opt-in public domain retrieval smoke test. Run with --live after ./check.sh."""
import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time
from urllib.parse import urlsplit

CASES = [
    ("Rust programming language", "rust-lang.org"),
    ("Apollo 11 mission history", "nasa.gov"),
    ("SQLite window functions", "sqlite.org"),
    ("NASA earthdata ocean temperature dataset", "nasa.gov"),
    ("Python asyncio TaskGroup", "python.org"),
    ("World Bank population data", "worldbank.org"),
    ("東京国立博物館", "tnm.jp"),
    ("Museo Nacional del Prado", "museodelprado.es"),
    ("CERN Large Hadron Collider", "cern"),
    ("Library of Congress American Memory", "loc.gov"),
]


def measure(binary, home, query, domain):
    start = time.monotonic()
    run = subprocess.run(
        [binary, "search", "--no-cache", "--json", "--sources", "builtin:frontier",
         "--limit", "5", "--", query],
        env=dict(os.environ, HOME=home, XDG_CONFIG_HOME=home, LSS_CONFIG=str(Path(home) / "config.toml")),
        capture_output=True, timeout=15, check=True,
    )
    elapsed = round((time.monotonic() - start) * 1000)
    data = json.loads(run.stdout)
    hosts = [urlsplit(hit["url"]).hostname or "" for hit in data["hits"][:5]]
    rank = next((i for i, h in enumerate(hosts, 1) if h == domain or h.endswith("." + domain)), None)
    return dict(query=query, domain=domain, rank=rank, ms=elapsed,
                failed=[d["source"] for d in data["diagnostics"] if not d["ok"]])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--live", action="store_true", required=True, help="send the ten public queries")
    parser.add_argument("--binary", default="target/debug/lss")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as home:
        rows = [measure(args.binary, home, *case) for case in CASES]
    print(json.dumps(dict(results=rows, found=sum(bool(row["rank"]) for row in rows),
                          median_ms=statistics.median(row["ms"] for row in rows)), ensure_ascii=False))
