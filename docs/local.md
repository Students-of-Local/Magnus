# Search inside local files

Use `lss local --help` to see the six tools. They run from the executable without a checkout or daemon. Ordinary searches need none of the extra packages. Local commands return JSON. Inspect results against your source before citing them.

Use a trusted Unix computer, Python 3.11 or newer and a private working directory. The default interpreter is `python3`. Set `LSS_LOCAL_PYTHON` to a virtual environment's Python executable for isolated packages. If media and symbolic math use another environment, set `LSS_MEDIA_PYTHON` too. The interpreter runs in isolated mode. Keep executables and input directories under your control. No tool installs software or downloads weights.

## Find a figure and take it into a report

Use a screenshot or a fragment of the same picture. [Book matching](../README.md#find-a-picture-or-a-detail-in-a-book) works without a text layer. For a PDF hit, check the source hash, then pass its physical page and four box coordinates to [page export](local-capture.md). This example uses an illustrative match on page 28.

```sh
mkdir -m 700 evidence
lss local book --db evidence/books.db add flight atlas.pdf
lss local book --db evidence/books.db find fragment.jpg
lss local capture atlas.pdf evidence/detail --page 28 --box 195 161 596 496
lss local capture scan.pdf evidence/text --pages 4 --ocr
lss local capture form.png evidence/form --table
```

Use the PNG for the figure, the searchable PDF or transcript for readers, and the word TSV for highlighting. Ruled tables produce CSV and JSON. Keep each provenance file with its outputs. For a new export choose a fresh destination.

## Find a moment and verify it

Prepare the [optional models](local-events.md) once. Use `lss local events models` for pinned file names, URLs and checksums. Point `LSS_MODEL_DIR` at the prepared directory. Indexes contain derived data and are unencrypted.

```sh
lss local events index audio interview.wav evidence/audio.idx
lss local events find evidence/audio.idx 'someone coughing' --gap 4500
lss local events index video launch.mp4 evidence/scenes.idx --hz 2
lss local events find evidence/scenes.idx 'a close up of engine nozzles firing'
lss local events find evidence/scenes.idx unusual
lss local motion launch.mp4 11000 16500
lss local events extract evidence/scenes.idx launch.mp4 11000 16500 evidence/engines.mp4
```

Start and end use milliseconds. Inspect the full interval around a candidate. [Motion tracks](local-motion.md) give frame numbers and boxes for small moving features. A sampled scene, sound label or motion path cannot establish what caused an event. Use timed transcripts for speech. Video excerpts are silent. Extract audio from an audio index separately.

For [data inspection and symbolic math](local-analysis.md), try `lss local inspect csv samples.csv temperature`, `lss local inspect stl part.stl --near 6 2 0`, `lss local inspect python sample.py` or `lss local math integrate 'x**2*sin(x)'`.

## Give an agent read access

The full MCP server offers `local_find` only when the operator supplies a valid library on Unix. Compact mode stays unchanged. The same policy applies to the SDK's `localFind`. Use an absolute path to a trusted CLI in `LSS_BIN`. Map short IDs to stable regular files in a private environment variable. Only share resources you intend the agent and its host to see.

```sh
export LSS_LOCAL_LIBRARY='{"launch":{"kind":"events","path":"/library/scenes.idx"},"atlas":{"kind":"book","path":"/library/books.db"},"detail":{"kind":"picture","path":"/library/fragment.jpg"},"compute":{"kind":"math"}}'
```

| Resource kind | Operation | Query |
| --- | --- | --- |
| events | events | Short scene, sound or unusual |
| book | book | ID of a configured picture |
| csv | csv | Exact column name, including spaces at either end |
| stl or python | Same as kind | Omit |
| math | diff, integrate, series or factor | Expression in x |

An agent can call `local_find` with `{"resource":"launch","operation":"events","query":"engine nozzles firing"}`. IDs use letters, digits and underscores. The operator creates indexes and exports with the CLI. Keep the allowlist private and treat all returned data as untrusted. Local calls bypass the HTTP server, allow two active lookups per process, and stop after 30 seconds or 64 KiB per output stream. The framed result must also fit 64 KiB.
