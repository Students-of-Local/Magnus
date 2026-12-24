"""Evaluate exact paper retrieval and text coverage. See docs/eval-recall.md."""
import argparse
from collections import Counter
import json
import math
from pathlib import Path
import re
from statistics import median
import subprocess
import tempfile
import time

CASES = [
    ["Attention Is All You Need", "1706.03762", ["Transformer", "attention mechanisms"]],
    ["Language Models are Few-Shot Learners", "2005.14165", ["fine tuning", "task agnostic"]],
    ["A Neural Algorithm of Artistic Style", "1508.06576", ["content and style", "visual perception"]],
    ["Deep Residual Learning for Image Recognition", "1512.03385", ["residual functions", "layer inputs"]],
    ["Generative Adversarial Nets", "1406.2661", ["data distribution", "discriminative model"]],
    ["Adam: A Method for Stochastic Optimization", "1412.6980", ["adaptive estimates", "moments"]],
    ["BERT Devlin bidirectional transformers", "1810.04805", ["unlabeled text", "right context"]],
    ["Batch normalization Ioffe Szegedy", "1502.03167", ["covariate shift", "layer inputs"]],
    ["Kingma Welling variational autoencoder", "1312.6114", ["latent variables", "variational inference"]],
    ["Faster R-CNN region proposals", "1506.01497", ["region proposal network", "convolutional features"]],
]
SOURCES = ("web,arxiv", "builtin:frontier", "arxiv")
ID = r"[0-9]{2}(?:0[1-9]|1[0-2])\.[0-9]{4,5}"
PAPER = re.compile(rf"(?ai:https?://arxiv\.org)/(abs|pdf|html)/({ID})(?:v[1-9][0-9]*)?(?:(\.pdf)|/)?(?:[?#]\S*)?")
FAILURES = ("timeout", "process", "invalid")
ERROR_STATES = (*FAILURES, "unavailable")
BAD_DATA = (TypeError, ValueError, KeyError, AttributeError, RecursionError)


def require(condition):
    if not condition:
        raise ValueError


def decode(raw):
    def unique(pairs):
        obj = dict(pairs)
        require(len(obj) == len(pairs))
        return obj

    def invalid_number(_):
        raise ValueError

    return json.loads(raw, object_pairs_hook=unique, parse_constant=invalid_number)


def words(text):
    return " ".join(re.findall(r"[^\W_]+", text.casefold()))


def validate(cases):
    require(isinstance(cases, list) and cases)
    seen = set()
    for case in cases:
        require(isinstance(case, list))
        query, paper, terms = case
        require(query.strip() and query.isprintable() and "\0" not in query and query not in seen and re.fullmatch(ID, paper))
        require(not any(t.lower().startswith(("site:", "-site:")) for t in query.split()))
        require(isinstance(terms, list) and terms and all(words(t) for t in terms))
        seen.add(query)


def score(case, record):
    query, paper, terms = case
    ms = record["elapsed_ms"]
    require(record["query"] == query and type(ms) is int and 0 <= ms < 2**64)
    row = dict(query=query, ms=ms, rank=None, passage_rank=None, failed_sources=0)
    if "failure" in record:
        require(set(record) == {"query", "elapsed_ms", "failure"} and record["failure"] in FAILURES)
        return dict(row, status=record["failure"])
    hits, diagnostics = record["hits"], record["diagnostics"]
    require(isinstance(hits, list) and isinstance(diagnostics, list))
    require(all(type(d["ok"]) is bool for d in diagnostics))
    row["failed_sources"] = sum(not d["ok"] for d in diagnostics)
    if not hits and diagnostics and row["failed_sources"] == len(diagnostics):
        return dict(row, status="unavailable")
    status = "wrong" if hits else "empty"
    for rank, hit in enumerate(hits, 1):
        match = PAPER.fullmatch(hit["url"])
        highlights = hit.get("meta", {}).get("highlights", [])
        require(isinstance(highlights, list))
        excerpts = [hit["snippet"], *highlights]
        require(all(isinstance(s, str) for s in excerpts))
        if rank > 5 or not match or match[2] != paper or (match[3] and match[1] != "pdf"):
            continue
        if not row["rank"]:
            row.update(rank=rank)
            status = "incomplete"
        for excerpt in excerpts:
            text = f" {words(excerpt)} "
            if not row["passage_rank"] and all(f" {words(t)} " in text for t in terms):
                row.update(passage_rank=rank)
                status = "complete"
    return dict(row, status=status)


def live(case, binary, sources, home):
    cmd = [binary, "search", "--json", "--no-cache", "--sources", sources,
           "--include-domains", "arxiv.org", "--limit", "5", "--", case[0]]
    env = dict(HOME=home, XDG_CONFIG_HOME=home, XDG_CACHE_HOME=home, LSS_CONFIG=home + "/config.toml")
    start = time.monotonic()
    try:
        run = subprocess.run(cmd, env=env, cwd=home, capture_output=True, timeout=15, check=True)
        data = decode(run.stdout)
        require("failure" not in data)
        data["elapsed_ms"] = round((time.monotonic() - start) * 1000)
        return score(case, data)
    except subprocess.TimeoutExpired:
        failure = "timeout"
    except (OSError, subprocess.CalledProcessError):
        failure = "process"
    except BAD_DATA:
        failure = "invalid"
    return score(case, dict(query=case[0], elapsed_ms=round((time.monotonic() - start) * 1000), failure=failure))


def baseline(path, cases, sources):
    # Validate the entire comparison before a live query can leave this machine.
    base = decode(path.read_bytes())
    require(base["cases"] == cases and base["sources"] == sources)
    rows = base["results"]
    require(isinstance(rows, list))
    for case, row in zip(cases, rows, strict=True):
        require(row["query"] == case[0] and type(row["ms"]) is int and 0 <= row["ms"] < 2**64)
        require(type(row["failed_sources"]) is int and row["failed_sources"] >= 0)
        rank, passage = row["rank"], row["passage_rank"]
        for value in (rank, passage):
            require(value is None or type(value) is int and 1 <= value <= 5)
        require((rank or 6) <= (passage or 6))
        if rank:
            require(row["status"] == ("complete" if passage else "incomplete"))
        else:
            require(row["status"] in ("wrong", "empty", *ERROR_STATES))
            require(row["status"] != "unavailable" or row["failed_sources"] > 0)
    return rows


def evaluate(args):
    cases = decode(args.cases.read_bytes()) if args.cases else CASES
    validate(cases)
    require(args.max_p95_ms is None or args.max_p95_ms >= 0)
    if args.replay:
        data = decode(args.replay.read_bytes())
        require(set(data) == {"sources", "results"})
        sources, records = data["sources"], data["results"]
        require(sources in SOURCES and args.sources in (None, sources) and isinstance(records, list))
    else:
        sources = args.sources or SOURCES[0]
    previous = baseline(args.baseline, cases, sources) if args.baseline else None
    if args.replay:
        rows = [score(c, r) for c, r in zip(cases, records, strict=True)]
    else:
        rows = []
        with tempfile.TemporaryDirectory() as home:
            for case in cases:
                if rows:
                    time.sleep(3)
                rows.append(live(case, args.binary.resolve(), sources, home))
    n = len(rows)
    times = sorted(r["ms"] for r in rows)
    ranks = [r["rank"] for r in rows]
    p95 = times[math.ceil(n * .95) - 1]
    failures = [r["query"] for r in rows if r["status"] in ERROR_STATES]
    if previous is not None:
        for row, old in zip(rows, previous, strict=True):
            if (any((row[k] or 6) > (old[k] or 6) for k in ("rank", "passage_rank"))
                    or row["failed_sources"] > old["failed_sources"]):
                failures.append(row["query"])
    if args.max_p95_ms is not None and p95 > args.max_p95_ms:
        failures.append("p95_ms")
    return dict(cases=cases, sources=sources, results=rows, counts=Counter(r["status"] for r in rows),
                top1=ranks.count(1) / n, recall_at_5=sum(map(bool, ranks)) / n,
                mrr_at_5=sum(1 / r for r in ranks if r) / n,
                passage_at_5=sum(bool(r["passage_rank"]) for r in rows) / n,
                median_ms=median(times), p95_ms=p95, failures=sorted(set(failures)))


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--live", action="store_true", help="send public queries to the selected sources")
    mode.add_argument("--replay", type=Path)
    parser.add_argument("--cases", type=Path)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/lss"))
    parser.add_argument("--sources", choices=SOURCES)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--max-p95-ms", type=int)
    try:
        result = evaluate(parser.parse_args())
    except (*BAD_DATA, OSError):
        parser.error("invalid or mismatched cases, replay or baseline")
    print(json.dumps(result, sort_keys=True))
    return int(bool(result["failures"]))


if __name__ == "__main__":
    raise SystemExit(main())
