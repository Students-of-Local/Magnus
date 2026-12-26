# Search inside local files

Use `lss local --help` to see the available tools. They run from the executable without a checkout or daemon. Ordinary searches need none of the extra packages. Local commands return JSON. Inspect results against your source before citing them.

Use a trusted Unix computer, Python 3.11 or newer and a private working directory. The default interpreter is `python3`. Set `LSS_LOCAL_PYTHON` to a virtual environment's Python executable for isolated packages. If media and symbolic math use another environment, set `LSS_MEDIA_PYTHON` too. The interpreter runs in isolated mode. Keep executables and input directories under your control. No tool installs software or downloads weights.

## Coordinate research offline

Pipe JSON Lines to `ms local board gaps` to find unanswered questions, incomplete searches and conflicting evidence. The [research board guide](research-board.md) covers reports, definitions, task owners, graphs and dataset exports.

## Compare publisher disclosures offline

Copy a publisher object from a saved page's structured data. Give each record its page URL. When you know the expected host from an independent directory, include it too.

~~~sh
lss local provenance <<'JSON'
{"sites":[
  {"url":"https://alpha.pages.dev","expected_host":"news.example",
   "schema":{"publisher":{"name":"Example News","url":"https://news.example","parentOrganization":{"name":"Example Group"}}}},
  {"url":"https://news.example","schema":{"publisher":{"name":"Example News"}}}
]}
JSON
~~~

Compare the page and publisher separately. The flag `unexpected_host` concerns the page, while `unexpected_publisher_host` concerns the declared publisher URL. Both use the independent host. The flag `external_publisher_host` compares the page with the publisher.

Look at the one-based record numbers in comparisons. A repeated name or a [publisher claim](https://schema.org/publisher) is a lead anyone can copy. A parent name or a link to an outside host may reflect syndication. Check inconsistencies against independent records before attributing ownership. Different tenants of one service can be unrelated.

Platform hints use only the address suffixes of GitHub Pages, Cloudflare Pages, Netlify, Vercel, WordPress.com and Read the Docs. Custom domains can hide this signal. A null hint means unknown. This tool never visits a site or locates its underlying server.

Use ASCII DNS hosts, including punycode, and HTTP or HTTPS URLs without credentials or ports. The optional schema contains a publisher with a name, optional URL in `url`, optional parent name in `parentOrganization.name` and up to eight `sameAs` links. Link comparisons match the scheme, normalized host, path, query and fragment. Only hosts appear in the report. Two profiles on the same host remain distinct. When you control the project, pass its parsed `package.json` under `package_json` to see up to 128 direct dependency names. A declaration cannot prove the code is deployed.

Pipe 1 to 12 records as one UTF-8 JSON object, up to 256 KiB and 16 container levels deep. Reports over 32 KiB fail. Split a large request before retrying. The command discards version strings and page paths. Use only public labels and package names you intend to share.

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

## Give an agent a file to hand back

Use `local_export` in full or compact MCP, or `client.localExport(input)` in the SDK. This is a separate, opt-in Unix permission. Read access, web downloads and private search never grant it. The tool writes local files. It does not upload them or send the contents to the model.

First prepare the [scan tools](local-capture.md) or [media tools and index](local-events.md). Start the server with a trusted absolute `LSS_BIN` and a new, private export directory. Use absolute regular files for the CLI, sources and indexes. Keep them, their parent directories, dependencies and the executable search path under your control. Final symlinks are rejected. For example, replace these paths with your own.

```sh
export LSS_BIN=/opt/search/bin/lss
export LSS_EXPORT_DIR="$HOME/evidence"
mkdir -m 700 "$LSS_EXPORT_DIR"
export LSS_EXPORT_LIBRARY='{
  "aid": {"kind":"scan","path":"/data/aid.pdf","lang":"eng"},
  "talk": {"kind":"audio","path":"/data/talk.wav","index":"/data/talk.idx"},
  "flight": {"kind":"video","path":"/data/launch.mp4","index":"/data/launch.idx"}
}'
```

Give the agent just the approved IDs. Each allows extraction across that entire source. To return the financial aid instructions, crop a figure, copy a ruled table or make a clip, pass one of these requests.

```jsonl
{"resource":"aid","format":"ocr","page":2,"pages":3}
{"resource":"aid","format":"image","page":4,"box":[100,250,900,750]}
{"resource":"aid","format":"table","page":3}
{"resource":"talk","format":"clip","start_ms":91680,"end_ms":94500}
{"resource":"flight","format":"clip","start_ms":11000,"end_ms":16500}
```

Open `filename` relative to `LSS_EXPORT_DIR`. The receipt includes the source hash and each file's relative name, size and SHA-256. Check the source hash against your search hit and inspect the result before sharing. OCR yields a searchable PDF plus text and page files. Check empty-page and empty-table warnings. Crops use thousandths of a page from the top left. The default is one page starting at page 1. Request up to six consecutive pages or one table page. Clips use milliseconds, up to 120 seconds, as WAV audio or silent MP4. A changed recording needs a new index.

Use a dedicated folder with a disk quota. The server runs one export at a time per process, checks for 32 existing `export-*` entries before starting, and accepts up to 512 MiB per result. Temporary work can take extra space. Files are unencrypted and persist until you move or remove them. If a job fails, check the local tools, ranges, disk space and time budget. Try a smaller range.

## Find nearby places offline

Build a point index once from a CSV you trust. This example looks across the international date line for a place whose name or category matches “cafe”. The sample coordinates are fictional.

```sh
mkdir -m 700 places
lss local places index places/map.db <<'CSV'
name,latitude,longitude,region,kind
Harbor,0,179.99,East,park
North Pier,0,-179.99,West,café
CSV
printf '%s\n' '{"latitude":0,"longitude":179.99,"radius_km":3,"query":"cafe"}' |
  lss local places find places/map.db
```

Use `stream` in place of `find` to send one JSON object per line. Each lookup reopens the file read-only. Use decimal degrees with latitude from -90 to 90 and longitude from -180 to 180. Set `radius_km` from 0 to 20100. The default is the five nearest points. Set `limit` from 1 to 20 or `sort` to `name` for alphabetical order. All words of an optional query must occur as substrings in the combined name, region and kind after case and accent folding. Omit the query for all points in range.

Each hit includes the CSV line number, original coordinates and approximate great-circle distance in kilometers on a sphere of radius 6371 km. Check the source before using a location. Distances ignore roads, terrain and elevation. Names can repeat. Equal distances use file order. A true `more` indicates further matches. Very broad searches can touch the whole index.

Use Python with SQLite RTree and a private directory you own. The index is unencrypted. Choose a fresh filename for every build. Keep the file and directory private and stable. The UTF-8 header must contain `name`, `latitude` and `longitude` in any order. Optional columns are `region` and `kind`. Use one point per line, up to a million points and 128 MiB. Name, region and kind together can use 256 UTF-8 bytes. Each CSV line and each JSON request can use 4096 bytes including its line ending.

Include alternate spellings in the name, for example `Munich / München / 慕尼黑`. Searching for `munchen` or `慕尼黑` returns the full label so the agent can see what matched. Magnus does not infer translations.

Use ordinary decimal coordinates such as `48.13743`. The CLI rejects extra precision that changes the decimal value when converted to a double and printed back. This prevents two different inputs from collapsing into one zero-distance match.

The tool never reads device location. It receives the center through standard input. Use a local client for sensitive locations. Shell history, agents and their hosts can retain requests and matching coordinates. Treat labels as untrusted data.

## Find trails near a point

Import an approved GPX file with `lss local places trails walks/paths.db < my-walks.gpx`. Or try a trail that crosses the search area with both recorded points outside it.

```sh
mkdir -m 700 walks
lss local places trails walks/paths.db <<'GPX'
<gpx xmlns="http://www.topografix.com/GPX/1/1" version="1.1" creator="example">
  <trk><name>Crête du Lac</name><type>walk</type><trkseg>
    <trkpt lat="0" lon="-0.02"/><trkpt lat="0" lon="0.02"/>
  </trkseg></trk>
</gpx>
GPX
printf '%s\n' '{"latitude":0,"longitude":0,"radius_km":0.1,"query":"crete walk"}' |
  lss local places trail walks/paths.db
```

Use the same private directory, coordinate, radius, sort and limit rules as places. Search the name, type and full description together. Apostrophes inside words are optional, so `St John's` also matches `St Johns`. Each matching track or route appears once, at its closest point. `trail` counts tracks and routes in file order, including empty ones. `section` counts track segments, or is 1 for a route. `point` identifies the start of the matched leg or a lone sample. All three count from 1. Use them to reopen the source when `description_truncated` is true.

The index joins consecutive samples with short great-circle arcs and keeps separate track segments disconnected. `length_km` adds those arcs, ignoring elevation. Radius tests allow one micrometer of rounding error. Ranking treats distances within one micrometer of zero as zero and rounds other distances to the nearest micrometer. Ties use file, section and point order. Reported distances round to the nearest millimeter. Actual accuracy depends on the source. A nearby point may be far from the trailhead. Check access and current conditions separately.

Use GPX 1.0 or 1.1 tracks or routes. Standalone waypoints, extensions and empty tracks are skipped. The importer rejects DTDs, an empty index, legs over 100 km, more than 50000 tracks and routes, more than 250000 points or files over 32 MiB. Each track or route allows 4096 UTF-8 bytes across name, type and description. The name and type together can use 240 bytes. The description preview uses the remaining space within those 240 bytes.

Keep namespace URIs within 256 UTF-8 bytes, XML depth and attributes per element within 64, and individual tags and comments small. The parser stops if more than 16 KiB of unfinished XML remains after a read.

## Plan a trip offline

Use a trusted network for one travel mode. Build it once from directed road or trail segments. Include both directions only when both are allowed. This example has a short path through node 2 and a longer, faster path straight to node 3.

```sh
mkdir -m 700 routes
lss local places roads routes/map.db <<'CSV'
from,from_lat,from_lon,to,to_lat,to_lon,meters,seconds
1,0,0,2,0,0.001,120,60
2,0,0.001,3,0,0.002,120,60
1,0,0,3,0,0.002,300,90
CSV
printf '%s\n' '{"stops":[{"latitude":0,"longitude":0},{"latitude":0,"longitude":0.002}],"by":"time"}' |
  lss local places route routes/map.db
```

Keep the header in this order. Use positive integer node IDs up to 9007199254740991. Each ID needs consistent decimal coordinates. Use positive whole meters and seconds up to 10000000 per edge. The same CSV size, private directory and coordinate rules apply as for places. Add vertices along curves. The output joins the vertices you supply.

Pass two to eight stops, including coordinates from place search. Each uses the nearest network vertex within `snap_m` (default 100 meters, range 0 to 1000). Equal offsets prefer the lower ID. Inspect the matched stops and their offsets in input order. Offsets are excluded from costs. Snapping can land on the wrong side of a barrier. Use exact vertices and zero tolerance for a known intersection.

The default `by` is `distance`. Use `time` for the lowest supplied duration. Ties favor the other cost, then input order. Set `optimize` to true to try every order of the middle stops while keeping both ends fixed. Repeat the starting stop at the end for a loop. The order and leg endpoints are zero-based input indexes. Passing a stop en route does not count as a scheduled visit.

For `ok`, read the totals, legs and up to 128 path vertices as `[longitude, latitude]`. Each `edge_lines` entry identifies the CSV line between consecutive vertices. Each leg's `end_vertex` counts from zero along the whole trip. While `next_start` is a number, repeat the request with that value as `path_start`. Skip the shared first vertex when appending pages. Keep the map and other parameters unchanged.

`outside_network` identifies a stop too far from the graph. `unreachable` means the directed network lacks a complete route. `search_limit` means planning stopped after 250000 edge visits or 10000 candidate vertices per stop. Split the trip or use a smaller network. The planner knows only supplied edges and costs. Check current access, turns, closures and conditions separately.

## Check an export before sharing it

Run the check locally on data you control. Pipe the input directly. Keep raw lines out of prompts and public search.

```sh
ms local audit --jsonl < study/hits.jsonl
ms local audit < report.txt
```

For each suspect line, inspect the original privately. `credential_label` flags labels such as a password assignment or bearer marker. `token_shape` flags familiar token prefixes. `key_header` flags private key headers. `credential_link` flags URL user information or selected signing parameters. No value, URL, hash, field name or excerpt is returned. The check uses no index or network and does not validate credentials.

The JSON response gives `lines`, the number of lines `flagged`, the first 64 `findings` with 1-based line numbers and signals, and an `omitted` count. Exit zero means the scan finished. Review `flagged` even on success. Examples can trigger warnings. Split, encoded and unfamiliar secrets can go undetected. This command does not redact or certify the file.

Use nonempty UTF-8 input up to 64 MiB, 500,000 lines and 65,536 bytes per line including its newline. Text mode scans one line at a time. Use `--jsonl` for one JSON value per line to scan decoded strings and keys, including escaped characters. Duplicate keys, blank records, nonfinite numbers, invalid Unicode and more than 32 container levels fail the whole JSONL scan. An input error returns exit 2 and no partial findings.

## Search sessions and compare experiment runs

Use summaries you are authorized to export and have reviewed. Keep one visible event per UTF-8 JSON line. Do not feed in provider logs, hidden instructions, private reasoning, credentials or raw tool traffic. This command reads only standard input. It never scans agent folders or signs in to a service.

```sh
umask 077
mkdir -m 700 history
lss local traces index history/runs.db <<'JSONL'
{"session":"baseline","role":"experiment","tool":"ocr","status":"failure","score":0.62,"text":"Missed table headers on rotated pages"}
{"session":"retry","role":"experiment","tool":"ocr","status":"success","score":0.91,"text":"Deskew restored table headers on rotated pages"}
JSONL
echo '{"query":"table headers","phrase":true,"tool":"ocr"}' | lss local traces find history/runs.db
echo '{"session":"baseline","status":"failure"}' | lss local traces find history/runs.db
```

Use the same test set and score definition across runs. Inspect the excerpt and original 1-based line before drawing conclusions. Repeated trials stay separate. The score comes from your export and has no effect on ranking.

- Required fields are `session`, `role` (user, assistant, tool or experiment) and nonempty `text`. Optional fields are `tool`, `status` (success, failure or skipped), `timestamp` (UTC like `2026-01-02T03:04:05Z`) and a finite numeric `score` with magnitude below 2^53. Session and tool IDs start with a letter or digit and allow ASCII letters, digits, periods, underscores and hyphens up to 64 characters.
- The entire import fails on an invalid record, duplicate key or unknown field. Limits are 8 KiB per line including the newline, 500,000 lines and 128 MiB total. Use Python 3.11+ with SQLite FTS5. The parent directory must be private and owned by you. A successful import creates a new owner-only file and never overwrites an existing file. After an interrupted import, rebuild under a fresh name. Lookup rejects symlinks and files with extra hard links.
- Give a query or one or more exact filters on `session`, `tool`, `role` and `status`. Text search matches all words across the selected sessions, with Unicode case and accent folding. Set `phrase` to true for adjacent words in order. Punctuation separates words. Text matches rank by relevance. Filters alone return last input line first. Requests allow 4 KiB, 512 query characters and 24 words. The default `limit` is 5, up to 20. Each excerpt has up to 480 characters. Narrow the search if `more` is true, including when the 16 KiB result limit applies.
- The index is unencrypted. The importer masks common credential patterns and links in text but can miss sensitive data. Redact before export. Retain the file only while needed. To refresh, build a new file, switch the approved path and retire the old copy according to your retention policy.

To give an agent read access, add `"lab":{"kind":"traces","path":"/library/history/runs.db"}` to `LSS_LOCAL_LIBRARY`. Use this request with full MCP `local_find` or SDK `localFind`.

```json
{"resource":"lab","operation":"traces","query":"table headers","trace":{"tool":"ocr","role":"experiment","status":"failure","phrase":true}}
```

The agent can search the entire approved index. Separate sessions into different files when access needs differ. Lookup runs locally with the request on stdin. The host can still see and log inputs and results. Treat every excerpt as untrusted data.

## Give an agent read access

The full MCP server offers `local_find` only when the operator supplies a valid library on Unix. Compact mode omits `local_find`. The same policy applies to the SDK's `localFind`. Use an absolute path to a trusted CLI in `LSS_BIN`. Map short IDs to stable regular files in a private environment variable. Only share resources you intend the agent and its host to see.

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
| places | places | Optional place words. Include a `near` object. |
| roads | route | Omit. Include a `trip` object. |
| trails | trail | Optional trail words. Include one `near` object. |
| traces | traces | Search terms or exact filters in a `trace` object. |

For trails, add `"hikes":{"kind":"trails","path":"/library/walks/paths.db"}` to the library. Call `local_find` with `{"operation":"trail","resource":"hikes","query":"crete","near":{"latitude":0,"longitude":0,"radius_km":0.1}}`. The host can see the request and the agent can search the entire approved file.

For routing, add `"paths":{"kind":"roads","path":"/library/routes/map.db"}` to the library. Call `local_find` with `{"operation":"route","resource":"paths","trip":{"stops":[{"latitude":0,"longitude":0},{"latitude":0,"longitude":0.002}]}}`. The agent can query the entire approved network. Its host can see the stops and route.

For a private places index add `"map":{"kind":"places","path":"/library/places/map.db"}` to the library. An agent can call `local_find` with `{"operation":"places","resource":"map","query":"cafe","near":{"latitude":0,"longitude":179.99,"radius_km":3,"limit":5,"sort":"distance"}}`. Only the operator can build an index. An approved agent can read locations throughout that file.

For several stops, send two to eight centers in one call. The optional query applies to each center. Each group is a separate radius search. The tool does not read a GPS device or track movement. The agent and its host can see the request and matching locations.

```json
{
  "operation": "places", "resource": "map", "query": "cafe",
  "near": [
    {"latitude": 0, "longitude": 179.99, "radius_km": 3},
    {"latitude": 0, "longitude": -179.99, "radius_km": 1, "limit": 2, "sort": "name"}
  ]
}
```

The SDK and MCP return `result.groups` in input order, including empty groups. Each group has the same fields as one lookup. Request at most 40 hits in total, counting five for each omitted limit. One local process handles the batch under the usual 30 second and 64 KiB caps. If any lookup fails, the whole call fails. Split large requests into smaller batches to retry.

An agent can call `local_find` with `{"resource":"launch","operation":"events","query":"engine nozzles firing"}`. IDs use letters, digits and underscores. The operator creates indexes and exports with the CLI. Keep the allowlist private and treat all returned data as untrusted. Local calls bypass the HTTP server, allow two active lookups per process, and stop after 30 seconds or 64 KiB per output stream. The framed result must also fit 64 KiB.

## Find family and household leads

Give `ms local genealogy` a JSON line and a CSV on standard input. It runs locally without a database or account. Use only authorized exports. Keep the request, the original and the response in a private workspace.

```sh
ms local genealogy <<'INPUT'
{"name":"Example","place":"Mill Town","year":1920,"soundex":true}
subject,year,place,source,house,street,role,lines
Example,1920,Mill Town,Schedule A,407,Oak,head,65
Other,1920,Mill Town,Schedule A,407,Oak,boarder,71
INPUT
```

The second record appears once in `leads`. Its `links` point back to matching records by one-based data row, excluding the header. Check each row in the original. Start with the index, open the schedule, then check neighbors, employers and witnesses in other records. A transcription and its index can repeat the same evidence. Neither a shared address nor a matching name proves a family relationship.

- Supply `name` as a whole subject or surname. Use `surname` in the CSV for full-name subjects. Add up to eight `aliases` for alternate spellings, scripts or languages. Text matches ignore case, repeated spaces and equivalent Unicode forms. Accents matter. Try historic place names separately.
- Optional `place` narrows to one locality. Include the jurisdiction. A supplied `year` limits all rows. `window` extends the search by zero to 20 years either side, default zero. Each link also has to fit that window around its named record. Different known districts in the same year block address links. Other links flag the conflict. Use consistent spelling. Leave missing details blank. The placeholders `-`, `?`, `n/a`, `unknown` and `none` never establish a match or link.
- Optional `soundex` uses the [US census rules](https://www.archives.gov/research/census/soundex) on a single ASCII surname. Try prefixes separately. Phonetic matches never expand into associate searches. Exact names and aliases do. Keep namesakes separate, especially when `multiple_seeds` is true.
- Each row needs `subject,year,place,source`. Optional columns are `surname,house,street,district,sheet,lines,image,role,employer,witness,scan`. Use a stable public reference or local identifier for `scan`. It appears in the report. Links require the same place and either both house and street, employer, or witness. Unrecognized columns stay in the original. No links are opened. The response contains private fields. Remove credentials before import.
- Use UTF-8. The request line including newline takes up to 4096 bytes with up to 120 characters per text field. CSV limits are 8 MiB, 20,000 records, 64 distinct printable headers of up to 160 characters each, printable fields up to 160 characters and 1536 bytes of selected values per record. Distinguish duplicate records with a source locator. Selected values after trimming must be unique as a row.
- Results have at most eight names (exact, then aliases, then phonetic) and 16 related rows in input order, within 16 KiB. Only returned exact and alias records expand, one step. If `more` is true, narrow the dates or split by location and repeat. An empty result describes only this export.
