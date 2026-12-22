"""Offline regression with a native cover, one real scan and a known phrase."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


def words(s):
    return re.findall(r"[^\W_]+", s.casefold())


def require(value, message):
    if not value:
        raise SystemExit(message)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cover", type=Path, help="Single page PDF with a text layer")
    parser.add_argument("scan", type=Path, help="Single image-only PDF page")
    parser.add_argument("phrase", help="Distinctive words printed only on the scan")
    parser.add_argument("--binary", type=Path, default=Path("target/debug/lss"))
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        env = {"HOME": tmp, "PATH": os.environ["PATH"], "TMPDIR": tmp}

        def run(*argv):
            return subprocess.check_output(argv, timeout=50, env=env, cwd=tmp).decode()

        cover, scan = args.cover.resolve(), args.scan.resolve()
        native = run("pdftotext", cover, "-")
        pixels = run("pdftotext", scan, "-")
        require(native.count("\f") == 1 and native.strip(), "Need a text cover.")
        require(pixels.count("\f") == 1 and not pixels.strip(), "The scan must have no text layer.")
        query = " ".join(words(args.phrase))
        require(query and query not in " ".join(words(native)), "Choose a scan-only phrase.")
        run("pdfunite", cover, scan, "mixed.pdf")
        require(words(run("pdftotext", "mixed.pdf", "-")) == words(native), "Leaked text layer.")
        (work / "local.toml").write_text('[ocr]\nbase_url = ""\n')
        cmd = [args.binary.resolve(), "--json", "--config", "local.toml", "ingest", "mixed.pdf",
               "--query", args.phrase, "--top-chunks", "1", "--max-chars", "120000"]
        result = json.loads(run(*cmd))
        require(result["metadata"].get("pdf_ocr", {}).get("recovered_pages") == [2], "Missed page 2.")
        chunk = result["chunks"][0]
        offset = result["markdown"].encode().index(b"## Page 2\n\n")
        body = chunk["text"].removeprefix("## Page 2\n\n")
        require(chunk["char_start"] >= offset and f" {query} " in " " + " ".join(words(body)) + " ",
                "Scan missed the top chunk.")
        require(" ".join(words(native)) in " ".join(words(result["markdown"])), "Lost native text.")

        # Hide Tesseract while keeping Poppler. The original must still be searchable.
        for name in ("pdftotext", "pdftoppm"):
            (work / name).symlink_to(shutil.which(name))
        env["PATH"] = tmp
        partial = json.loads(run(*cmd))
        require(partial["metadata"]["pdf_ocr"]["unread_pages"] == [2], "Lost coverage warning.")
        require(words(partial["markdown"]) == words(native), "Lost cover on tool failure.")
        print("Page 2 ranked first. Native text survived missing OCR.")


if __name__ == "__main__":
    main()
