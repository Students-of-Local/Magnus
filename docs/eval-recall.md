# Evaluate paper retrieval

Use Python 3.11 or later. The test is offline. Only `--live` sends queries to public services.
Use public inputs only. Reports include all queries, expected IDs and phrases.
Live searches use an isolated home, no keys or cache, a 15 second timeout per query
and three seconds of rest between queries. Run one instance at a time.

```sh
python3 -I scripts/test_recall.py
python3 -I scripts/eval-recall.py --live > before.json
python3 -I scripts/eval-recall.py --live --baseline before.json --max-p95-ms 5000
```

The default uses `target/debug/lss search --sources web,arxiv --include-domains arxiv.org --limit 5`.
The evaluator checks the baseline cases, source setting and per-query scores before sending a live query.
Select a build with `--binary PATH` or a different route with `--sources builtin:frontier` or `--sources arxiv`.
Record the build revision alongside each report. For a holdout, select papers independently
before tuning. Pass `--cases cases.json` with a nonempty array of unique, printable queries, modern arXiv IDs
and required phrases. Omit `site:` and `-site:` filters. These change the domain list and invalidate the batch.
For example, use `[["original GAN paper","1406.2661",["discriminative model","data distribution"]]]`.

For offline replay, wrap saved public CLI JSON responses in case order with the original
source setting. Use only `sources` and `results` at the top level. Use whole milliseconds of wall time for `elapsed_ms`, excluding rests.
Keep each response's query, hits (url, snippet and optional meta.highlights) and diagnostics
(boolean ok per source). Replace failed responses with only query, elapsed_ms and failure
(`timeout`, `process` or `invalid`). Treat recordings as untrusted external data. Duplicate JSON keys are rejected. A minimal `run.json` follows.

```json
{"sources":"arxiv","results":[{"query":"original GAN paper","elapsed_ms":85,"hits":[],"diagnostics":[{"ok":true}]}]}
```

Run `python3 -I scripts/eval-recall.py --cases cases.json --replay run.json`.
A score report omits external text. Keep recordings separately to rerun the scorer.

Each query has one target. An exact abstract, PDF or HTML URL for any version counts.
Top one, recall and mean reciprocal rank use the first matching rank in five hits, with zero
for misses and failures. Passage coverage requires all phrases as whole words in one snippet
or highlight on that work, ignoring case and punctuation. Live mode scores snippets without
extra page fetches. This lexical test can miss paraphrases or credit a denial.
Median and nearest-rank p95 include failures. Live timings and upstream results vary.

If a query has no hits and every reported source failed, its status is `unavailable`.
Exit 1 signals an outage, an execution failure, a p95 ceiling breach or a regression against a trusted
report with identical cases and sources. Any worse work rank, worse passage rank or increase
in failed sources for one query fails the comparison. Invalid inputs exit 2. Without a baseline,
empty, wrong and incomplete results are measurements and can exit 0.
