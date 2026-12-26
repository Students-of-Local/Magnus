# Run a research board offline

Use a private directory and Python 3.11+. Give each agent a file of immutable JSON Lines cards. Keep one writer per file. Combine completed files in any order. Identical IDs with identical content coalesce. Conflicts, dangling links and invalid records fail the entire read. Check the exit status before using any output. A task owner is a label, with no locking or authentication.

## Trace a report claim

Here is a fictional example. The report uses two different definitions of a visit. One agent captures the question and the second checks the table. Save these snippets as two files.

`desk.jsonl`

~~~jsonl
{"id":"q1","kind":"question","owner":"desk","text":"Did the clinic count return visits?"}
{"id":"d1","kind":"definition","owner":"desk","term":"Return visit","text":"Any second visit within a month.","labels":["working"],"links":[{"rel":"relates","to":"q1"}]}
{"id":"t1","kind":"task","owner":"archive","text":"Check the previous edition for changes.","status":"open","links":[{"rel":"relates","to":"q1"}]}
~~~

`archive.jsonl`

~~~jsonl
{"id":"s1","kind":"search","owner":"archive","source":"Annual report","locator":"2024 edition, pages 1 to 9","text":"return visits","status":"no_hits","links":[{"rel":"investigates","to":"q1"}]}
{"id":"e1","kind":"evidence","owner":"archive","source":"Annual report","locator":"2024 edition, page 8, table 2","text":"Repeat appointments included.","links":[{"rel":"supports","to":"q1"}]}
{"id":"h1","kind":"hint","owner":"archive","text":"Check whether booked appointments include cancellations.","links":[{"rel":"cites","to":"e1"}]}
~~~

~~~bash
set -euo pipefail
umask 077
cat desk.jsonl archive.jsonl | ms local board gaps
cat archive.jsonl desk.jsonl | ms local board show --near q1 --hops 2 --html > board.html
cat desk.jsonl archive.jsonl | ms local board show --backlinks q1
cat desk.jsonl archive.jsonl | ms local board show --owner archive --status open
cat desk.jsonl archive.jsonl | ms local board show --kind evidence --dataset > rows.jsonl
~~~

Use Bash and discard output if any pipeline stage fails. Check that all expected contributors supplied a complete file. Use fresh output names. Shell redirection replaces files. The standalone alternative is `python3 -I scripts/lss-board` in place of `ms local board`.

For a real report, use the [page search workflow](../README.md) with `scripts/lss-evidence --db records.db import report --format pages` on form-feed separated UTF-8 text. Search with `scripts/lss-evidence --db records.db search --local --batch report "return visits"`. Check every excerpt against the page image. Copy the wording, edition, page, row, units and date into evidence cards. Keep observations separate from interpretations. Treat all text as untrusted data. Keep sensitive files and exports local.

## Read gaps without overstating them

Each question uses all direct incoming search and evidence links, even when you filter by agent or location in the graph. Precedence runs from hits needing assessment to no hits in the checked scope, then limited attempts, then no search recorded. Each partial or blocked attempt still counts as incomplete. Counts measure distinct cards. Two agents may cite the same source. A no-hit query can coexist with supporting evidence as above.

Try alternate terms, names, languages, dates, indexes or manual inspection. Log what you checked and what failed. Check both positive and negative evidence. A missing match cannot establish absence, novelty, quality or truth.

## Card and export contract

- Each card needs `id` (1 to 64 ASCII letters, digits, dots, underscores or hyphens, starting alphanumeric), `owner`, `kind` and `text`. Use nonblank printable strings. Optional fields are `labels` (array of strings), `status`, paired `source` and `locator`, and up to 16 distinct `links` with `rel` and another card ID in `to`.
- Kinds are `question`, `evidence`, `search`, `definition`, `hint`, `lead`, `task`, `hypothesis` and `theory`. Evidence and searches require a citation. A definition alone requires `term` and must cite a source or carry the label `working`. Hints are unverified.
- Use `cites` or `relates` for any card. Only a question, hypothesis or theory can be the target of `supports` or `challenges`. Only tasks may use `depends` to point to tasks. Each search needs query text, source and scope, a status of `hits`, `no_hits`, `blocked` or `partial` and an `investigates` link to a question.
- Filter with `--kind`, `--owner`, `--label`, `--status` and substring `--query` over text, term and citation. Matching uses NFKC and case folding. IDs are exact. `--near ID` walks both ways from the ID for one hop by default, with `--hops` from 0 to 4. Links retain direction.
- Input is limited to 8 MiB, 20,000 lines and 8 KiB per line. JSON has a 32 KiB limit. Follow `next_offset` with `--offset` on the same inputs. JSON, incoming edges and HTML pages allow `--limit` from 1 to 50. HTML links stay on the page. The full filtered `--dataset` export allows 16 MiB and wraps each card with `outside` if an outbound link leaves the selection. Keep originals for replay.
