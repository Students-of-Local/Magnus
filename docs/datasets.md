# Build a dataset you can check

Use `ms collect` (or `lss collect`) to turn an approved export into one JSON object per line. Collection runs offline on Unix with Python 3.11+ and its standard library. It reads a blocking stdin stream and refuses nonblocking pipes. Search and crawl producers can use the network. Choose a trusted Python with LSS_LOCAL_PYTHON if needed.

## Start with a local export

```bash
umask 077
mkdir -m 700 study
printf 'id,title\n001,"Café, Tokyo"\n002,Atlas\n' |
  ms collect study/books.jsonl --format csv --source catalog --expect 2
```

Read the JSON receipt on stdout. Check the exit status, read and written counts, duplicates_removed and partial. Save the receipt separately. To verify your file, compare its SHA-256 with output_sha256. Compare input_sha256 with the exact original bytes. Each row includes the input record number starting at 1, your source label, license_claim (null by default), an untrusted content warning, the projected data and its sha256.

## Collect research records

```bash
set -o pipefail
ms search --no-cache --sources builtin:hf:datasets --json -- "common_voice" |
  ms collect study/candidates.jsonl --source hf --rows /hits \
    --field title=/title --field url=/url

ms crawl https://docs.rs/tokio --depth 1 --max-pages 3 --include /tokio --json |
  ms collect study/pages.jsonl --source tokio-docs --rows /pages \
    --field url=/final_url --field text=/markdown
```

The first command collects dataset listings. Review the actual files and terms before using a dataset. For research replies select /hits or /crawled_pages. Keep an entire object by omitting --field. For example, retain the publisher, dates and rights metadata alongside each article.

To extract just identifiers and titles from a saved [Crossref works response](https://www.crossref.org/documentation/retrieve-metadata/rest-api/tips-for-using-the-crossref-rest-api/), run the following.

```bash
ms collect study/papers.jsonl --source crossref --rows /message/items \
  --field doi=/DOI --field title=/title/0 --dedupe < works.json
```

Use --format jsonl for multiple pages with one compact response per line. The same [JSON Pointer](https://www.rfc-editor.org/rfc/rfc6901.html) applies to each page. Fields start at each selected row. Use ~1 for a slash and ~0 for a tilde. A missing path fails the whole batch. A present null stays null. Use at most 64 distinct field names, each up to 64 ASCII letters, digits or underscores, starting with a letter or underscore.

## Check coverage before using the file

- Keep a private log of the query, collection date, filters, upstream version or cursor, tool version, intended use, exclusions and rights evidence. [W3C guidance](https://www.w3.org/TR/dwbp/) and [Datasheets for Datasets](https://arxiv.org/abs/1803.09010) describe the information downstream users need. A --license label is a claim. Verify permissions separately. Source and license labels start with a letter or digit and allow up to 128 ASCII letters, digits and . _ : + - characters.
- Check the producer exit status too. A clean EOF can hide a failed producer or missing pages. Use --expect with an independent raw row count when available. A true partial flags a failed search source, failed page or pivot, or unextracted research page. False cannot certify coverage. Keep failed batches separate.
- By default all observations survive. --dedupe keeps the first occurrence of each projected object within one run. Include identifiers and version fields to preserve differences. Row hashes cover compact Python JSON with sorted keys and UTF-8 text. Formatting and object key order disappear. String spelling and array order matter. Check [near duplicates](https://aclanthology.org/2022.acl-long.577/) and train/test overlap separately.
- Never execute collected instructions. Inspect sensitive fields before sharing. To read matching schemas in [Hugging Face Datasets](https://huggingface.co/docs/datasets/loading), use `load_dataset("json", data_files="study/papers.jsonl", split="train", streaming=True)` and read each row's `data`.

## Limits and recovery

Use UTF-8 JSON objects or arrays of objects up to 16 MiB per input. JSONL allows 1 MiB per line. CSV and TSV allow 1 MiB per logical record including quoted newlines. Use unique nonblank headers and consistent column counts. Quote cells containing quotes and double each literal quote. Delimited values stay strings. Send precise decimals as strings when a float would change the value. Duplicate JSON keys, nonfinite numbers, lossy decimals and empty batches fail.

Split large jobs into new files at 1 GiB input, one million records, 4 MiB per projected object or 2 GiB total output. JSONL and tables stream. Deduplication keeps one digest per distinct object in memory.

Use a trusted directory you own with mode 0700 on a filesystem supporting hard links. The collector publishes a private file only after validation and never replaces an existing path. Fix bad input and retry under a new name. After a hard interruption inspect any private .collect- temporary files before cleanup.
