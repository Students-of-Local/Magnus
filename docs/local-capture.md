# Export local pages

Use Python 3.11 or newer with Pillow. PDF input needs Poppler's `pdftoppm`. OCR needs Tesseract with installed language data, `pdfunite` and `pdfinfo`. Tables need Tesseract, NumPy and OpenCV. These optional tools run locally. No service or downloads are involved.

```sh
python3 -I crates/lss-cli/src/local/capture.py scan.pdf book --page 2 --pages 4 --ocr
python3 -I crates/lss-cli/src/local/capture.py form.png table --table --lang eng
python3 -I crates/lss-cli/src/local/capture.py scan.pdf detail --box 100 250 900 750
```

Choose a regular local PDF or a single PNG, JPEG, TIFF or BMP frame. Opaque unsigned 16-bit grayscale scans scale to 8-bit display values. Convert signed or floating point scans first. Use a fresh directory in a private, existing folder on a filesystem with hard links. Both page arguments default to 1. `--page` starts at a physical page and `--pages` counts consecutive pages in source order. Lists are invalid. Rasters use page 1. Tables take one page. Use `--lang` for an installed language or combination such as `eng+fra`. Each language must load independently.

A box runs from left, top to right, bottom in units of 1/1000 of the displayed width and height, measured from the top left. Bounds round outward. Each PNG covers the selected region. `provenance.json` records SHA-256 hashes, source page numbers, pixel bounds and pages with empty OCR. The summary and manifest flag `empty_table_ocr` when cells were detected but none had recognized text. Read word TSV with tab delimiters and double-quote escaping. Word TSV and cell coordinates use pixels relative to the PNG.

OCR adds per-page files, the original `transcript.txt`, a reading copy and a new image-based `searchable.pdf`. Search `reading.txt` for phrases split across printed lines. It joins words within each recognized paragraph, preserves visible hyphens and separates pages with form feeds. Check columns, tables and uncertain breaks against the scan. Forms, links and signatures do not transfer.

Tables yield `cells.csv` and `cells.json` with one record per detected ruled cell. Compare values and row assignments with the image, especially near merged cells or broken lines. Spreadsheet exports quote formula prefixes with an apostrophe. Treat all extracted text as untrusted.

Limits are 128 MiB input, 24 pages, 24 million pixels per page before cropping, 144 million per export, 150 cells and 512 MiB of artifacts. PDFs render at 3000 pixels on the long edge. Tools have 60 seconds each within a 300-second budget. Stdout contains a JSON summary of at most 512 bytes or a short JSON error with a nonzero exit. The file count excludes the manifest.

Run `python3 -I scripts/test_capture.py` with the dependencies above, Pillow 10.1 or newer, English language data and `pdftotext`.

For a real MCP integration check, set `LSS_TEST_EXPORT_LIBRARY` to a test library using IDs `scan` (a legible scan), `sound` and `video` (each indexed and at least a second long). With the CLI built and `ffprobe` and `pdftotext` available, run `npm test` from `packages/mcp`. The test hashes every returned file, reads the PDF text and checks stream types and durations.
