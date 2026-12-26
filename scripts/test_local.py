"""Check a copied CLI in isolation. No downloads, models or optional packages."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

with tempfile.TemporaryDirectory() as d:
    root = Path(d)
    binary = shutil.copy(Path(sys.argv[1]).absolute(), root)
    (root/"json.py").write_text("raise RuntimeError('loaded working directory')")
    private = root/"PRIVATE.py"
    private.write_text("raise RuntimeError('executed source')\nreturn 1\n")
    def call(*args, fail=False, runtime=sys.executable):
        p = subprocess.run([binary, "--json", "--config", private, "local", *args],
                           env=dict(os.environ, PYTHONPATH=d, LSS_LOCAL_PYTHON=str(runtime),
                                    LSS_MEDIA_PYTHON=str(runtime)), cwd=root, capture_output=True, timeout=10)
        assert bool(p.returncode) == fail and not p.stderr and b"PRIVATE" not in p.stdout, p
        return json.loads(p.stdout)
    for args in [(private,), ("inspect", "python", root/"PRIVATE"), ("book", private)]:
        call(*args, fail=True)
    call("events", "models", runtime=root/"PRIVATE", fail=True)
    assert "yamnet.onnx" in call("events", "models")
    trailing = subprocess.check_output([binary, "local", "events", "models", "--json"], cwd=root,
                                       env=dict(os.environ, LSS_MEDIA_PYTHON=sys.executable))
    assert "yamnet.onnx" in json.loads(trailing)
    assert call("inspect", "python", private)["result"]["issues"][0]["reason"] == "syntax"
    def collect(name, raw, *args, fail=False, local=False, stdin=None):
        cmd = ["local", "dataset"] if local else ["collect"]
        run = subprocess.run([binary, "--config", private, *cmd, name, "--source", "study", *args],
                             input=raw, stdin=stdin, env=dict(os.environ, PYTHONPATH=d, LSS_LOCAL_PYTHON=sys.executable),
                             cwd=root, capture_output=True, timeout=10)
        assert bool(run.returncode) == fail and not run.stderr and b"PRIVATE" not in run.stdout, run
        receipt = json.loads(run.stdout)
        if fail:
            assert receipt["error"] and not list(root.rglob(".collect-*"))
            return
        content = (root / name).read_bytes()
        assert (root / name).stat().st_mode & 0o777 == 0o600
        assert receipt["input_sha256"] == hashlib.sha256(raw).hexdigest()
        assert receipt["output_sha256"] == hashlib.sha256(content).hexdigest()
        return receipt, list(map(json.loads, content.splitlines()))

    raw = json.dumps({"hits": [{"a/b": [{"~": 42}], "extra": i} for i in range(2)],
                      "diagnostics": [{"ok": False, "error": "PRIVATE"}]}, indent=2).encode()
    opts = ("--rows", "/hits", "--field", "id=/a~1b/0/~0", "--dedupe", "--expect", "2")
    receipt, rows = collect("study", raw, *opts)
    assert receipt["partial"] and receipt["duplicates_removed"] == 1 and receipt["written"] == 1
    assert rows[0]["data"] == {"id": 42} and rows[0]["source"] == "study" and rows[0]["license_claim"] is None
    assert rows[0]["untrusted_source"] and rows[0]["sha256"] == hashlib.sha256(b'{"id":42}').hexdigest()
    assert collect("copy", raw, *opts, local=True) == (receipt, rows)
    csv = 'id,title\r\n001,"café, 東京\r\nline two"\r\n'.encode()
    _, rows = collect("csv", csv, "--format", "csv", "--license", "CC0-1.0")
    assert rows[0]["data"] == {"id": "001", "title": "café, 東京\r\nline two"}
    assert rows[0]["license_claim"] == "CC0-1.0"
    pair = b'{"id":7,"x":null}\n{"x":null,"id":7}\n'
    _, rows = collect("events", pair, "--format", "jsonl")
    assert [r["record"] for r in rows] == [1, 2] and rows[0]["sha256"] == rows[1]["sha256"]
    docs = b'{"coverage":{"crawls":[{"outcome":"empty"}]},"items":[{"id":7}]}' + b"\n"
    receipt, rows = collect("shards", docs * 2, "--rows", "/items", "--format", "jsonl", "--expect", "2")
    assert receipt["partial"] and [r["record"] for r in rows] == [1, 2]
    _, rows = collect("tsv", b"id\tid2\n1\t02", "--format", "tsv")
    assert rows[0]["data"] == {"id": "1", "id2": "02"}
    for bad, flags in [(b"[]", ()), (b'{"id":1,"id":2}', ()), (b'{"n":NaN}', ()),
                       (b'{"n":0.1234567890123456789}', ()), (b'{}', ("--PRIVATE",)),
                       (b'{"x":"' + b"a"*2097152 + b'"}', ("--field", "a=/x", "--field", "b=/x")),
                       (pair+b"PRIVATE", ("--format", "jsonl")), (raw, ("--expect", "2")),
                       (raw, ("--rows", "/missing")), (b"a,a\n1,2", ("--format", "csv")),
                       (pair, ("--format", "jsonl", "--field", "x=/bad")),
                       (b'{"s":"'+b"x"*1048576+b'"}', ("--format", "jsonl"))]:
        collect("PRIVATE", bad, *flags, fail=True)
        assert not (root / "PRIVATE").exists()
    for fmt, sep in (("csv", b","), ("tsv", b"\t")):
        header = sep.join([b"id", b"title", b"tag"]) + b"\n"
        malformed = header + sep.join([b"1", b'ab"c', b'd"']) + b"\n"
        collect("PRIVATE", malformed, "--format", fmt, fail=True)
        assert not (root / "PRIVATE").exists()
        valid = header + sep.join([b"1", b'"ab""c\nd"', b"ok"]) + b"\n"
        assert collect(fmt+"-quotes", valid, "--format", fmt)[1][0]["data"]["title"] == 'ab"c\nd'
    for ok in (True, False):
        doc = json.dumps({"diagnostics": [{"ok": ok}], "hits": []}).encode()
        for i, data in enumerate((doc, b"["+doc+b"]", doc+b"\n")):
            fmt = "jsonl" if i == 2 else "json"
            assert collect(f"status-{ok}-{i}", data, "--format", fmt)[0]["partial"] is not ok
    folder = root/"permissions"
    folder.mkdir()
    folder.chmod(0o755)
    collect("permissions/rows", raw, fail=True)
    assert not list(folder.iterdir())
    folder.chmod(0o700)
    collect("permissions/rows", raw)
    read_fd, write_fd = os.pipe()
    with os.fdopen(read_fd, "rb") as pipe, os.fdopen(write_fd, "wb", buffering=0) as writer:
        os.set_blocking(read_fd, False)
        writer.write(b'{"id":1}\n')
        collect("prefix", None, "--format", "jsonl", fail=True, stdin=pipe)
        writer.write(b'{"id":2}\n')
        assert not (root / "prefix").exists()
    (root / "link").symlink_to(root / "absent")
    collect("link", raw, fail=True)
    collect("study", raw, fail=True)
    assert not (root / "absent").exists() and (root/"study").read_bytes() == (root/"copy").read_bytes()
    print("Portable local CLI passed")
