<p align="center">
  <img src="docs/brand/magnus.svg" width="224" alt="A fawn mastiff as Sherlock Holmes, holding a brass lens in one paw">
</p>

<h1 align="center"><img src="docs/brand/wordmark.svg" width="308" alt="Magnus"></h1>

<p align="center">Search the web, research papers, archives, media and your own files from a terminal or an AI agent.</p>

Magnus takes its name from Albertus Magnus and [a very good mastiff](docs/brand/README.md). If you already use Local Studio Search, keep your `lss` commands, MCP settings and configuration.

**[Install and connect](#connect-an-agent)** · [Agent skill](skills/local-studio-search/SKILL.md) · [TypeScript SDK](packages/mcp/README.md) · [Contribute](CONTRIBUTING.md) · [Security](SECURITY.md)

## Try it offline

In the extracted Linux folder, find a file by name and locate a section of the US Code. The first command searches the bundled documentation. The second builds an official link without opening it. Neither needs an account or network connection.

```sh
./lss files ./docs events --limit 3 --json
./lss search --sources law:us --no-cache --json "17 USC 107"
```

Look for `local-events.md` in `paths` and `https://www.govinfo.gov/link/uscode/17/107` in `hits`. If you built from source, substitute `./target/release/lss` or `./target/release/lss.exe` in Git Bash for `./lss`. The reference below uses `lss` for the same executable.

**Prefer a shorter command?** The v0.6.0 Linux bundles and source builds offer `ms` and `lss` with the same options. From the repository root, try an offline search.

```sh
cargo build --locked --release -p lss-cli --bins
./target/release/ms files ./docs events --limit 3 --json
```

Use `ms.exe` on Windows. If another program uses `ms`, keep using the explicit path or `lss`. Existing scripts and MCP settings still work.

**Already downloaded v0.4.0?** The Linux archives ship `lss` alone. In the extracted directory, `ln -sT lss ms` creates a shortcut without replacing an existing file. Run `./ms --help` to try it. The shortcut reports `lss` for `--version`.

## Trace a report passage offline

Did a town reopen its reading room? Try this fictional two-page report in Bash from the extracted Linux folder with Python 3.11 or later. The example creates a private folder and stops if it already exists.

```bash
(
  set -eo pipefail
  umask 077
  mkdir research
  printf '%s\n' '{"id":"room","kind":"question","owner":"desk","text":"Did the reading room reopen?"}' > research/question.jsonl
  printf 'Town minutes\fLibrary\nThe reading room reopened in May.\n' |
    ./ms local board report --question room --run minutes --owner desk \
      --source "Town minutes" --query "reading room" > research/leads.jsonl
  cat research/question.jsonl research/leads.jsonl |
    ./ms local board show --html > research/board.html
)
```

Open `research/board.html` and follow the question to **page 2, line 2**. The match is an unverified hint. Check the original before citing it as evidence. See [research boards](docs/research-board.md) to compare sources or [family and household searches](docs/local.md#find-family-and-household-leads) to trace names in your own records.

## Search the web and Reddit together

Run this in Bash from the extracted Linux folder. Use a public topic and check [Reddit access requirements](https://support.reddithelp.com/hc/en-us/articles/42728983564564-Responsible-Builder-Policy) first. Use the Reddit source only with approval for your use. To search just the web, replace web,reddit with web. Search sends terms to the selected providers and can use configured services. Collection runs offline with Python 3.11 or newer.

```bash
(
  set -eo pipefail
  mkdir -m 700 study
  ./ms search --sources web,reddit --no-cache --json -- "rust async traits" |
    ./ms collect study/hits.jsonl --source public-search --rows /hits
)
```

Check the exit status and the printed receipt before using the file. A failed producer can leave a valid prefix. A true partial flag reports missing coverage. A false flag cannot prove completeness. A fallback index can return nothing after a feed fails. Each row keeps the result URL and provider in its data. Ranking can omit a source even when the request succeeds. For one community, run `./ms search --sources reddit:rust --json -- "async"` separately. See [dataset checks and limits](docs/datasets.md).

## Jump to a task

| Goal | Guides |
| --- | --- |
| Find the original | [Papers](#find-a-particular-arxiv-paper-or-pdf) · [Scans](#find-the-page-that-mentions-a-name) · [Archives](#find-an-internet-archive-record-or-an-earlier-page) · [Citations](#check-what-research-actually-read) |
| Investigate software | [API definitions](#find-the-definition-of-an-api-symbol) · [Pull requests and tests](#find-pull-requests-and-tests-in-a-public-github-repository) · [Models and datasets](#trace-a-hugging-face-repository-to-a-paper-and-back) |
| Find practical help | [Public services](#find-public-services-in-english-or-spanish) · [Funding and jobs](#find-funding-jobs-and-free-courses) · [Public records](#look-up-a-public-record) · [Prices](#look-up-us-monthly-prices-and-indicators) |
| Search your own material | [Files](#find-files-on-this-machine) · [Notes and family trees](#build-a-private-file-from-notes-tables-and-family-trees) · [Sessions and traces](docs/local.md#search-sessions-and-compare-experiment-runs) |
| Reuse a result | [Build a dataset](docs/datasets.md) · [Footage and rights](#find-footage-and-check-reuse-claims) · [Book figures](#find-a-picture-or-a-detail-in-a-book) · [Scans and clips](docs/local.md#give-an-agent-a-file-to-hand-back) |
| Control disclosure | [Private search](#private-search-for-people-and-agents) · [Offline evidence](#search-saved-evidence-offline) · [Check a link](#check-a-suspicious-link-offline) |

## Choose a starting point

| What you have | What to run | What you get |
| --- | --- | --- |
| A topic | `lss search --sources builtin:frontier "solar eclipse"` | Ranked links from several public sources |
| A question | `lss answer "How is a leap second announced?"` | Passages with numbered citations |
| A page | `lss scrape https://www.rust-lang.org/` | Markdown, links and metadata |
| A questionable link | [`lss check-source`](#check-a-suspicious-link-offline) | Offline warning signs and next steps |
| A link to keep | [`lss save --direct URL`](#save-a-web-page-or-download-a-file) | A new Markdown file or a download |
| A document on disk | `lss ingest ./report.pdf` | Text for searching or indexing |
| A scan, picture or recording | [`lss local --help`](docs/local.md) | Page regions, searchable PDFs, tables and time-coded clips |

For JSON output, try one of these searches without an API key.

```sh
lss search --sources builtin:frontier --limit 5 --json -- "GitHub astral-sh/uv"
lss search --sources builtin:docs --json -- "Python asyncio.TaskGroup"
lss search --sources builtin:news --json -- "human rights"
```

The Rust CLI runs on Linux, macOS and Windows. Public searches send terms to selected services unless the source filters a public feed locally. Check each result against the original source. Before processing sensitive files, check which local tools and remote services are configured.

## Check a suspicious link offline

Pipe one JSON object (up to 32 KiB) to `lss check-source`. This command skips config, ignores the network and returns only fixed labels. Use a pipe from a trusted program for private links to keep them out of shell history.

```sh
printf '%s\n' '{"url":"https://www.irs.gov.example/claim","expected_host":"www.irs.gov","snippet":"Pay a fee to claim your prize."}' | lss check-source
```

Only `url` is required. Get `expected_host` independently and use the exact DNS name, including any subdomain. The check examines the supplied link and up to 4096 UTF-8 bytes each of `title` and `snippet`. Look for `text_truncated` or `url_only` when evidence is limited. Ordinary search also includes `meta.source_check` on each hit, or `source_check` in compact results.

- **stop** means pause before following the link or acting on a request. Check the reasons, such as a different host, a disguised address or a demand for payment. Contact the organization through a channel you already know.
- **verify_independently** means the source is unfamiliar or needs more context. An international name alone is no reason to infer fraud.
- **check_claim** means compare the statement with primary evidence. The role describes a short list of exact HTTPS hosts. An index can list disputed research, a preprint may lack peer review and a community platform hosts many authors.

No result establishes safety, ownership or truth. This check cannot see redirects, downloaded files or the rest of the page. Its English request patterns can miss scams or flag quoted examples. See the [FTC guide to recognizing scams](https://consumer.ftc.gov/articles/how-avoid-scam).

## Connect an agent

On Linux, open **Releases** in this repository and choose **v0.6.0**. Download `SHA256SUMS` and the archive matching `uname -m` (`x86_64` or `aarch64`) into an empty folder. The CLI runs on its own. The agent server includes its dependencies and needs Node.js 20 or later.

```sh
(
  set -- ./*-0.6.0-linux-"$(uname -m)".tar.gz
  file=${1#./}
  test "$#" -eq 1 &&
  awk -v file="$file" '$2 == file {print $1 "  " file}' SHA256SUMS | sha256sum --check - &&
  tar -xzf "$file" &&
  cd "./${file%.tar.gz}" &&
  ./lss --version &&
  LSS_BIN="$PWD/lss" node packages/mcp/dist/cli.js --compact --print-config
)
```

To build from source, use Rust stable. For the agent server, also install Node.js 20 or later. Run these commands in Bash, including Git Bash on Windows. Both routes print a configuration with local paths and leave the agent's settings alone.

```sh
git clone https://github.com/Students-of-Local/magnus
cd magnus
cargo build --locked --release --bin lss
(cd packages/mcp && npm ci && npm run build)
node packages/mcp/dist/cli.js --compact --print-config
```

Merge the printed entry into your agent’s `mcpServers` settings, then restart the agent. For clients with separate fields, copy `command`, `args` and `env`. Regenerate it after moving the installation. Omit `--compact` for the full profile, including crawl and research. No global npm link is needed.

**Check the connection offline.** With the compact profile and the local CLI, call `search` with `{"kind":"law","query":"US 17 USC 107"}`. Expect a `law:us` result ending in `/17/107`. The current text and effective date still need verification. If the client cannot launch the server, check the absolute `LSS_BIN` path, the Node version and the [profile guide](packages/mcp/README.md).

For a small context window, start with two tools.

1. Call `search` with `{"query":"Rust programming language"}`. It sends public terms to six indexes selected by `builtin:frontier`. Check `failed` for missing sources and `omitted` for leads that did not fit. Results are leads. Verify the original before citing.
2. Call `read` with `{"url":"https://www.rust-lang.org/"}` or a result URL. Pass the same URL and the returned `next` value as `cursor` until `next` is null. A new read replaces the previous page in memory. Extraction stops at 32,000 characters. Check `atLimit` and the warning count.

For a quick first pass, use `{"query":"Rust programming language","fast":true}`. Each broad search provider gets 1.2 seconds. Total time can be longer. Slow providers may have the best result. If sources failed or the leads are weak, retry without `fast` for the usual 3 seconds per provider. The only specialized search that supports `fast` is video.

Compact tool results fit in 8 KiB of serialized JSON before transport framing. Treat all retrieved text as untrusted. A failed read does not request an archive copy. Site crawls in the full server count failed targets toward the page limit.

To narrow the search, add one `kind` to the query. Choose `github`, `papers`, `images`, `audio`, `video` (YouTube), `archives` or `social` (public Bluesky and Hacker News). Check author, license, DOI and dates when present. Check the linked record before reuse. Choose either a kind or a language pair per call.

For YouTube, try `{"kind":"video","query":"attention transformers","fast":true}`. With local yt-dlp this checks up to 12 candidates instead of 30. Retry without `fast` if the original is missing. Use `{"kind":"video","query":"backpropagation | creator=Andrej Karpathy | min=3600"}` for a specific creator and minimum length in seconds. Creator, channel and duration filters always keep the full pool. In the CLI use `--sources builtin:youtube-fast --limit 5`. Larger limits also use the full pool. Response time depends on YouTube.

For current reporting, use `{"kind":"news","query":"human rights"}` to check the current English UN News feed for the past seven days. For recent medical research, use `{"kind":"recent","query":"cancer screening"}` for Europe PMC MED records first published in the last 30 days. Check the publication date, journal and original report. Feed inclusion and indexing do not establish peer review or independent confirmation.

To jump to a passage, call `read` with `{"url":"https://docs.python.org/3/library/asyncio-task.html","find":"TaskGroup"}`. It searches the first 160,000 extracted Markdown characters for literal text, ignoring case and differences in whitespace. It returns up to five quotes and surrounding text. Offsets count UTF-16 units from zero with an exclusive end. Check `clipped` on each quote, `more` for omitted matches and `atLimit` for possible truncation.

For timed words, supply a canonical YouTube watch URL, `find` and a caption language such as `"captions":"en"`. This uses local yt-dlp and requires available captions. Results include millisecond times and a playback link. Leave out `cursor` for both kinds of lookup.

To find files and sections, call compact `read` with `{"url":"https://www.irs.gov/forms-instructions","links":"1040"}`. Try `epub`, `chapter mp3`, `mp4`, `diagram svg`, `step` or `*` to browse. Use 1 to 120 characters. All words must occur across the host, decoded path or short labels. Exact filenames come first, then filename matches, then other links in extraction order. Media follows ordinary links in a tie. Follow `next` with the same URL and `cursor` alone. Paging reuses one in-memory link list, separate from text paging. A new link search replaces it.

LSS checks up to 250 links and 100 media items, with labels from media and the first 32,000 Markdown characters. It never opens those targets during discovery. Check `atLimit` for possible truncation, `skipped` for rejected links and `omitted` for oversized entries. The filter skips IP hosts, suspicious paths, opaque segments of 32 or more letters, digits, underscores or hyphens before an extension, and most queries except simple document and page selectors. Use only public, nonsensitive pages. A URL or label can still contain private information. Verify the destination before using it.

For shell agents, use `target/release/lss search --sources builtin:frontier --limit 5 --json -- "Rust programming language"`. Run `target/release/lss doctor` to check optional dependencies.

## Find public services in English or Spanish

Use everyday words to find a [USA.gov](https://www.usa.gov/) guide to a US public service. Try job training, unpaid wages, tenant rights, legal aid, student funding, unclaimed money or tax help.

~~~sh
lss search --sources builtin:us_help --json -- "my employer owes me wages"
lss search --sources builtin:us_help --json -- "ayuda para pagar la renta"
~~~

In compact MCP, call `search` with `{"kind":"us_help","query":"abogado gratis"}`. In the full profile use `{"sources":["builtin:us_help"],"query":"free job training"}`.

The CLI fetches one fixed public index without sending search terms to USA.gov. A model, shell history or remote daemon can still see your query. Leave highlights off. Matching uses page names and common phrases for selected services. If a question misses, try two specific words. Check the linked agency for current requirements. These are guides, not individual job listings, awards, eligibility decisions or personal advice.

## Find funding, jobs and free courses

A compact agent can call `search` with `{"kind":"scholarships","query":"engineering"}`. Use one catalog per search. No account or key is required.

| Kind | What to try | Where to check the result |
| --- | --- | --- |
| `grants` | `agriculture` | [Simpler.Grants.gov](https://simpler.grants.gov/search) lists open US federal opportunities. Check the agency, award range and who may apply. |
| `scholarships` | `engineering` | [Scholarship America](https://scholarshipamerica.org/students/browse-scholarships/) lists awards by education level. Open the program for eligibility and application instructions. |
| `jobs` | `software engineer` or a job ID | [NYC public jobs](https://data.cityofnewyork.us/resource/kpav-sd4t.json) searches across external postings. Check the description excerpt, employer, pay period and minimum qualifications. |
| `jobs` | `linear \| engineer` | To search another [public Ashby board](https://developers.ashbyhq.com/docs/public-job-posting-api), replace `linear` with the board name from its URL. Search all words across listed titles, locations and descriptions. |
| `courses` | `linear algebra` or `18.06` | [MIT OpenCourseWare](https://ocw.mit.edu/) offers free course materials. Search words and numbers from course URLs. |

```sh
lss search --sources builtin:grants --json -- "agriculture"
lss search --sources builtin:scholarships --json -- "engineering"
lss search --sources builtin:jobs --json -- "linear | engineer"
lss search --sources builtin:courses --json -- "18.06"
```

Use public terms only. The grant, scholarship and NYC catalogs receive the query. For courses and Ashby, the CLI fetches the MIT index or the named board and matches locally. A remote agent or daemon still sees your query. Each search reads one response up to 2 MB. Funding covers the first results page and NYC covers up to 50 recent matches. Large boards may exceed the limit. Check diagnostics if a source fails.

Inspect `meta.deadline`, `meta.amount` and `meta.qualifications` where available. Compact agents get these fields directly. Results exclude deadlines before the current UTC date. An unknown deadline gives no assurance that applications are open. Verify the time zone, terms and availability on the linked listing before applying.

## Find footage and check reuse claims

For general clips use compact search with `{"kind":"clips","query":"moon landing"}` for Internet Archive and Wikimedia Commons. Use `video` for YouTube and `images` for pictures. Clip results can include full recordings.

For a narrower search, use `{"kind":"public_domain","query":"video Apollo 11"}`. Start with `video`, `audio` or `image` and up to 12 plain title words. The search checks the first 50 Internet Archive candidates by download count for the requested medium, every title word and a single recognized declaration.

~~~sh
lss search --sources builtin:public_domain --json "image ocean"
lss search --no-cache --sources builtin:public_domain --json "verify gov.archives.arc.45017"
~~~

Copy the identifier after `archive.org/details/` into `verify ID` to read that item's current metadata separately. Compare `rights_source`, `license`, `license_url`, any `rights` note and creator. Search uses the index. Use --no-cache for explicit verification. This source also bypasses the search cache automatically and reports unknown or other licenses explicitly. Notes can be shortened.

A [Public Domain Mark](https://creativecommons.org/publicdomain/mark/1.0/) records a claim about copyright status. [CC0](https://creativecommons.org/publicdomain/zero/1.0/) is a dedication. Neither proves the uploader had authority or clears each clip, soundtrack, person or jurisdiction. Review the original record and component rights before reuse.

## Check standards and review agent resources

Use one publisher catalog at a time. A compact agent can call `search` with `{"kind":"standards","query":"NASA 5001"}`. The other kinds are `skills`, `tools` and `workflows`.

```sh
lss search --sources builtin:standards "MMPDS-01"
lss search --sources builtin:standards "NASA fracture control"
lss search --sources builtin:standards "RFC 2616"
lss search --sources builtin:skills "gh fix ci"
lss search --sources builtin:tools "filesystem"
lss search --sources builtin:workflows "rust"
```

- MMPDS, MMPDS-01 and MIL-HDBK-5 lead to [publisher announcements](https://www.mmpds.org/news/), newest first. The original 2003 handbook is historical. Check the edition and amendments required for your project.
- Start with NASA and add words or a document number. Results come from [NASA's technical standards table](https://standards.nasa.gov/all-standards), sorted by document date. Look for changes and revalidation separately. Check the linked record before relying on a revision.
- Use an RFC number to check [RFC Editor](https://www.rfc-editor.org/) status. Follow each replacement by number until you reach the relevant specifications. Updates can amend a document without replacing it.

### Find pull requests and tests in a public GitHub repository

```sh
lss search --sources builtin:prs --json "serde-rs/json number"
lss search --sources builtin:tests --json "serde-rs/json test"
```

Compact agents can use `kind` of `prs` or `tests` with the same query. Start with `owner/repo` and add optional plain words. PR search sends the topic to [GitHub search](https://docs.github.com/en/rest/search/search#search-issues-and-pull-requests) and shows recently updated matches with their state. For the latest status use `--no-cache`.

To find a specific comment, add the PR number to the repository name. Compact agents can send `{"kind":"prs","query":"rust-lang/rust#167914 library/core/src/slice/mod.rs 1003"}`.

```sh
lss search --sources builtin:prs --json 'rust-lang/rust#167914 library/core/src/slice/mod.rs 1003'
```

Use only public coordinates. GitHub sees the repository and PR number even if access fails. The agent host sees your terms. The search checks the live [conversation](https://docs.github.com/en/rest/issues/comments), [reviews](https://docs.github.com/en/rest/pulls/reviews) and [inline replies](https://docs.github.com/en/rest/pulls/comments) in parallel. It matches all terms locally as case-insensitive substrings against the body, title, author, timestamp and IDs. Use up to 16 terms totaling 200 bytes. Skip search operators. Omit the terms for recent activity.

Open the comment link to verify context. For multiline comments, search by either endpoint. An `original` line or range points into an earlier revision. A numeric comment ID ranks that record before replies. Search the same PR for a reply's `meta.reply_to` ID to find its parent and related replies. Results are excerpts. The API does not establish thread resolution or show deleted material. Pages can change during a search. Each list must end within three pages of 100 entries, under 2 MB per page. A full third page, duplicate ID within a list, timeout or rejected response fails the search. Check diagnostics before reporting no matches.

For tests, only the repository and the revision lookup go to GitHub. The tool matches all terms against paths in the [default branch tree](https://docs.github.com/en/rest/git/trees#get-a-tree) locally, with filename matches first. Links pin a commit and include the file's Git blob ID in `meta.blob_sha`. Common test directories and filenames are clues. They can include helpers or miss inline tests. No file contents are fetched or executed. Check CI separately. A truncated tree, a response over 2 MB or a rate limit causes a source failure.

Agent catalogs match names and paths in [OpenAI curated skills](https://github.com/openai/skills), [MCP reference servers](https://github.com/modelcontextprotocol/servers) and [GitHub starter workflows](https://github.com/actions/starter-workflows). Links pin the reviewed file to the commit found. Compare `meta.blob_sha` with the Git blob ID before reuse. Inspect code, permissions, dependencies and transitive references separately. A listing carries no security approval. Search never installs or runs the files.

Catalog lookups contact the publisher or GitHub through the configured transport. Names and topics are matched locally. The RFC number is sent to the RFC Editor. Your agent host can see the query. Check failed sources before treating an empty response as a miss.

## Find dropshipping services and inspect costs

Try compact search with {"kind":"suppliers","query":"print"} or use browse to see the first page of the [Shopify dropshipping category](https://apps.shopify.com/categories/finding-products-sourcing-options-dropshipping). Search words are matched locally against names and descriptions on that page. A listing may be an integration service. Check the underlying supplier separately.

~~~sh
lss search --sources builtin:suppliers --json "print"
lss search --sources builtin:suppliers --json "fees printful"
~~~

Use fees followed by a listing handle to see its advertised plans. Read plan_terms and pricing_notes together for discount conditions, recurring billing and extra charges. A free installation can still carry fulfillment costs. Confirm the destination, product, shipping, returns and taxes with the supplier before comparing totals.

## Find files on this machine

```sh
lss files ./records "york ledger" --limit 5 --json
```

Search a trusted local folder by name. Each run walks the tree again so a rename needs no reindexing. All terms must occur in the relative path. For comparison, the CLI normalizes Unicode to NFC and folds case. A search for `Café` matches both spellings of `é` (one character or an `e` followed by a combining accent). Plain `Cafe` matches neither accented spelling. Results keep the original paths, even when two names compare equally.

A basename matching the trimmed query wins, then a basename starting with it, then one containing every term, then matches that need folder names. Ties favor shorter UTF-8 paths and then byte order.

To look for several names in one walk, pipe a JSON array to `--batch`. Each query gets its own ranked results and limit. The output array follows the input order, including duplicates and misses.

```sh
printf '%s\n' '["york ledger","census 1910","parish map"]' | lss files ./records --batch --limit 5
```

Send 1 to 16 nonblank strings of up to 256 UTF-8 bytes each. The entire input, including whitespace, must fit in 32 KiB. Close stdin after the array. An invalid entry rejects the whole batch before the walk. Files may change during a walk. For reproducible results, search a stable copy.

Output is always JSON. Treat `paths` as untrusted data. `scanned` counts eligible regular files and `matched` includes matches beyond the limit (1 to 100, default 10). `truncated` means more matches were found. `partial` means an error, unsafe or non-UTF-8 name, or the 64-directory depth limit prevented a complete walk. Dot names and links are excluded. Ignore files are not consulted.

The CLI skips web configuration and reads no file contents. There is no cache or remote agent access. Choose a stable tree with no untrusted writers. This is not a sandbox against directory replacement, linked ancestors or mounted network storage. Names can contain sensitive information. Keep results local.

## Find an Internet Archive record or an earlier page

Search catalog metadata with `lss search '"Apollo 11"' --sources archive --json`. To locate one public page near a date, use `lss search "2019-07-20 https://www.nasa.gov/" --sources builtin:wayback --timeout-ms 12000 --json`. Use the same query and source in full MCP search. The lookup sends the date and original URL to the Internet Archive. Use a canonical, public URL without a query string or fragment.

Check `meta.captured_at` against `meta.requested_date`. The nearest available capture may be on a different day. Its timestamp describes the archive copy. Verify the page before citing it. Plain search requests only the locator. Research and highlights may open the result. The existing `wayback` source lists CDX captures.

## Save a web page or download a file

Ask your agent to “save this article as Markdown” or “download the PDF at this link.” Give it the public URL. For a page you only need to read, use `scrape` or compact `read`.

```sh
mkdir -p downloads
lss save --direct https://www.mmpds.org/mmpds-2026-released/ -o downloads --name changes
lss save --direct https://www.faa.gov/documentLibrary/media/Advisory_Circular/AC25.613-1.pdf -o downloads --name guidance --json
```

The first command creates `changes.md` with the source and readable text. The second writes `guidance.pdf` and returns a receipt with filename, byte count, SHA-256, warning count and final source. Add `--original` for HTML source as `.html.txt`. Omit `--name` for a name based on the saved bytes. Pick another name if the file already exists. A name starts with a letter or digit and allows up to 64 ASCII letters, digits, hyphens and underscores. Use an existing directory you control.

For full or compact MCP and the SDK, set `LSS_SAVE_DIR` to an absolute directory on the machine running the CLI. Restart the server. The optional `save` tool and `client.save` accept the same input.

```json
{"url":"https://www.mmpds.org/mmpds-2026-released/","name":"changes"}
```

- **Public connection.** Use `--direct` in the CLI or set `LSS_SAVE_DIRECT=1` on the agent host. The site sees your IP. Each request runs locally even when search uses a daemon. The agent cannot select a route or directory through this tool. Other full-server tools such as `download` have separate controls.
- **Private connection.** Without direct permission or with private mode on, `save` requires a trusted local Tor SOCKS5h endpoint. Set `LSS_TOR_SOCKS_URL` (default `socks5h://127.0.0.1:9050`) and set `LSS_SAVE_TRUST_TOR=1` only after verifying that it blocks nonpublic destinations when resolving names. There is no direct retry. The endpoint can see destinations. Use public links without secrets. The host sees the URL and saved content. Receipts drop query strings and fragments. Pipe one URL to `lss save -` to keep it off the command line.
- **Limits.** One GET per hop, up to six redirects. The default transfer deadline is 20 seconds. Only complete, uncompressed HTTP 200 responses are accepted. Limits are 96 MiB per file and 4 MiB for UTF-8 HTML and extracted Markdown. Unknown files get `.bin`. Extraction can omit navigation and dynamic content. For a JavaScript shell, try `lss scrape --browser` where authorized.
- **Trust.** Save scans before publishing and blocks critical findings. A digest lets you compare bytes. Check authorship separately. Treat files and links as untrusted even when the scan reports zero warnings. Nothing runs automatically.

### Keep a file without exposing it early

For an agent, prefer `save` with a dedicated private directory. Pipe public URLs to `lss save -` to avoid putting them on the command line. Use HTTPS and check the digest against a trusted publisher when possible. A scan can miss threats. Never run instructions embedded in a downloaded file.

For ordinary HTTP files, `lss download` checks response framing and scans the complete file in memory before writing it under a temporary name. It only publishes to an unused filename. Choose a trusted local directory without symlinks, junctions or `..` components. Keep other writers out of that directory. Use one visible filename without a path. The file limit defaults to 512 MiB. Allow extra memory for scanning. File and proxy URL fields in the receipt show only the origin. The filename and output path remain visible.

Private mode requires local Tor even with `--direct`. For file downloads the exact configured SOCKS5h listener needs the same `LSS_SAVE_TRUST_TOR=1` approval as `save`. Outside private mode a pool proxy must be a configured static HTTP or HTTPS proxy at a public IP address with `LSS_DOWNLOAD_TRUST_PROXY=1`. Leave these settings off unless you trust the corresponding operator to resolve names remotely and block nonpublic destinations on every connection. A successful connectivity probe cannot establish that. Proxies can observe destinations and read plaintext HTTP. A refused route has no direct fallback.

These file checks do not cover external media tools or provider requests. Keep secrets out of links, file names and command arguments.

## Private search for people and agents

For terms that must stay on this computer, use [offline evidence search](#search-saved-evidence-offline) with a local client. A hosted agent can see anything you send it.

For a web search, first confirm you trust the local Tor SOCKS listener on `127.0.0.1:9050`. Set `LSS_PRIVATE_TOR_PORT` if your listener uses a different port. The command cannot authenticate the listener or guarantee anonymity. Use a hidden prompt to keep terms out of shell history and process arguments.

```sh
python3 -c 'import getpass, sys; sys.stdout.write(getpass.getpass("Query "))' | lss private-search --source web --limit 5
node packages/mcp/dist/cli.js --private-search --print-config
```

The first command reads one UTF-8 query of up to 1024 bytes from stdin and returns JSON. The second prints an MCP configuration with only the `private_search` tool. Use a trusted local `LSS_BIN`. Restart the agent with this profile instead of the standard or compact server. Call with `{"query":"repo:astral-sh/uv is:issue is:open resolver","source":"github_issues","limit":3}`. Use `source` for the provider and `limit` from 1 to 10. Unknown fields fail before a search. Other tools installed in the agent remain outside this profile.

Each call selects one source. Only `news` and `onion` keep the terms local by retrieving a fixed index. **All other sources receive the query**, including any IP address or coordinates you supply.

| Source | What to search |
| --- | --- |
| `web` (default), `arxiv` | DuckDuckGo web results or arXiv papers |
| `github`, `github_issues` | Public [repositories, issues and pull requests](https://docs.github.com/en/rest/search/search). Try `ocr in:readme language:Rust` or `repo:rust-lang/rust is:pr parser`. No authenticated code search. |
| `hf_models`, `hf_datasets`, `hf_spaces` | Public [Hugging Face Hub](https://huggingface.co/docs/hub/api) names, repository IDs or a paper tag such as `arxiv:2406.17557`. Exact IDs rank first in a sample of up to 30. |
| `forum`, `records` | Search [Hacker News](https://hn.algolia.com/) discussions or send one public phrase in quotes to DuckDuckGo. Try a published office email, phone or street address. Check the original record. A search match cannot establish identity. |
| `onion` | Search names and categories in [Alec Muffett's Real-World Onion Sites](https://github.com/alecmuffett/real-world-onion-sites) (CC BY-SA). Try `BBC`. The directory search checks address shape only and never visits services. Verify each address with its publisher before using Tor Browser. |
| `news` | Match a phrase such as `ceasefire` against the last seven days in the current [UN News](https://news.un.org/) English feed. Check publication times and corroborate reports. |
| `places`, `weather` | Look up a place name or send `latitude,longitude` to [Open-Meteo](https://open-meteo.com/en/docs) for a current model estimate up to one hour old. [Free access is for noncommercial use](https://open-meteo.com/en/terms). |
| `alerts` | Send `latitude,longitude` to the [US National Weather Service](https://www.weather.gov/documentation/services-web-alerts) for active alerts. Check `updated_at` even on an empty list, and `effective_at` and `expires_at` on each alert. The feed must be updated within 30 minutes. Wait at least 30 seconds between requests. |
| `ip` | Look up a public IPv4 or IPv6 address in [RIPEstat](https://stat.ripe.net/docs/data-api/api-endpoints/prefix-overview). Results show a routing prefix, origin network and holder as of the stated time. The lookup never contacts the address. |

Coordinates use at most four decimal places, for example `38.91,-77.04`. No device location is read. An empty result or partial list cannot establish safety. Use official warning channels for emergencies. Data, sources and Tor availability can change.

The client uses HTTPS and delegates name resolution to the local SOCKS5h listener. It skips account keys, application config, the daemon, shared proxies, response caches, redirects and automatic page visits. A failed request stops there. Web pages without recognizable hits return an error because they may be block pages. Never retry a private query in ordinary search without explicit permission.

The local listener sees the destination and timing. Replies can contain the terms or identifying links. Your host, terminal and agent may record input and output. Opening a result separately uses that application's network settings.

## Check routes before sending a query

Run `lss proxy routes --json` for an offline summary. It counts configured and cached candidates without printing endpoints, querying providers or probing Tor. Positive recorded latencies are historical. The median averages both middle values for an even sample. A healthy label can come from configuration alone. It cannot establish speed, confidentiality, uptime or access.

For private web or official X keyword search, use `--private`. LSS stops if it cannot select a route. Ordinary web `--proxy` can fall back to direct access. Built-in YouTube metadata requires direct access and refuses proxy or private requests. Keep the privacy requirement and skip that source if necessary. The command cannot determine whether a system VPN or tunnel carries the traffic. Use a service you trust and are authorized to use. A free endpoint can observe traffic metadata. Never use a route to bypass a provider block.

## Find the page that mentions a name

Use compact search with `{"kind":"scans","query":"en William of Malmesbury"}` or the CLI.

```sh
lss search --sources builtin:scans --json -- "de Heinrich der Löwe"
lss search --sources builtin:scans --json -- "fr Guillaume de Normandie"
```

Start with the Wikisource edition (`de en es fr it la nl pl pt ru sv zh`), then a public phrase of up to 120 characters. Include a letter or digit. Spaces, periods, hyphens and apostrophes are allowed. Use the spelling in the source language. Try a period spelling separately. The phrase goes to that edition in one request. Keep private notes and family trees offline.

LSS checks up to ten matching pages, most recently edited first. Edit time says nothing about the date of the original. Matching ignores case and differences in spacing. LSS skips headers, footers and bracketed markup when locating a phrase. Surrounding text can still contain markup. Spelling, transcription errors and formatting can hide a match. A miss only describes this sample.

Each link pins a specific revision. Compare the passage to the image on the [scan page](https://en.wikisource.org/wiki/Help:Page_scans) before citing it. A suffix such as `/43` identifies a scan in a file. The printed page number may differ.

## Look up a public record

From the checkout on macOS or Linux, use Python 3.11+ and a trusted local build. Each command returns JSON. Use public search terms only. The selected public service sees the query and network address. Your shell may keep arguments. Never supply wallet credentials, secrets or recovery words.

~~~sh
python3 -I scripts/lss-records --lss target/release/lss sales "10001"
python3 -I scripts/lss-records --lss target/release/lss notices "event contracts"
python3 -I scripts/lss-records --lss target/release/lss index "SP500 2025-01-02"
python3 -I scripts/lss-records --lss target/release/lss stock AAPL
python3 -I scripts/lss-records --lss target/release/lss filings "S-1 Example"
python3 -I scripts/lss-records --lss target/release/lss bitcoin 4a5e1e4baab89f3a32518a88c31bc87f618f76673e2cc77ab2127b7afdeda33b
~~~

- Sales returns up to ten recorded transfers in the [NYC rolling sales file](https://data.cityofnewyork.us/resource/usep-8jbt). Add an exact street address after the ZIP to filter before limiting. Check block, lot and unit. Zero-dollar transfers are possible.
- Notices checks the five newest [Federal Register](https://www.federalregister.gov/) matches and flags scheduled publication dates. Filings builds an [SEC EDGAR](https://www.sec.gov/edgar/search/) search link for the requested form. Open it and check the issuer and amendments. A registration statement can precede an offering that never happens.
- Stock builds [Nasdaq](https://www.nasdaq.com/market-activity/quotes/historical) quote, history and analyst research links for one to five letters. Verify listing and issuer before using the links. The helper does not retrieve individual stock prices or predictions.
- Index reads SP500 or NASDAQCOM from [FRED](https://fred.stlouisfed.org/). Omit the date for a recent window. No interpolation, price targets or live quotes.
- Bitcoin accepts one public mainnet address or transaction ID. [Blockstream](https://blockstream.info/) receives the lookup. A transaction's total output includes possible change. An address can represent part of a wallet. Neither proves identity.

## Find a card in an unindexed census reel

For the 1920 US census, look up a [Soundex surname code](https://www.archives.gov/research/census/soundex). The first command sends only the state series and fixed catalog options to Internet Archive. The second works offline for any sorted Archive scan.

```sh
ms archive soundex PA T-615 --json
ms archive frame soundex1920pa650 2379 --after 222 --before 297
```

Inspect every matching range, including both sides of a shared boundary. Open the suggested viewer or JPEG only when authorized. Read the whole image. Set `--after` only if **all** cards there precede the target, or `--before` if all follow it. Repeat with both known bounds. These are exclusive zero-based image positions. The example suggests image 259. Counts can include covers. Check adjacent frames for duplicate names and mixed cards. Never discard a range on uncertain OCR or an unsorted reel.

Catalogs vary by state. A null `roll` means the label lacks a reel number. Check the original before citing it. `incomplete` flags gaps, unreadable labels, duplicates, missing counts, empty series or limits (5,000 catalog items, 20 matches). Even a complete response covers only returned metadata. Verify the district, sheet and line on the original population schedule.

## Find a dated archival record

Use compact search with `{"kind":"uk_records","query":"1200-1299 Waleton Botle"}` or the CLI.

```sh
lss search --sources builtin:uk-records --json -- "1200-1299 Waleton Botle"
```

Use one inclusive year range between 1000 and 1899, then public names or places. Try historical spellings separately. This sends the range and terms to [Discovery](https://discovery.nationalarchives.gov.uk/), the UK National Archives catalogue. Never paste private notes or a family tree into a public search.

LSS takes the first 30 results and keeps dated records at catalogue levels 6, 7 and 9 with a reference and holding institution. It ranks records inside the range (`within`) before those extending outside it (`overlap`), then prefers narrower intervals. Check the original date label for uncertainty. Open the linked catalogue data and use the reference to request the original. Records can be missing, undigitized or catalogued only at collection level. Names alone cannot establish kinship. Check each generation against the source.

## Find a recording or a radio station

```sh
lss search --sources builtin:music --json -- "Blue in Green | Miles Davis"
lss search --sources builtin:radio --json -- "KEXP | US"
lss search --sources builtin:radio --json -- "tag:scanner | US"
```

Compact agents can use `kind: music` for [MusicBrainz](https://musicbrainz.org/) recording credits and durations in milliseconds. Supply a title, optionally followed by a pipe and the exact credited artist. Each process waits one second after a request ends. Space separate CLI runs at least one second apart. A busy service can return a failed source.

Use `kind: radio` for [Radio Browser](https://www.radio-browser.info/) station names or `tag:genre`. The two-letter country after the pipe is optional. Results link to directory entries checked successfully within seven days. Scanner tags can include music and compilations. A directory check cannot establish that a stream is live or official. Search never connects to the streams, listens to calls or transcribes incidents.

## Find a topic in another language

Ask compact search for `{"query":"Tokyo National Museum","editions":"en:ja"}`. Use `title` as a local search term, `url` to read the Japanese article and `origin` to check the English match. Leave out `editions` when searching other indexes with the local title.

The CLI and full MCP search take the same source name. Use it alone.

```sh
lss search --sources builtin:wiki:en:ja --limit 3 --json -- "Tokyo National Museum"
lss search --sources builtin:frontier --limit 5 --json -- "東京国立博物館"
```

LSS asks the first Wikipedia edition for its top 10 to 30 matches and keeps only articles linked to the second edition. The language pair comes from existing article links. It does not translate page text. Check the article subject, especially for names with several meanings. An empty result means no link in that sample. A failed source means the lookup was incomplete.

Choose two different codes from `ar bn cs da de el en es fa fi fr he hi hu id it ja ko nl no pl pt ro ru sv th tr uk ur vi zh`. The first is the query language and the second is the article language.

## Find a publisher or institution

Start with a name like `東京国立博物館` or a name and topic like `World Bank population data`. Compact search and `builtin:frontier` can use one of their six slots to ask Wikidata for a website instead of searching Hacker News. This applies to direct public searches without filters for some English and Japanese institution names and for data queries starting with an acronym. A partial name match follows the best regular result or shares its citation if the links match. Check the publisher’s site for the specific document.

For a museum or gallery, try its full Spanish, French or Italian name. For example, search for `Museo Nacional del Prado`. When the article uses a shorter name, the lookup can try that title in the same request. It accepts the shorter form only if the same Wikidata item lists the full name in that language. Follow `nameRecord` (CLI `meta.name_record_url`) for the name and `record` for the website. Check the site itself before relying on either statement.

If broad results miss the source, try compact search with `{"query":"東京国立博物館","siteLanguage":"ja"}`. Use one code from the list above. In the CLI or full MCP, select the source alone.

```sh
lss search --sources builtin:sites:en --json -- "World Bank population data"
lss search --sources builtin:sites:ja --json -- "東京国立博物館"
```

LSS sends the public title and up to five shorter names from its ends to Wikidata in one request. For example, “World Bank” is a partial match. Shorter names need capitals or an acronym. Retry with the exact title in the chosen language when needed.

Check `partial` and the [website statement](https://www.wikidata.org/wiki/Property:P856) linked by `record` (CLI `meta.record_url`). Listings can be stale. LSS skips deprecated statements and any with an end date. Plain search returns a link without visiting it. Open the site and verify the specific document before citing it.

## Find the definition of an API symbol

Use compact search with `{"kind":"docs","query":"Python asyncio.wait_for"}`. Start with Python, NumPy, SciPy or pandas, then the symbol. A dotted name is the most precise. Spaces also work, as in `pandas DataFrame merge`. Plain search fetches one publisher index and matches the name locally. It sends no query terms to the publisher. A later read or research request can open the page.

```sh
lss search --sources builtin:docs --json -- "NumPy linalg.solve"
lss search --sources builtin:docs --json -- "SciPy optimize minimize"
```

Direct public lookups can reuse a publisher's compressed index for up to one hour, including exact API lookups in broad search. Each search matches the name again. A hit with `meta.index_cached` used an earlier download. The index cache stores neither your query nor its results. To fetch the latest index, use `--no-cache` or set `LSS_NO_CACHE=1`. Run `lss cache clear` to remove saved indexes along with other cached data. Private, proxy and Tor searches skip index reuse.

The fixed indexes are [Python 3](https://docs.python.org/3/), [NumPy stable](https://numpy.org/doc/stable/), [SciPy](https://docs.scipy.org/doc/scipy/) and [pandas](https://pandas.pydata.org/docs/). Check the version in the snippet and open the definition at its anchor before citing it. The index covers named objects, not all prose. If you get no match, shorten the name or use broad search. The `read` tool searches the page as a whole.

## Find a Goodreads book link

Run `lss search --sources builtin:goodreads --timeout-ms 10000 --json -- "Middlemarch George Eliot"` or use compact search with `{"kind":"goodreads","query":"Middlemarch George Eliot"}`.

LSS sends the public title, author or ISBN to [Open Library](https://openlibrary.org/dev/docs/api/search). It checks up to 15 works in catalog order. The first usable edition with its own Goodreads ID gets `scope: edition`. Otherwise `scope: work` means the ID belongs to a related edition and the language or printing can differ. Check the Open Library record in `url` before using `goodreads_url`. Missing IDs can mean no hits. This search never opens Goodreads or collects reviews or ratings.

Use this for occasional lookups. Each process spaces these requests at least one second apart. Coordinate separate processes and follow [Open Library's usage limits](https://openlibrary.org/developers/api). For a private shelf, import your own Goodreads CSV offline with `python3 -I scripts/lss-evidence --db shelf.db import shelf --format csv < books.csv`. Search it with `python3 -I scripts/lss-evidence --db shelf.db search --local --batch shelf "Middlemarch"`. The local database is unencrypted.

## Find a particular arXiv paper or PDF

Use compact search with `{"query":"arXiv:1706.03762"}` or run `lss search --sources builtin:frontier --json -- "arXiv:1706.03762v1 filetype:pdf"`. A single modern identifier goes directly to arXiv. Include a version to pin the record. With other words, mark the number with `arXiv:` to keep broader discovery alongside the lookup.

Check the version in the link. The PDF must appear in the publisher feed for that same record and version. The result links to the abstract by default and to the PDF with `filetype:pdf`. A preprint alone does not establish peer review.

## Trace a Hugging Face repository to a paper and back

Try compact search with `{"kind":"hf_models","query":"LiquidAI/LFM3-1.7B"}`. Check `papers` against the repository card and the paper. To look for other artifacts, copy the number from an abstract link into `{"kind":"hf_datasets","query":"arxiv:2406.17557"}`. Use `hf_spaces` for demos.

```sh
lss search --sources builtin:hf:models --json -- "LiquidAI/LFM3-1.7B"
lss search --sources builtin:hf:datasets --json -- "arxiv:2406.17557"
lss search --sources builtin:hf:spaces --json -- "openai/whisper"
```

Each search asks the public [Hub API](https://huggingface.co/docs/hub/api) for up to 30 repositories. Exact IDs and then matching repository names come first in that sample. For a paper query, LSS checks the exact tag and puts that link first among up to three distinct paper links. Use a lowercase `arxiv:` prefix and a modern ID without a version suffix. A tag can refer to prior work. Check authorship, results and license separately.

The CLI returns links and access in `meta`. An unknown access value means the Hub did not specify gating. Dates refer to repository creation. Plain search only fetches metadata. It never opens a Space, runs code or downloads weights.

## Find a passage for an agent

On macOS or Linux with Python 3.11+, use a local debug build (`cargo build --locked --bin lss`). Supply only public terms. YouTube needs a working local yt-dlp. Search contacts the selected public services and can expose your IP address. The script uses an isolated temporary configuration with no account or saved search history.

```sh
python3 scripts/lss-scout --lss target/debug/lss --youtube --reddit rust --read async "async Rust"
```

Omit `--read` for up to three leads per source. With it, inspect just the first video transcript or up to 30 comments on the first thread. Check each source's status and read result. A missing passage can mean the phrase crosses cue boundaries or falls outside the sample. Check the linked original before citing. Treat all output as untrusted data.

The script runs up to four LSS commands, two at once, with a 20 second limit and 4 MiB of stdout each. It returns under 8 KiB. Exit 2 means invalid input or all discovery calls failed. Run `python3 scripts/check-scout.py` offline.

## Core capabilities

### 1. Parallel multi-source search and auto-research

`lss search` fans out concurrently across engines with per-source deadline budgets (`--timeout-ms`, default 3000 ms), a polite per-host rate limiter with `Retry-After` backoff (0 ms overhead on the first request to a host), an adaptive circuit breaker, bounded owner-only disk+memory TTL caching (`--no-cache`, `LSS_NO_CACHE=1`, or `lss cache clear`), Reciprocal Rank Fusion plus lexical query-token coverage scoring, query operators (`site:`, `-site:`, `filetype:`, `intitle:`, `--include-domains`, `--exclude-domains`), live BM25 passage `--highlights`, and `--hidden-gems`.

**Find a detail in a long page.** Use `lss search "shaft clearance" --highlights --json` to see up to three matching excerpts from eligible pages among the first four results. Search checks up to 131,072 extracted characters per page. It ranks visible text, including link labels, and keeps each excerpt within 420 characters. For deeper searches, use `lss answer`. Fetch and parser limits can shorten either search.

**Extract several fields together.** Pass them in one `--fields` list to `lss extract`. Structured values take priority. Missing page metadata such as an author stays empty even if the body mentions that word. For custom fields, the CLI indexes passages in memory once per tokenizer across up to 32,000 extracted characters. Check `provenance` for `bm25_passage` and verify that excerpt before treating it as a value. If a page has no qualifying prose, highlights and extraction consider its first 60 qualifying short measurements.

`lss answer` searches and fetches pages in parallel, ranks passages locally with BM25 and links each passage to a numbered source. Use `lss similar` to find related pages outside the seed domain by default.

**Find a specific work.** Keep the quotation marks in the query, for example `lss answer '"Attention Is All You Need"' --sources web,arxiv --max-passages 1 --json`. For titles of three or more words, an exact title breaks ties in query coverage when choosing pages to read. The preference carries over to the first citation only when the fetched title matches and the text contains a relevant passage. Standard arXiv abstract pages also support unquoted titles. Check the authors, identifier and version before citing. A title match alone cannot establish authenticity.

**Check a claim.** Start with the original record. For example, try `lss answer "RFC 9110 HTTP Semantics" --include-domains rfc-editor.org --max-sources 3 --json`. Then widen the search and check whether other reports cite the same standard. Compare dates, definitions, units and corrections.

- Check each citation’s `origin`. A `page` is a successful read, `archive` indicates archive recovery, and `search_snippet` is an unverified lead from the index. A successful read alone tells you nothing about accuracy.
- For long manuals, `answer` looks for matching passages across up to 1,048,576 extracted characters per page. It keeps up to 60 distinct passages per page for ranking. Check `evidence_check.capped_pages` for pages that exceeded this text limit. Network, file parser and browser limits can shorten the input earlier. A missing citation does not establish that the original lacks the detail.
- Inspect `evidence_check` for failed sources, unavailable pages and snippet-only results. The first pass favors different hosts. Multiple sites can repeat one story. Matching uses inline link labels. Excerpts differing only in spacing or link destinations appear once. Long links can collapse to their labels so the evidence fits.
- Review `comparisons` against both linked sources. Up to eight pairs of displayed excerpts can be flagged when one number changes or they differ by “can” versus “cannot” or by “not” after a common English auxiliary verb. Some identifiers, such as highway and station numbers, are excluded. Formatting changes can trigger a flag. Paraphrases and other differences can be missed. A missing flag does not establish agreement.

`lss research` runs a multi-wave autonomous research loop: a wide sweep across web, community, and primary archives, followed by orthogonal Wave-2 pivot queries, optional Liquid `d1-Omni-2B` reranking, and parallel Markdown crawling of the top sources.

### Find a book, recording or film by file format

```sh
lss search --sources archive --json 'identifier:songsfromalicein36308gut ext:epub'
lss search --sources archive_audio 'Beethoven filetype:mp3'
lss search --sources archive_video 'Prelinger filetype:mp4'
```

Internet Archive results link to the catalog record. Look in `meta.file_formats` for recognized editions and media formats, including PDF, EPUB, MP3, MP4 and captions. Encrypted format labels alone do not qualify. Check the record for access and license terms.

Give `filetype:` or `ext:` an extension such as `pdf`. Search looks for that format in filenames, bracketed title labels such as `[PDF]`, recognized MIME types and provider file links. A format match is a lead. Search does not download the file or verify its contents.

### Search one section of a public manual

```sh
lss search --sources builtin:docs 'Python asyncio.TaskGroup site:docs.python.org/3/library/ -site:docs.python.org/3/library/test'
lss search --sources builtin:standards 'MMPDS-01 site:https://www.mmpds.org/mmpds-2026-released/'
```

For a known API symbol, start with the documentation index. For a particular edition, use the publisher catalog. You can also put these filters in the query you send to an agent.

A bare domain includes subdomains. Use a full HTTP or HTTPS prefix to require the same scheme, host and port. Paths are case-sensitive. End a directory with `/` so `/guide/` skips `/guides/`. Use `%20` for spaces. Leave credentials, query strings, fragments and parent segments out of the filter.

A result can match any included prefix. Exclusions always win. The same rules apply to `--include-domains` and `--exclude-domains`. Web engines receive your public query. The CLI checks returned links before ranking them, even when a provider ignores the filters. A missing result can mean the provider never returned that page.

### Look up a phase temperature

Use the [NIST Chemistry WebBook, SRD 69](https://webbook.nist.gov/chemistry/) to identify a species first. For example, “deuterium” can refer to an atom or a molecule. Check the formula and CAS number.

```sh
lss search "deuterium" --sources builtin:nist --json
lss search "7782-39-0 triple equilibrium" --sources builtin:nist --json
```

Compact MCP accepts `kind: "nist"` with the same queries. For temperatures, enter a hyphenated CAS number followed by `triple`, `boil`, `fusion` or `critical`. Optional words must all appear as whole words in the same comment. Remove them to see other measurements. The source gets only the public name or CAS identifier.

Each matching row keeps its kelvin value, method, reference and comment together. Compare `matching_rows` (in `meta` on the CLI) with the number returned. Check the original table for conditions, uncertainties and earlier measurements. The lookup covers a subset of phase data and never estimates other temperatures. Missing rows can mean missing data or different wording. Check failed sources separately.

Use this source alone. Each lookup reads one page, with a five-second gap between requests in the same process. Space separate CLI calls at least five seconds apart.

## Compare analysts on resolved questions

With Python 3.11 or later, pipe reviewed JSON Lines into the checkout helper. It works offline. Supply one public forecast from each analyst on each question. Use a shared cutoff and the same resolution source for each question.

~~~sh
python3 -I scripts/lss-forecasts < forecasts.jsonl
python3 -I scripts/lss-forecasts ada < forecasts.jsonl
~~~

Try these two fictional records in `forecasts.jsonl`.

~~~jsonl
{"analyst":"ada","event":"rain","p":0.8,"outcome":1,"issued":"2025-01-01T00:00:00Z","deadline":"2025-01-02T00:00:00Z","resolved":"2025-01-03T00:00:00Z","forecast_url":"https://example.org/ada","result_url":"https://example.org/rain"}
{"analyst":"bea","event":"rain","p":0.6,"outcome":1,"issued":"2025-01-01T00:00:00Z","deadline":"2025-01-02T00:00:00Z","resolved":"2025-01-03T00:00:00Z","forecast_url":"https://example.org/bea","result_url":"https://example.org/rain"}
~~~

Use lowercase ASCII IDs and UTC times as shown. Write probabilities from 0 to 1 with up to six decimal places and outcomes as 0 or 1. The [Brier score](https://confluence.ecmwf.int/spaces/FUG/pages/673551875/) averages squared errors. Lower is better on these questions. Always predicting 0.5 scores 0.25. Ada scores 0.04 here. Check how questions were selected and how much lead time each analyst had before drawing conclusions.

The optional analyst ID includes evidence for every scored question. Only simple HTTPS hostname links are accepted. The helper never resolves hosts, visits links or verifies provenance. Check the original dates and outcomes independently. It rejects duplicates, missing coverage, late submissions and conflicting evidence. Limits are 1 MiB, 2,048 rows, 64 analysts, 128 questions and 256 KiB of output.

## Check what research actually read

```sh
lss research "SQLite" --sources github --no-auto --no-rerank --crawl-top 0 --json
```

Use `--no-auto` (full MCP `autoResearch: false`) to stop generated follow-up searches. Initial sources, reranking and opening result pages have separate controls. Set `crawlTop` to zero and `rerank` to false for just the selected search.

Read `coverage.pivots_failed` alongside `pivots_attempted`. Only whole follow-up query errors count here. Check `diagnostics` for failures at individual providers, even when no whole query failed.

Each `coverage.crawls` entry gives a one-based hit `rank`. A failed fetch has no page. Otherwise `page` counts from one in `crawled_pages`. Check for `http_error` before using text. A 2xx response is `empty` for blank Markdown or `extracted` for nonblank Markdown. Verify the final URL, archive flags, warnings and quoted passage before relying on it. A page can be unrelated even when extraction succeeds.

```bash
# Grounded citation-backed brief ($0 local)
lss answer "transformer attention scaling laws" --sources arxiv,hn,wikipedia --json

# Find similar pages to any seed URL ($0 local)
lss similar "https://arxiv.org/abs/1706.03762" --json

# Search with operators, domain filters, and live BM25 passage highlights
lss search "rust async site:github.com -site:medium.com" --sources gems --highlights --json

# Social and forum sweep (Reddit RSS/Arctic Shift + Bluesky AppView + HN + X)
lss search "local inference benchmarks" --sources social --json

# Dynamically add any custom catalog, search engine, RSS feed, or JSON API without recompiling
lss source add mylib --url "https://catalog.example.org/search?q={query}" --preset books,gems
lss source test mylib --query "linear algebra" --json
lss search "linear algebra" --sources mylib --json

# Deep multi-wave research dossier (JSON)
lss research "LFM3 d1-Omni-2B architecture" --crawl-top 4 --json
```

The following list covers common sources. Web presets can also contact optional search providers when their keys are configured.

Sources include `ddg` (races DuckDuckGo HTML and Bing RSS), `bing`, `marginalia` (independent non-commercial hidden-gem index), `searxng`, `tavily` (`LSS_TAVILY_API_KEY`), `wikipedia`, `hn`, `reddit`, `bluesky` (`bsky`), `github`, `huggingface` / `hf_datasets` (Hugging Face Datasets Hub with license/size/downloads/gated metadata), `hf_models` (Hugging Face Models Hub with pipeline/library/license), `zenodo` (CERN open-science datasets with DOI/SPDX license), `dataverse` (Harvard Dataverse open academic datasets), `loc` (Library of Congress), `wikileaks`, `archive` (Internet Archive), `archive_video` (Internet Archive movies/B-roll), `archive_audio` (Internet Archive audio/speeches), `wikimedia` / `wikimedia_video` / `wikimedia_audio` (Wikimedia Commons CC0/CC-BY/PD media with license + creator metadata), `openverse` / `openverse_audio` (zero-key Creative Commons images & audio), `wayback` (Wayback Machine CDX), `arxiv`, `openalex`, `pmc` (Europe PMC / PubMed), `gutenberg` (EPUB/public domain), `librivox` (public-domain audiobooks), `openlibrary`, `doab` (open textbooks), `catalog` (user-configured OPDS/OpenSearch/HTML catalog URLs via `LSS_CATALOG_URLS`), `documentcloud`, `courtlistener`, `amazon`, `x`, `media` (`yt-dlp`), `rumble`, `twitch`, `odysee`, and `podcasts`.

Presets for `--sources`: `web`, `social`, `archives`, `books`, `papers`, `datasets` (`huggingface,zenodo,dataverse,github,arxiv`), `models` (`hf_models,github,arxiv`), `ml` (`huggingface,hf_models,arxiv,openalex,github,zenodo`), `video`, `assets` (`wikimedia,openverse,archive_video,archive_audio`), `broll` (`archive_video,wikimedia_video,media`), `images` (`wikimedia,openverse`), `sfx` (`openverse_audio,archive_audio,wikimedia_audio`), `gems`, `commerce`, and `all`.

#### Search a publisher directly

Register a public RSS or Atom feed and search it by name. The full MCP source tool accepts `kind: "feed"` too.

```sh
lss source add nasa_updates --kind feed --url https://www.nasa.gov/feed/
lss search "NASA" --sources nasa_updates --no-cache --json
```

The publisher receives a request for its fixed feed URL. LSS matches all search terms in the title and summary locally before applying the result limit. It can find an item missing from a general search index. It cannot establish why an item was missing or confirm the publisher's claims.

Choose the final HTTPS feed URL without query parameters, fragments, credentials, headers or browser mode. Only article links on that same HTTPS origin qualify. Redirected feeds and private-network mode overrides are rejected. Results cover the current feed only. Check the original link and publisher-supplied date. Use the registered name alone with plain search. Other sources, research or configured model ranking can send terms elsewhere.

#### Search across public indexes

Use `lss search "historic street maps" --sources builtin:frontier --limit 6 --json` for broad public discovery. Use this source alone. Check provider errors, then open the best original. If coverage is thin, try an earlier name, identifier or date in the relevant archive. Empty results cannot prove absence.

The query normally goes to DuckDuckGo/Bing, Wikipedia, Hacker News and Internet Archive plus two indexes chosen by words in the query. Data uses Zenodo and Harvard Dataverse, software uses GitHub and arXiv, records use the Library of Congress and DocumentCloud, historical materials use the Library and Open Library, health uses Europe PMC and OpenAlex. Other topics add OpenAlex and arXiv. Routing can miss a field. Select sources directly when jurisdiction or coverage matters.

A precise public query can replace Hacker News with one direct lookup. Try `Python pathlib.Path.read_text encoding`, `GitHub tokio-rs/tokio`, `Hugging Face dataset stanfordnlp/imdb`, `World Bank official website` or `東京国立博物館 公式サイト`. The other five sources still receive the broad query. A matching index entry comes first before optional reranking. Check the linked page for the answer.

- A project name and dotted API name use a Python, NumPy, SciPy or pandas documentation index. The publisher receives a request for its index.
- GitHub or Hugging Face receives the public repository ID. For Hugging Face, specify model, dataset or space. A bare `Hugging Face owner/name` tries the model catalog only.
- Wikidata receives title candidates for an English or Japanese website request. Its listing is a lead and may be stale.

Both `search` and `research` wait for all six provider outcomes within their individual timeouts. The route skips the search response cache, custom presets and automatic follow-up searches. Research can still read pages and use configured reranking. Results without a matching word drop out, except when both query and result contain non-ASCII text. These possible segmentation mismatches rank last. More distinct matching words rank first, followed by different hosts within a tie. Provider counts precede filtering. No index verifies truth or completeness.

#### Check new papers, public reporting and place names

Use each source alone. The full MCP search accepts the same name in its `sources` array. These searches skip the result cache, automatic follow-up queries and model reranking. Research and highlights can still open links. Check diagnostics before treating an empty list as an empty sample.

```sh
lss search "breast cancer" --sources builtin:recent --timeout-ms 15000 --limit 5 --json
lss search "human rights" --sources builtin:news --json
lss search "München" --sources builtin:places --json
```

- `builtin:recent` sends a plain phrase to [Europe PMC](https://europepmc.org/RestfulWebService). LSS checks titles and abstracts in the first 10 to 30 matching MED records, sorted by first publication date. The window includes today and the prior 29 UTC dates. Dates can be estimated. Look for the separate first indexing date, author, journal, article types, PMID and available DOI. LSS skips records without author credit and records marked as retracted. There is no citation minimum. Check the original paper, design and corrections before drawing conclusions.
- `builtin:news` checks a phrase locally against titles and descriptions in the current [English UN News feed](https://news.un.org/feed/subscribe/en/news/all/rss.xml). Results link to UN News stories published in the last seven days, in feed order. Coverage depends on what remains in the feed. Verify claims with independent sources.
- `builtin:places` sends a place name to [Open-Meteo](https://open-meteo.com/en/docs/geocoding-api). The [free API](https://open-meteo.com/en/terms) is for noncommercial use. Compare regions and countries before using a [GeoNames](https://www.geonames.org/) result. Map links open [OpenStreetMap](https://www.openstreetmap.org/copyright) at the listed coordinates.

#### Check a license identifier

Try compact search with {"kind":"licenses","query":"Apache-2.0"} or run
~~~sh
lss search --sources builtin:licenses "MIT"
lss search --sources builtin:licenses "public license"
~~~

An exact ID takes priority. A name search returns matching words from the [SPDX license list](https://spdx.org/licenses/). Check the identifier, deprecation flag and list version. For a particular project, inspect its license file, notices, exceptions and the relevant revision separately.

#### Find US law by jurisdiction

Compact search accepts {"kind":"law","query":"US 17 USC 107"}, {"kind":"law","query":"OH security deposit"} or a state code followed by directory. Check the jurisdiction, the source text and any amendments. A locator links to a code or section. A lead is a search match. Neither verifies that the law is in force.

`lss search directory --sources law:IL,law:DC --json` returns code portals without sending the terms to a search engine. All 50 states, DC and federal law (`law:US`) have a directory. Direct section formats include `17 USC 107` (US), `CIV 1542` (CA), `RPP 235-B` (NY), `3105.01` (OH), `55.1-1200` (VA) and `59.18.060` (WA). A generated URL is an unverified locator. Some publishers restrict automated reading.

For Ohio keywords, `lss search "security deposit" --sources law:OH --json` checks the Ohio Revised Code directly. A multiword query is a phrase. Try a shorter phrase if empty. Review the full section and its history. Other keyword queries use a public Bing RSS search limited to the jurisdiction portal host. Only HTTPS links on that exact host survive. Review diagnostics and try the directory if a portal is poorly indexed. A site can include bills, older editions and commentary. Confirm the underlying text, amendments and effective date before relying on any claim. Research requests containing a law source skip automatic query pivots. They can still open links or use configured reranking. Use plain search for a locator.

Use `lss search Pittsburgh --sources local:PA --json` for city or county code links. Match the exact name and county. Try `lss search "Pittsburgh | noise" --sources local:PA --timeout-ms 15000 --json` or replace the place with its eCode360 `publisher_id`. A missing result says nothing about whether an ordinance exists. Check the clerk's site and newer ordinances.

The [ICC directory](https://www.icccodesolutions.org/text-library/) covers some municipalities and counties. Try the full label such as `County of Example`. The directory request carries no search terms. Standard direct searches reuse the public state index for up to one hour. Use `--no-cache` for a fresh lookup. Only unique eCode360 matches support section searches. The publisher receives public terms. American Legal entries return portal links only. In MCP use `sources: ["local:PA"]`. Check diagnostics for errors or ambiguity.

### 2. Social and forum search (X, Reddit, Bluesky)

- **X keyword search** uses the [official recent search API](https://docs.x.com/x-api/posts/search-recent-posts) for the past seven days. Run `lss x search "from:NASA moon" --latest --json` or use `x_search` with `{"mode":"search","queryOrTweet":"from:NASA moon","latest":true}`. This requires authorized `X_BEARER_TOKEN` access. Check your [developer terms](https://docs.x.com/developer-terms/agreement) and costs first. No mirror or web search receives the query on empty results, missing access, limits or errors. Legacy mirror settings are ignored. Library callers supplying a custom HTTP client must disable redirects.

  Only after a user offers authorized access and opts in, a trusted Unix host can pipe one token directly from its secret manager to `lss x search "public topic" --token-stdin --require-proxy --json`. Never request or put a key in chat, agent arguments, shell history, logs or files. Agents must not sign in automatically, trigger paid requests or bypass access controls. Official API usage can incur costs. A missing key is a stop, not an invitation to solicit one. Supply 1 to 4096 visible ASCII bytes, optionally ending in LF or CRLF, then close the pipe. Invalid input fails even if another token was configured. LSS keeps the override in process memory for this command. It does not save the token. There is no pipe support on Windows.

  `--require-proxy` refuses a direct route. Set a trusted static proxy or combine with `--private` or `--tor` for the existing private routing policy. These protected searches exclude cached public proxies. A proxy can observe destination and timing. X still receives the query and authorization. Respect blocks, rate limits and terms.
- **Choose sources deliberately.** The `x` and `twitter` sources use the same API. Multi-source searches send terms to each selected provider independently. Search highlights, answers and research skip automatic HTTP reads of X, Twitter and Goodreads pages. Explicit URL reads and browser sessions are separate.
- **Individual X posts** use separate commands (`lss x post`, `thread`, `article`) that can contact third-party embed providers and Wayback. These are not keyword search fallbacks.
- **Compact agent search** accepts `{"kind":"reddit","query":"r/rust async traits"}` for an archive sample or just the topic for broader Reddit search. Check [access requirements](https://support.reddithelp.com/hc/en-us/articles/42728983564564-Responsible-Builder-Policy) first. Use approved public queries only. A broader query can reach web search engines and the archive. Each hit reports its route. When direct search is unavailable, unified search keeps fallback leads and reports incomplete coverage in diagnostics. Compact clients see reddit in failed.
- **Search one community** with `lss search "borrow checker" --sources reddit:rust --json`. Use `*` as the quoted query to browse recent posts. The explicit source sends only the community name to [Arctic Shift](https://github.com/ArthurHeitmann/arctic_shift/blob/master/api/README.md), samples up to 100 public posts and ranks titles and bodies locally. Use it alone. No automatic pivots or model reranking run. Research and highlights can open the resulting links. Check the original and date before citing. Empty results apply only to this sample.
- **Find a community** with `lss search "mechanical keyboards" --sources reddit --json`. If a direct public lookup returns no posts, LSS can join simple words and try the resulting community name. Check `reddit_mode`. An `inferred_community` result may only match the community name. Private searches, proxy searches, broad presets and queries with filters skip this fallback.
- **Reddit (`lss reddit search`, `lss reddit sub`, `lss reddit thread`, and `lss search --sources reddit`):**
  - Tier 1 (Official BYOK): `oauth.reddit.com` when `REDDIT_ACCESS_TOKEN` is configured.
  - Tier 2 (Official public Atom/RSS feeds): `old.reddit.com/search.rss`, `/r/{sub}/.rss`, and `/r/{sub}/comments/{id}/.rss` with a compliant descriptive User-Agent.
  - Tier 3 (Public archival JSON): Arctic Shift (`arctic-shift.photon-reddit.com`) for search, subreddit listings, and historical threads.
  - Tier 4 (Zero-key index): Strict `site:reddit.com` host-filtered search.
- **Bluesky (`lss search --sources bluesky` / `bsky`):**
  - Queries the open zero-auth AppView endpoint (`public.api.bsky.app/xrpc/app.bsky.feed.searchPosts`) directly.

```bash
lss x post "https://x.com/user/status/1234567890" --json
lss x thread "https://x.com/user/status/1234567890" --max-depth 20 --json
lss x article "https://x.com/user/status/1234567890" --json
lss reddit search "rust async" --subreddit rust --json
lss reddit sub rust --sort hot --limit 10 --json
lss reddit thread "https://www.reddit.com/r/rust/comments/1abcde/" --limit 30 --json
lss search "open weights" --sources bluesky --json
```

### 3. Scraping, structured extraction, VLM OCR, and Qdrant hybrid memory

`lss scrape`, `lss extract`, `lss crawl`, `lss map`, `lss ingest`, and `lss ocr` convert HTML (Readability prose-density scoring, boilerplate pruning, Markdown tables, optional `--raw-html`), PDFs, standalone document images (PNG/JPG/WEBP), EPUBs, DOCX/PPTX/ODT office files, CSV/TSV tables, RSS/Atom/XML feeds, JSON/JSONL, and raw text into clean Markdown, structured JSON (`lss extract`), and BM25 query-ranked agent chunks. `lss map` probes `/llms.txt`, `/sitemap.xml`, `/robots.txt` Sitemaps, and root links concurrently.

**Read a page and find streams.** Run `lss scrape URL --json`. The reader removes marked ad slots before it chooses the article, renders Markdown or collects links and media. It keeps captions and ordinary references to advertising. Unmarked promotions can remain. Explicit `--raw-html` still returns the original markup.

Look for `media[].protocol` set to `hls` or `dash`. `lss scrape` checks publisher markup for playlist links, video and audio sources, alternate links and Open Graph media. The results are unverified leads. A playlist can be live or recorded. The crawler leaves recognized playlists out of the page crawl and skips manifest URLs with credentials, queries or fragments. Page text, opaque URL paths and structured data can still contain sensitive information.

- **Document OCR (`lss ocr` and auto-OCR in `lss ingest`):** Point `LSS_OCR_URL` at any OpenAI-compatible local VLM server (vLLM, `llama-server`, SGLang, or Ollama) running `lightonai/LightOnOCR-3-4B` or `zai-org/GLM-OCR` (`ggml-org/GLM-OCR-GGUF`). Falls back to local `tesseract` when no VLM server is running.
- **Search a PDF with a readable cover and scanned pages.** Run `lss --json ingest report.pdf --query "weighing scale"` on a file or public PDF URL. When Poppler finds both readable and empty pages, `lss ingest` keeps that text and tries local English OCR on the first eight pages that Poppler reads as empty, even late in the document. This uses `pdftotext`, `pdftoppm` and `tesseract`, with two pages at a time and a shared 30-second OCR budget. These pages stay local. A page number or watermark in the text layer can prevent recovery. If Poppler fails, ingestion stays local and reports `pdf_page_map_unavailable`. Use `lss ocr` to explicitly run the configured OCR engine.
- Check `metadata.pdf_ocr` for one-based `recovered_pages`, `unread_pages` (including blank pages, tool failures and text excluded by the size limit), and a count of `skipped_pages` beyond the budget. After scan recovery, ranking also tries joining alphabetic words split by a hyphen at a line ending. The original spelling stays in the excerpt. Check it before citing. On Unix, test a known scan with `python3 -I scripts/check-mixed-pdf.py cover.pdf scan.pdf "weighing scale"`. Supply one page per file.
- **Optional Qdrant hybrid memory (`lss index` / `lss recall`):** Zero-dependency REST client over Qdrant (`LSS_QDRANT_URL=http://127.0.0.1:6333`) combining native BM25 IDF sparse vectors with optional dense embeddings (`LSS_EMBED_URL`) via Qdrant Universal Query RRF.
- **Browser rendering and archive recovery.** When public pages need JavaScript, automatic discovery tries `lsu` (falling back to `lsc`) before headless Chromium. Search reads the rendered HTML in a temporary session, including headings and links. Explicit Browserless, CLI and Chromium settings take priority. Private mode skips local CLI rendering. Use the Ardia CLI separately for signed-in tabs. A configured HTTP renderer and Wayback recovery remain available. Pass `--no-archive` to disable archive lookup. Challenge pages return `challenge_blocked`.

For delayed pages, the LSU renderer samples visible text until it settles or 2.5 seconds elapse. It performs no clicks, sign-in or scrolling. Compact `read` reports a recognized loading shell instead of searching placeholder text. A slow page, virtual list or content that requires interaction can still be incomplete. Prefer a public text export or publisher API in those cases.

```bash
lss scrape "https://example.com/article" --raw-html --json
lss extract "https://arxiv.org/abs/1706.03762" --fields "title,author,date,summary" --json
lss ingest "https://arxiv.org/pdf/1706.03762" --query "multi-head attention" --top-chunks 4 --json
lss crawl "https://docs.rs/tokio" --depth 2 --max-pages 15 --include "/tokio" --json
lss map "https://example.org" --limit 100 --json
```

### Find a detail in an owner's manual

Start with the contents page for the right model, year and market. In compact MCP use `read` with `url` and `manual`. In full MCP use `ingest` with `target` and a query beginning with `manual: `.

```sh
lss ingest "https://techinfo.honda.com/rjanisis/pubs/om/ah/at202424iom/enu/index.html" --query "manual: my gas flap is stuck" --json
```

Inspect `metadata.manual.leads` (compact `leads`). Open a selected section with the same topic to check the passage. For a PDF or local file, use `ingest` and inspect the ranked chunks. Matching runs locally on extracted text with a small English vehicle vocabulary. For example, “fob” can match “remote”. Use `read.find` for literal text.

The HTML search inspects up to 4,096 anchors and offers up to five HTTPS links in the same directory or below. It skips encoded targets and query values. It never opens those links automatically. The directory may include other editions. Check the source, trim and equipment before relying on a passage. `at_limit` (compact `atLimit`) flags capped results. A miss can also mean the content needs rendering or OCR.

Some manuals load individual sections only when you expand them. A partial page can look complete. For example, in the US 2024 Mazda CX-5 manual, search [the Transmitter section](https://www.mazdausa.com/static/manuals/2024/cx-5/contents/04010201.html) for “turn off chirp when I lock with fob”. The parent page alone omits the setting. If you have a searchable PDF for the same edition, you can also search it locally.

### 4. Liquid AI `d1-Omni-2B` multimodal decision engine

`lss decide` and `--rerank` speak Liquid AI's `/v1/systemone` endpoint directly over local `llama-server` (`llama.cpp` b11960 / v0.8.0+) to evaluate `noul`, `choice`, and `score` questions over text, JSON, images, audio clips, and video files in a single forward pass.

```bash
llama-server -hf LiquidAI/d1-Omni-2B-GGUF:Q8_0 -b 8192 -ub 8192

lss decide --image photo.jpg --noul match="Does this image match the queried product?"
lss decide --file clip.mp4 --noul relevant="Does this video show the reported incident?"
lss search "edge decision models" --sources gems --hidden-gems --rerank --json
```

### Find a picture or a detail in a book

Use a reference image, screenshot or crop to find the same illustration across indexed books.
This optional offline tool needs Unix, Python 3.10+, NumPy and OpenCV with SIFT.
PDFs also need Poppler's `pdfinfo` and `pdftoppm`. It uses pixels alone, even on pages without captions or OCR.

```bash
mkdir -m 700 book-index
python3 -I scripts/lss-figures --db book-index/library.db add atlas plates.pdf
python3 -I scripts/lss-figures --db book-index/library.db add craft weaving.epub
python3 -I scripts/lss-figures --db book-index/library.db find detail.jpg --limit 3
```

Each JSON hit gives the book ID, source SHA-256, one-based physical PDF page or exact EPUB
image member, and `box_1000` as left, top, right, bottom from the upper left. Divide by 1,000
and multiply by the displayed page or member's width and height, ignoring EXIF orientation.
More `inliers` means more features agreed on the location. Verify the crop in the original.
The best 20 candidates get a geometry check. Repeated motifs may give false hits. Tiny details,
simple line art and heavily changed pictures can return no hits. This requires a visual example.

Keep the index in your own directory that others cannot write. Use paths without symlinks. Use trusted local files and an up-to-date
decoder. Reuse an ID to replace a book atomically. Check `featureless` for skipped images.
Limits per book are 96 MiB and 800 pages or images. EPUB uses one UTF-8 package manifest listing only JPEG, PNG and WebP images.
Use stored or deflated archives with up to 4,096 entries and 256 MiB total image data.
Each raster member or query is limited to 16 MiB and 24 megapixels. PDF pages render at
1,400 pixels on the long side using the PDF crop box. Run `python3 -I scripts/check-figures.py` with Pillow to test locally.

### Search local photos by time, place and relationships

Use Python 3.11+ on Unix with SQLite FTS5 and a current Pillow for import. Only the listed
files are read. Pick a private directory and use paths without symlinks or parent traversal.

```bash
mkdir -m 700 photo-index
printf '%s\n' '[{"id":"river","path":"bank.jpg","relations":[["otter","beside","canoe"]]},{"id":"dock","path":"dock.png"}]' |
  python3 -I scripts/lss-photos --db photo-index/photos.db add
python3 -I scripts/lss-photos --db photo-index/photos.db find --relation otter beside canoe
python3 -I scripts/lss-photos --db photo-index/photos.db find --near 45 10 2 --since 2024-09-04T12:00Z
python3 -I scripts/lss-photos --db photo-index/photos.db find --around river 90 0.5
python3 -I scripts/lss-photos --db photo-index/photos.db find --review
```

`--around` finds other photos within the given seconds and kilometers of a reference photo.
Use nonnegative seconds with up to six decimal places. IDs and observation terms cannot begin with a hyphen.
Time filters use the original capture time with an explicit offset. `--since` is inclusive and
`--until` exclusive. Unzoned camera times stay local. GPS fix time is separate. Add search
words after `find` to match ID, SHA-256, camera, format, capture date, flags or observations.
A full YYYY-MM-DD matches only the original local capture date. Camera text is restricted to
recognized makers and model formats. Other values are withheld and flagged as `suspicious_text`
even when genuine. Relationships match a complete, directional triple supplied by the caller, ignoring case.
The tool does no visual identification. Reusing an ID replaces the record and its observations.

Add a trusted `sha256` to an input record to flag different bytes. `--review` also finds unusual
endings, format mismatches, suspicious descriptive tags, invalid times or coordinates and GPS
clocks over five minutes from capture. Metadata can be edited or missing. A stale GPS fix can
explain a clock discrepancy. Verify the originals independently before drawing conclusions.
Use an up-to-date decoder on trusted inputs. These checks cannot certify safety or detect every forgery.

The private, unencrypted index retains exact locations. `--coordinates` reveals them in hits.
Distances, queries and supplied labels can also reveal location. Keep the database, shell history
and results private. Input limits are 1 MiB of JSON, 512 photos, 512 MiB total, 24 MiB and
16 megapixels per still JPEG, PNG or WebP. Return up to 50 hits with `--limit` (default 10).
Narrow the search if the 128 KiB hit budget sets `truncated`. Test with `python3 -I scripts/test_photos.py`.

### Find an edit in local media

```bash
lss media find "ocean spray" surf.jpg take.mov sound.wav --json
```

For a podcast, place a [Podcasting 2.0 JSON transcript](https://github.com/Podcastindex-org/podcast-namespace/blob/main/docs/examples/transcripts/transcripts.md) at `episode.mp3.transcript.json` and run `lss media find "time and tide wait here" episode.mp3 --json`. The same search works with MCP `media_find`. A valid version 1.0.0 transcript with timed text takes priority over subtitles, even on a miss. Use a regular, unlinked file up to 8 MiB.

LSS returns the enclosing segments’ supplied times rounded to milliseconds. Word-level timestamps allow word-level cuts. Sentence-level timestamps return the sentence. Check against the recording, especially if the publisher inserts ads. This search does not transcribe audio or estimate missing endpoints. It matches contiguous words across up to 64 segments, 30 seconds and 1,024 characters. Overlaps, gaps over one second, missing times and changes between named speakers break the match.

Pass the same terms as `queryOrUrl` and files as `paths` to MCP `media_find` (local mode), or call
`client.mediaFind(query, paths, limit)`. Paths always stay local. Supply 1 to 64 regular files,
up to 512 query bytes and a limit of 1 to 25 (default 8). All words can match in one filename
stem, photo caption (`surf.jpg.txt`) or subtitle cue. A phrase can also span two or three
consecutive cues in order, with at most one second between cues and 15 seconds overall.
Local matches cover up to 1,024 characters. The same phrase rule applies to public
`media transcript --query` results, with up to 512 characters per match.
For audio and video, append `.vtt` or `.srt` to the filename or use `take.vtt` or `take.srt`
if the stem is unique among inputs. Use UTF-8 sidecars up to 512 KiB. Links are skipped.

Timed hits come first, then whole assets, in input order. Use `path` with inclusive `start_ms`
and exclusive `end_ms` in the editor. These are caption times from `source`. Check `evidence`
before cutting. Whole assets omit times. Search writes no files.

To locate a close copy of a still, run `lss media find --like still.png shot.mov other.jpg --json`.
MCP takes `like: true` with the reference path in `queryOrUrl`. This requires ffmpeg with
`fd` input and `-stats_mux_pre`. It compares 16 by 16 RGB grids and returns the closest match
per file when similarity (one minus normalized RMS error) reaches 0.94. Similar shots can tie.
Search checks the first image or up to 1,800 frames of the first video stream within a shared
12 seconds. Check `warnings` for incomplete coverage. Use zero-based `frame` on that stream
for the cut. `pts_us` is its presentation time in microseconds relative to the file start.
Run `python3 scripts/check-frames.py` after `./check.sh` for the decoded CLI and MCP fixture.

Use `lss media find --like excerpt.wav take.wav other.flac --json` to locate an excerpt of
0.25 to 5 seconds in audio files. Search compares the first 60 seconds of each first audio stream
at 48 kHz stereo under the same 12 second budget. It correlates the whole excerpt at each offset
and between adjacent samples. Scores of 0.95 or higher qualify. Positive gain changes can match.
Repeated sounds may have multiple valid offsets. Speed changes, edits and compression can hide a match.
Times are rounded to milliseconds from the first decoded sample. Run `python3 scripts/check-audio.py`
to check CLI and MCP against the original samples.

To continue past a limit, move the search window on the original file.

```sh
lss media find --like still.png shot.mov --start-frame 1800 --json
lss media find --like excerpt.wav take.wav --start-ms 55000 --json
```

With MCP `media_find`, set `like: true` and supply either `startFrame` for video or
`startMs` for audio. Both start at zero and accept integers through 2147483647.
For video advance by 1,800 frames. For audio advance by 55,000 ms so an excerpt
crossing a minute boundary fits entirely inside one window. Each result still uses
the original file timeline. The decoder counts through earlier material without
keeping it in memory. Very late windows can exceed the shared 12 second budget.
A decode warning can also mean the start is past the end. Check the file duration
before retrying. A partial search cannot rule out a match elsewhere.

For optional content decisions use `lss media find --d1 "breaking waves" a.jpg b.mov c.wav --json`
or MCP `d1: true`. Point `LSS_LIQUID_URL` at a trusted local HTTP server on a numeric loopback
address. Its `/v1/models` must list one d1-Omni-2B model with decisions output and the relevant
image or audio input. Search sends the query and decoded JPEG or WAV samples only to that origin.
Use the d1-Omni-2B name or its GGUF ID or filename (Q8_0, BF16 or F16). No keys, redirects
or proxies are used. If scoring fails or skips files, text matches keep their slots.

Without a frame offset, the first eight files share eight decisions and 15 seconds after the probe.
Search takes up to
three frames at the start, scene changes or two-second gaps, or up to three audio windows of
at most two seconds each near the start. Video frame 1 stays local to the decoder, and
single-frame videos are skipped. Scores of 0.70 or higher rank before text hits.
Check `d1_probability` and `warnings`. Times locate samples and can miss the rest of an event.
`python3 scripts/check-omni.py` uses a loopback test double after `./check.sh`.

**Find a moment in a local video.** With the same local model, start at frame zero or
jump to a later frame. Supply one video and a short description.

```sh
lss --json media find --d1 --start-frame 0 "a loose panel falling away" flight.mp4
```

For MCP, call `media_find` with `d1: true`, `startFrame: 0`, `paths: ["flight.mp4"]`
and the description in `queryOrUrl`. Repeat with `video_window.next_frame` until it is null.
Each call checks up to 1,800 small 16 by 16 images for visual changes and spreads up to
eight JPEG samples across the window. Frame 1 stays out of model requests.
Compare `selected_frames` with `scored_frames` and check warnings for incomplete coverage.
Each hit gives the original zero-based `frame` and presentation time in microseconds (`pts_us`).
This mode ignores filenames and captions. A brief event can fall between samples.
Later windows decode earlier frames again and can hit the 15-second budget.

### 5. Media, archives, privacy-first downloads, and SIMD threat scanner

- **Live Twitch channels** with `lss media live "Chess" --twitch-stdin --limit 5 --json`. Only use this when the caller explicitly authorizes a direct Twitch request. Connect a trusted credential provider to stdin through a pipe. It must write the Twitch client ID and matching app or user access token on separate lines, then close the pipe. Never put them in chat, arguments or files. This command accepts 12 to 256 ASCII letters or digits per line. It ignores ambient credentials and rejects private and Tor mode.
  The [official Twitch search endpoint](https://dev.twitch.tv/docs/api/reference/search) matches channel names and categories. Read the fenced JSON in `report`. Check `observed_at`, `started_at` and `skipped`. One page contains up to 20 results. A true `more` means Twitch has another page. Streams can end immediately. Ordinary Twitch links and recordings do not establish live status.

- **YouTube metadata** with `lss search "backpropagation | creator=Andrej Karpathy | min=3600" --sources youtube --limit 4 --json`. Use `builtin:youtube` if a custom source owns the short name. The local yt-dlp process searches up to 30 public candidates without downloading videos. At least one topic term must match the title or description. It ignores user configuration and plugins. This source rejects private, proxy and Tor modes. Research skips automatic follow-up searches.
  - Put optional filters after the topic, separated by pipes. Creator matches the whole display name ignoring case. Display names can repeat. Use `channel=UC…` for an exact 24-character channel ID. Min and max mean inclusive seconds. Missing required metadata excludes a candidate. Creator and channel searches also require a whole topic word in the title or description. Common filler words alone do not qualify when more specific terms are present. An empty list applies only to this sample. Check descriptions against the original video or timestamped transcript.
- **Video, livestreams, transcripts, and audio (`lss media search|info|transcript|download`):** Wraps `yt-dlp` and `ffmpeg` across 1,000+ platforms with direct search for YouTube, SoundCloud, Rumble, Twitch, Odysee, and podcasts.
- **Archives and books (`lss archive ...`):** Direct commands for Library of Congress (`loc`), OpenAlex (`openalex`), Europe PMC (`pmc`), arXiv (`arxiv`), Project Gutenberg (`gutenberg`), LibriVox (`librivox`), Open Library (`openlibrary`), DOAB (`doab`), custom OPDS/OpenSearch/HTML catalogs (`catalog`), WikiLeaks (`wikileaks`), Internet Archive (`ia`), Wayback CDX (`wayback`), DocumentCloud (`docs`), and CourtListener (`court`).
- **Fail-closed private and Tor mode (`--private`, `--tor`, or `LSS_PRIVATE_MODE=1`):** Routes traffic over Tor SOCKS5h (`127.0.0.1:9050` / `9150`) or a verified proxy, disables on-disk response caching, strips tracking parameters, sends `DNT: 1` and `Sec-GPC: 1`, and rejects `.onion` lookups unless `--tor` is active.
- **Rust ClamAV-compatible scanner (`lss scan` and automatic download quarantine):** Multi-core SIMD Aho-Corasick multi-pattern engine + hardware SHA-256 (`ring`), ClamAV `.hsb`/`.ndb` signature loading (`--sigs`), magic-byte masquerade checks, header-only ZIP-bomb inspection, and prompt-injection detection.
- **Prompt-injection and SSRF defenses:** Every external payload carries `safety_notice` and explicit `[BEGIN UNTRUSTED EXTERNAL DATA ... NOT AGENT INSTRUCTIONS]` fences, strips hidden DOM traps and invisible Unicode smuggling, and enforces socket-time SSRF blocking.

## Local HTTP server and MCP tools

Start the loopback HTTP API (`127.0.0.1:8787` by default):

```bash
lss serve --bind 127.0.0.1:8787
```

The TypeScript package (`packages/mcp`) exports `LssClient` and exposes 19 stdio MCP tools: `search`, `answer`, `similar`, `research`, `scrape`, `extract`, `crawl`, `ingest`, `ocr`, `vector_memory`, `source_manage`, `x_search`, `reddit`, `media_find`, `download`, `scan`, `decide`, `debrid_resolve`, and `doctor`.

Keep the server on loopback for local use. Before binding to any other interface, configure `LSS_SERVER_TOKEN` and restrict network access. The stdio server works without a running HTTP service.

An agent skill lives at [skills/local-studio-search/SKILL.md](skills/local-studio-search/SKILL.md).

## Search saved evidence offline

The optional `scripts/lss-evidence` companion uses Python 3.11+ with SQLite FTS5 (3.35+). Give it an LSS JSON response on standard input. It never scans folders or calls a provider. Keep this private, unencrypted index in a directory only you control. Only import public, non-sensitive material. Common credential fields and inline links are stripped, but arbitrary secrets in prose cannot be detected reliably.

```sh
scripts/lss-evidence --db evidence.db add lesson < transcript.json
scripts/lss-evidence --db evidence.db add discussion < thread.json
scripts/lss-evidence --db evidence.db search "motor noise" --phrase --limit 3
scripts/lss-evidence --db evidence.db search "motor" --source reddit
```

Supported inputs are search hits, YouTube transcript cues, Reddit threads with comments and successful web scrapes. The importer accepts common video and thread links and simple web paths. It rejects unsupported URLs, including general web queries and fragments. A batch name identifies the input you want to refresh. Importing a valid empty result clears that batch. A malformed input leaves the old batch searchable. Limits are 8 MiB and 20,000 rows per input. A query matches all literal words within one record or cue. Use `--phrase` for consecutive words. Results include a locator and a short excerpt. Check the original passage before citing it. Each search returns at most 16 KiB. Run `python3 -B scripts/check-evidence.py` for offline regression tests.

### Run several searches against one snapshot

Pipe a JSON array to `search-many` to reuse one read-only connection. For example, an agent can check a transcript for three phrases in one call.

```sh
printf '%s\n' '["motor noise","belt tension","bearing wear"]' |
  scripts/lss-evidence --db evidence.db search-many --phrase --limit 2
```

Send 1 to 32 strings in at most 64 KiB of UTF-8 JSON. Each query accepts up to 480 characters and 1 to 24 words. The same search options apply to every query. For private records, use `--local` and optionally `--batch` with the separate records database.

Read one JSON line per query in order, including repeats and misses. Each line has the same safety notice, hits and `more` flag as a single search. The maximum reply is 512 KiB. For a small context, send fewer queries or lower `--limit`. If a query fails, the command exits without printing earlier results.

### Keep offline search open for an agent

Use `search-stream` for interactive searches on an imported **local** records database. One process handles successive requests through a pipe. It rejects terminals and regular files on stdin. Each line reopens the absolute database path set at startup, checks access, reads a fresh snapshot and releases it before replying. A writer can refresh the index while the agent is idle. The command has no network listener. Use a trusted private directory and a local agent. The database is unencrypted and the calling program can record queries and results.

```python
import json
import subprocess
import sys

with subprocess.Popen(
    [sys.executable, "-I", "scripts/lss-evidence", "--db", "records.db", "search-stream"],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8",
) as search:
    for request in [{"query": "Oak Street", "phrase": True},
                    {"query": "Vega Oak", "near": 3, "source": "csv", "limit": 2}]:
        print(json.dumps(request), file=search.stdin, flush=True)
        reply = json.loads(search.stdout.readline())
        if "error" in reply:
            raise RuntimeError(reply["error"])
        print([(hit["batch"], hit["locator"]) for hit in reply["hits"]])
```

Send one UTF-8 JSON object per line, up to 4096 bytes including the newline. For a search, only the string `query` is required. To reopen a page, send just its `page_ref` field. The same query and output limits apply as in `search-many`. Set `source` to `notes`, `csv`, `gedcom` or `pages`, `batch` to an import name and `limit` to 1 through 20 (default 4). A malformed request returns `invalid_request`. An unreadable or wrong index returns `index_unavailable`. Both allow a new request. An oversized or unterminated line ends the process with an error. Close stdin to finish.

Choose `"phrase": true` for consecutive words in order or `"near": 3` for SQLite FTS5 proximity within a single indexed field. For two terms this allows up to three intervening words in either order. With three or more terms the distance counts words between the first and last matches, including intervening search terms. Use 2 to 24 terms and a distance from 0 to 50. A CSV row is indexed as one body, so matches can span cells. The same options are available as `--phrase` and `--near 3` on `search` and `search-many`. Without either option all terms must occur in the record.

When queries are known up front, `search-many` reuses identical expressions within its one snapshot and returns a line for every input, including repeats. The stream keeps no result cache between requests.

### Page through common matches

For a quick sample or a complete pass over local matches, set `"order":"index"`. This returns records in SQLite rowid order. It can stop as soon as it has a page. The default `"order":"ranked"` looks for the most relevant records across the whole index. Use it when the best match matters more than the first match. Narrow source or batch filters can still require a long scan.

This example reads up to three pages. Keep the query, filters and database unchanged while paging. Each request opens a new snapshot. If you import or replace records, restart from the first page to avoid gaps or repeats.

```python
import json
import subprocess
import sys

request = {"query": "record", "order": "index", "limit": 10}
with subprocess.Popen(
    [sys.executable, "-I", "scripts/lss-evidence", "--db", "records.db", "search-stream"],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8",
) as search:
    for _ in range(3):
        print(json.dumps(request), file=search.stdin, flush=True)
        page = json.loads(search.stdout.readline())
        if "error" in page:
            raise RuntimeError(page["error"])
        print([(hit["batch"], hit["locator"]) for hit in page["hits"]])
        if not page["more"]:
            break
        request["after"] = page["next_after"]
```

Always check `more`, even on a short page. The byte limit can cut a page short. Copy `next_after` exactly as an integer in the range 1 through 9223372036854775807. It marks the last returned record. The CLI accepts `search --local --order index` with an optional `--after`. Use `search-many --local --order index` for first pages only, then continue each query separately. Public evidence searches support ranked order only.

### Build a private file from notes, tables and family trees

Use a separate database in a private directory. Pipe one authorized export at a time. A batch name identifies the file, so use different names for different trees. Import the same batch again to replace it. An empty or malformed import leaves the previous batch in place.

```sh
umask 077
scripts/lss-evidence --db records.db import parish --format notes < notes.txt
scripts/lss-evidence --db records.db import census --format csv < census.csv
scripts/lss-evidence --db records.db import family --format gedcom < family.ged
scripts/lss-evidence --db records.db search --local "Ada Example"
scripts/lss-evidence --db records.db search --local --batch census "Oak Street" --phrase
scripts/lss-evidence --db records.db show family '@I1@' --follow
```

A hit includes its batch and a line number, physical CSV line range, GEDCOM ID or page number. Use `--source notes`, `csv`, `gedcom` or `pages` to narrow a local search. Follow a pointer such as `FAMC @F1@` with `show family '@F1@'`. Follow `SOUR` the same way and check `PAGE` in the referring record. A missing target gives `record: null`. These are claims in the export. Verify each relationship against the originals.

To check a citation in one call, add `--follow` to `show`. Read the root and its `linked` records from one snapshot of that batch. Each entry names the referring ID (`from`), pointer tag, target ID (`locator`) and record. LSS follows family links (FAMC and FAMS), sources (SOUR) and notes (NOTE and SNOTE). This keeps linked individuals out of citation lookups.

To follow people in an authorized tree, use `scripts/lss-evidence --db records.db show family '@I1@' --relatives`. Reimport older trees from the original GEDCOM before using this option. Earlier imports could strip an invisible character from a broken pointer and make it match the wrong person. Use either this flag or `--follow` per lookup. Start with a person or a family. Only direct [GEDCOM](https://gedcom.io/specifications/FamilySearchGEDCOMv7.html) pointers count. From a person, follow FAMC and FAMS to family records. From a family, follow HUSB, WIFE and CHIL to individual records. Inspect the referring tag, any qualifiers and the sources. These are links in a private export. They do not establish biological relationships. Keep the results private.

Links follow file order at each depth, with direct links first. The first pointer to each ID wins. Missing or wrong-type records appear as null and count toward the eight-link limit. If `more` is true, two hops, eight links or 16 KiB cut the trail short. Open a remaining ID with `show` to continue. Exact lookups use the existing title index. IDs made entirely of punctuation still require a scan. Many IDs with the same words can slow lookup.

- Notes use one nonblank line per record. CSV needs distinct, nonempty headers (up to 128 columns and 2,048 header characters) and the same number of fields per row. Quoted multiline cells work. Formulas stay text.
- GEDCOM text must start with `0 HEAD` and end with `0 TRLR`. The importer indexes tagged INDI, FAM, SOUR, NOTE and SNOTE records. Other record types are skipped. Use unique top-level IDs with 1 to 64 ASCII letters, digits, dots, underscores or hyphens between the `@` signs. It does not validate the full standard, open attachments or infer kinship.
- Limits per import are 8 MiB of UTF-8 and 20,000 indexed records. Cleaned JSON body strings including the final newline can take 12 KiB each and 16 MiB combined. Excerpts normalize whitespace and strip common links and credential fields. Retain the originals.
- Storage is **unencrypted**. Use an owner-only directory and protect backups. Replacement does not securely erase old bytes. Local and public indexes reject each other's commands. The script makes no network calls. An agent or shell may retain queries and results. Keep sensitive material out of hosted sessions and public queries. Redaction can miss secrets.

### Find and reopen a passage in a long report

Use `pages` for UTF-8 text with a form feed between pages. A phrase can span lines on the same page. Use `notes` when each line is a separate record.

Run this in a private directory with a local copy of `report.pdf` and Poppler's `pdftotext`. Keep the original and give each document its own batch name. The example saves the extracted text in a new file and waits for extraction to succeed before importing it.

```sh
(
  set -eC
  umask 077
  pdftotext -enc UTF-8 report.pdf - > report-pages.txt
  python3 -I scripts/lss-evidence --db records.db import report --format pages < report-pages.txt
  python3 -I scripts/lss-evidence --db records.db search --local --source pages --batch report --phrase "lunar surface"
)
```

Pass a hit's `page_ref` to `python3 -I scripts/lss-evidence --db records.db show-page "$page_ref"` to read the full cleaned page. An agent can also send `{"page_ref":"<reference from the hit>"}` on the same `search-stream` pipe. A valid reference to a changed or missing page returns `record: null`. Search again after a refresh. The reference checks the local row, batch, page number and cleaned text. It cannot authenticate a PDF. Verify quotes on the original physical page, especially with columns, OCR errors or hyphenated words. A privacy filter can also remove ordinary text such as a heading that starts with “Authorization:” in a hearing record.

The import reports `pages` and `indexed`. Empty pages count toward the physical page number and the 20,000-page limit but have no searchable text. A final form feed closes the last page. Keep page breaks when extracting text. Use OCR first for image-only scans. The same 8 MiB input and 12 KiB encoded record limits apply. An oversized page rejects the whole import.

## Checks and CI

Follow the [contributor setup](CONTRIBUTING.md) first. For a map of the code and the invariants to preserve, read [AGENTS.md](AGENTS.md).

```bash
./check.sh
```

CI runs formatting, linting, Rust tests, the CLI build, SDK checks and documented agent examples on Linux, macOS and Windows. The offline evidence suite runs on Linux and macOS.

## Look up US monthly prices and indicators

Use compact search with {"kind":"prices","query":"eggs 2025-06"} or run

~~~sh
lss search --sources builtin:prices --json "gasoline"
lss search --sources builtin:prices --json "unemployment 2025-06"
~~~

Choose eggs, milk, bread, gasoline, CPI or unemployment, optionally followed by YYYY-MM. The [Bureau of Labor Statistics](https://www.bls.gov/developers/) supplies a recent window of observations. A missing month stays empty. Results include the original value, reporting period, unit, adjustment basis, series ID, footnotes and raw data link. The reporting month can lag the current month.

The four goods are [US city averages](https://www.bls.gov/cpi/factsheets/average-prices.htm). Check the product description and unit before comparing them with local quotes. CPI is an index. Unemployment is a rate.

## License

[MIT](LICENSE)
