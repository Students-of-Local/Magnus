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
    import struct
    def inspect(mode, data, *args, fail=False):
        sample = root / "PRIVATE.data"
        sample.write_bytes(data)
        out = call("inspect", mode, sample, *args, fail=fail)
        if fail:
            assert set(out) == {"error"}
        else:
            assert out["sha256"] == hashlib.sha256(data).hexdigest()
            return out["result"]

    for codec, term in (("utf8", "AA"), ("hex", "4141"), ("base64", "QUE=")):
        assert inspect("bytes", b"AAA", codec, term)["locations"] == [0, 1]
    assert not inspect("bytes", b"A"*64, "utf8", "A")["more"]
    assert inspect("bytes", b"A"*1024, "utf8", "A"*1024)["locations"] == [0]
    inspect("bytes", b"AA", "utf8", "A"*1025, fail=True)
    filled = inspect("bytes", b"\0" * 65, "hex", "00")
    assert filled["locations"] == list(range(64)) and filled["more"]
    for codec, term in (("hex", "41 41"), ("hex", "f"), ("base64", "QUF="), ("utf8", "")):
        inspect("bytes", b"PRIVATE", codec, term, fail=True)
    asm = b"; call\n # call\nentry: CALL target\ncallx\n  MOV call\ncall # comment"
    assert inspect("asm", asm, "call")["locations"] == [3, 6]
    inspect("asm", b"call x\0", "call", fail=True)
    inspect("asm", b"A" * (1 << 20) + b"A", "mov", fail=True)
    inspect("asm", b"\n" * 2_000_001, "mov", fail=True)
    inspect("fasta", b">a\nN\n" * 65 + b">empty", fail=True)
    seq = b">PRIVATE description\nN\nNN\n>next\nNN\n"
    assert inspect("fasta", seq, "PRIVATE") == dict(
        records=2, total_length=5, locations=[dict(record=1, line=1, end_line=3, length=3)], more=False)
    assert not inspect("fasta", seq, "private")["locations"]
    assert len(inspect("fasta", seq)["locations"]) == 2
    for bad in (b"NNN", b">a\n>b\nN", b">a\nN2", b">a"):
        inspect("fasta", bad, fail=True)
    for endian in "<>":
        vol = bytearray(360)
        struct.pack_into(endian+"i", vol, 0, 348)
        struct.pack_into(endian+"4h", vol, 40, 3, 1, 2, 2)
        struct.pack_into(endian+"2h", vol, 70, 4, 16)
        struct.pack_into(endian+"f", vol, 108, 352)
        vol[344:348] = b"n+1\0"
        struct.pack_into(endian+"4h", vol, 352, 7, 7, -6, 19)
        vol[348] = 1
        inspect("nifti", vol, fail=True)
        vol[348] = 0
        assert inspect("nifti", vol)["constant"]
        assert inspect("nifti", vol, "2") == dict(shape=[2, 1, 2], index=2, stored_min=-6, stored_max=19, constant=False)
    for index in ("0", "3"):
        inspect("nifti", vol, index, fail=True)
    inspect("nifti", vol[:-1], fail=True)
    vol[71] = 16
    inspect("nifti", vol, fail=True)
    for dtype, bits, level in [(2, 8, 255), (512, 16, 60000)]:
        struct.pack_into(">2h", vol, 70, dtype, bits)
        vol[352:] = level.to_bytes(bits // 8, "big") * 4
        assert inspect("nifti", vol) == dict(shape=[2, 1, 2], index=1, stored_min=level, stored_max=level, constant=True)
    inspect("dicom", b"PRIVATE", fail=True)

    for args in [(private,), ("inspect", "python", root/"PRIVATE"), ("book", private)]:
        call(*args, fail=True)
    call("events", "models", runtime=root/"PRIVATE", fail=True)
    assert "yamnet.onnx" in call("events", "models")
    trailing = subprocess.check_output([binary, "local", "events", "models", "--json"], cwd=root,
                                       env=dict(os.environ, LSS_MEDIA_PYTHON=sys.executable))
    assert "yamnet.onnx" in json.loads(trailing)
    assert call("inspect", "python", private)["result"]["issues"][0]["reason"] == "syntax"
    def genealogy(request, records, fail=False, mode=()):
        data = request if isinstance(request, bytes) else json.dumps(request).encode()
        p = subprocess.run([binary, "local", "genealogy", *mode],
                           input=data+b"\n"+records.encode(), env=dict(os.environ, LSS_LOCAL_PYTHON=sys.executable),
                           cwd=root, capture_output=True, timeout=10)
        assert bool(p.returncode) == fail and not p.stderr and b"PRIVATE" not in p.stdout, p
        assert len(p.stdout) <= 16384
        result = json.loads(p.stdout)
        if fail:
            assert set(result) == {"error"}
        return result

    header = "year,place,subject,source,house,street,district,role,employer,witness,lines,other\n"
    records = (header+
        "1920,Ville,Éva,register,407,Oak,8,head,Works,Léon,65,PRIVATE\n"
        "1920,Ville,Four,census,407,oak,8,boarder,,,71-74,\n"
        "1920,Ville,Fifth,census,411,Oak,8,neighbor,,,75,\n"
        "1920,Ville,Sixth,census,407,Oak,9,head,works,,83,\n"
        "1920,Ville,Seventh,church,,,,guest,,LÉON,1,\n"
        "1920,Elsewhere,Eighth,local,407,Oak,8,head,Works,Léon,1,\n"
        "1921,Ville,Ninth,other,407,Oak,8,head,,,1,\n"
        "1920,Ville,Ева,census,, ,8,alias,,,85,\n")
    q = {"name":"E\u0301va"}
    report = genealogy(q, records)
    assert [r["row"] for r in report["matches"]] == [1]
    assert [(r["row"], r["links"][0]["via"]) for r in report["leads"]] == [
        (2, ["address"]), (4, ["employer"]), (5, ["witness"])]
    assert report["leads"][0]["lines"] == "71-74" and report["leads"][0]["links"][0]["seed"] == 1
    assert report["leads"][1]["links"][0]["district_conflict"] and not report["more"]
    both = genealogy(q, records + "1920,Ville,Éva,index,407,Oak,8,head,,,65,\n")
    assert both["multiple_seeds"] and [link["seed"] for link in both["leads"][0]["links"]] == [1, 9]
    assert sum(r["row"] == 2 for r in both["leads"]) == 1
    genealogy(q, records + records.splitlines()[1] + "\n", fail=True)
    assert genealogy(dict(q, aliases=["Ева"]), records)["matches"][1]["match"] == "alias"
    assert len(genealogy(dict(q, window=1), records)["leads"]) == 4
    assert not genealogy(dict(q, year=1921), records)["matches"]
    assert not genealogy(dict(q, place="Elsewhere"), records)["matches"]
    other = "subject,year,place,source,street,house\n"
    assert not genealogy(dict(q, year=1900, window=5),
        other+"Éva,1895,A,X,Oak,1\nBob,1905,A,Y,Oak,1\n")["leads"]
    assert not genealogy(q, other+"Éva,1920,A,X,Oak,\nBob,1920,A,X,Oak, \n")["leads"]
    assert not genealogy(q, other+"Éva,1920,Unknown,X,Oak,1\nBob,1920,unknown,Y,Oak,1\n")["leads"]
    assert not genealogy({"name":"unknown"}, other+"Unknown,1920,A,X,Oak,1\n")["matches"]
    for name, code in [("Smith","S-530"), ("Ashcraft","A-261"), ("Pfister","P-236"),
                       ("Tymczak","T-522"), ("Lee","L-000"), ("Washington","W-252")]:
        r = genealogy({"name":name,"soundex":True},other+"Smyth,1920,A,X,Oak,1\nBob,1920,A,X,Oak,1\n")
        assert r["soundex"] == code and not r["leads"]
        if name == "Smith":
            assert r["matches"][0]["match"] == "phonetic"
    for request, csv_data in [(q, records+"PRIVATE\n"), (q, other+"X,0,A,x,B,1\n"),
                              (b'{"name":"A","name":"B"}', records), (b'x'*4096, records),
                              (dict(q, window=True), records), (dict(q, aliases=["abc"]*9), records),
                              (q, header.replace("other","YEAR")+records), (q, "X"*8388609)]:
        genealogy(request, csv_data, fail=True)
    scans = "year,place,subject,source,scan\n1920,Town,Éva,Book,card A\n1920,Town,Éva,Book,card B\n"
    assert [m["scan"] for m in genealogy(q, scans)["matches"]] == ["card A", "card B"]
    assert not genealogy({"name":"none","soundex":True}, other+"Nunn,1920,A,X,Oak,1\n")["matches"]
    genealogy(q, scans + '1920,Town,Bob,bad"source,PRIVATE\n', fail=True)
    quoted = genealogy(q, scans + '1920,Town,Éva,"Book, ""North""",card C\n')
    assert quoted["matches"][-1]["source"] == 'Book, "North"'
    genealogy(q, scans.replace("scan", "\u0301"*1000+"\u0323"*1000), fail=True)
    request = b'{"name":"Test"}'.ljust(4095)
    genealogy(request, scans)
    genealogy(request+b" ", scans, fail=True)
    with subprocess.Popen([binary, "local", "genealogy"], cwd=root, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          env=dict(os.environ, LSS_LOCAL_PYTHON=sys.executable)) as child:
        child.stdin.write(request+b" ")
        child.stdin.flush()
        try:
            assert child.wait(timeout=5) != 0
            assert set(json.loads(child.stdout.read())) == {"error"} and not child.stderr.read()
        finally:
            if child.poll() is None:
                child.kill()
    full = "year,place,subject,source,extra\n" + "".join(
        f"1920,A,Test,{i}," + "x"*65000+"\n" for i in range(129)) + "1920,A,Test,last,"
    full = full.ljust(8388608,"x")
    assert genealogy(request, full)["more"]
    genealogy(request, full+"x", fail=True)
    household = ("subject,year,place,source,house,street,witness\nÉva,1920,A,X,1,Oak,\n"
                 + "".join(f"B{i},1920,A,page{i},1,Oak,Other\n" for i in range(4))
                 + "Separate,1920,A,Y,2,Oak,Other\n")
    assert [r["row"] for r in genealogy(q, household)["leads"]] == [2,3,4,5]
    dense = other+"".join(f"Éva,1920,A,book{i},Oak,1\n" for i in range(20000))
    assert genealogy(q, dense)["more"]
    genealogy(q, dense+"Bob,1920,A,X,Oak,1\n", fail=True)

    common = other + "Éva,1920,A,X,Oak,1\n" + "".join(f"B,1920,A,{i},Oak,1\n" for i in range(16))
    assert len(genealogy(q, common)["leads"]) == 16 and not genealogy(q, common)["more"]
    assert genealogy(q, common+"B,1920,A,16,Oak,1\n")["more"]
    aliases = other + "".join(f"Éva,1920,A,{i},Oak,1\n" for i in range(8))
    assert len(genealogy(q, aliases)["matches"]) == 8 and not genealogy(q, aliases)["more"]
    assert genealogy(q, aliases+"Éva,1920,A,8,Oak,1\n")["more"]
    big = other + "".join(f"Éva,1920,A,{i},{'字'*160},{'字'*160}\n" for i in range(8))
    assert genealogy(q, big)["more"]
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

    def board(data, *options, fail=False):
        if isinstance(data, list):
            data = b"".join(json.dumps(c).encode() + b"\n" for c in data)
        run = subprocess.run([binary, "local", "board", *options], cwd=root, input=data,
                             env=dict(os.environ, LSS_LOCAL_PYTHON=sys.executable),
                             timeout=10, capture_output=True)
        assert bool(run.returncode) == fail, run
        assert run.stderr == (diagnostic if fail else b""), run
        if fail:
            assert not run.stdout
        elif "--dataset" in options or "--html" in options or "report" in options:
            return run.stdout
        else:
            assert len(run.stdout) <= 32768
            return json.loads(run.stdout)

    import pty
    diagnostic = b"Check board options, limits, card fields and references.\n"
    master, slave = pty.openpty()
    try:
        script = Path(__file__).resolve().parent / "lss-board"
        for cmd in ([binary, "local", "board"], [sys.executable, "-I", script]):
            def terminal(*args):
                return subprocess.run([*cmd, *args], stdin=slave, cwd=root, capture_output=True,
                                      env=dict(os.environ, LSS_LOCAL_PYTHON=sys.executable), timeout=5)
            for prefix in ([], ["report"]):
                help_result = terminal(*prefix, "--help")
                assert help_result.returncode == 0 and help_result.stdout and not help_result.stderr, help_result
                if prefix:
                    assert b"--question" in help_result.stdout
            for request in ([], ["report", "--question", "q", "--run", "r", "--source", "s",
                                 "--owner", "a", "--query", "term"]):
                r = terminal(*request)
                assert r.returncode == 2 and not r.stdout and r.stderr == diagnostic, r
    finally:
        os.close(master)
        os.close(slave)

    q = dict(id="q", kind="question", text="Match?", owner="A")
    log = dict(id="s", kind="search", owner="B", source="Index", locator="p. 8", text="name",
               status="blocked", links=[dict(rel="investigates", to="q")])
    ev = dict(id="e", kind="evidence", text="</p><script>", owner="B", source="register",
              locator="row 2", links=[dict(rel="challenges", to="q")])
    cards = [q, dict(q, id="n"), dict(q, id="u"), dict(q, id="l"), ev, log,
             dict(log, id="l1", links=[dict(rel="investigates", to="l")]),
             dict(log, id="n1", status="no_hits", links=[dict(rel="investigates", to="n")]),
             dict(log, id="s2", status="hits"), dict(log, id="s3", status="no_hits"),
             dict(ev, id="e2", links=[dict(rel="supports", to="q")])]
    gaps = board(cards + [dict(q, id="b", owner="B")], "gaps", "--owner", "a")
    assert gaps == board(cards[::-1] + [q], "gaps")
    stats = [row["coverage"] for row in gaps["items"]]
    assert [r["state"] for r in stats] == ["limited_attempts", "no_hits_in_scope", "hits_to_assess", "unsearched"]
    assert stats[2]["supports"] == stats[2]["challenges"] == stats[2]["incomplete"] == 1
    assert board(cards, "show", "--near", "q", "--hops", "0")["items"] == gaps["items"][2:3]
    assert board(cards, "show", "--near", "e", "--kind", "question")["total"] == 1
    assert board(cards, "show", "--status", "BLOCKED", "--query", "INDEX")["total"] == 2
    definition = dict(q, kind="definition", term="Witness")
    assert board([dict(definition, labels=["working"])], "show", "--label", "WORKING")["total"] == 1
    html = board(cards, "show", "--html")
    assert b"<script>" not in html and b"&lt;script&gt;" in html and b'href="#c-q"' in html
    import re
    assert b"no_hits" not in html and b"offset 0" not in html
    sentence = "Statement with a long source name. " * 4 + "Four other residents."
    assert board([q, dict(ev, text=sentence)], "show", "--html").count(sentence.encode()) == 2
    assert b'Supported by</b><a href="#c-e2">' in html and b'Challenged by</b><a href="#c-e">' in html
    assert b'challenges</b><a href="#c-q">' in html and b'investigates</b><a href="#c-q">' in html
    assert b'No search logged' in html and b'No hits in checked scope' in html
    assert b'Search (blocked)' in html and b'href="#top"' in html
    ids = re.findall(b' id="([^"]+)"', html)
    assert len(ids) == len(set(ids)) and set(re.findall(b'href="#([^"]+)"', html)) <= set(ids)
    source = dict(definition, id="src", source="Ledger", locator="p. 7", links=[dict(rel="cites", to="hint")])
    hint = dict(q, id="hint", kind="hint", text="A"*4000, source="Text", locator="page 7, line 1")
    task = dict(q, id="job", kind="task", owner="A & B", text="Check census")
    view = board([source, hint, dict(definition, labels=["working"]), task], "show", "--html")
    for part in (b"Working definition", b"Sourced definition", b"Ledger<small>p. 7",
                 b"Unverified hint", b"Search hint, page 7", b"Task", b"A &amp; B", b"#c-job"):
        assert part in view
    subset = board([q, dict(q, id="r"), dict(ev, links=[dict(rel="cites", to="q"), dict(rel="cites", to="r")])],
                   "show", "--limit", "1", "--owner", "B", "--html")
    assert b"outside filter" in subset and b'href="#c-q"' not in subset
    page1 = board([q, ev], "show", "--limit", "1", "--html")
    assert b"another page" in page1 and b'href="#c-q"' not in page1
    page2 = board([q, ev], "show", "--offset", "1", "--html")
    assert b"1 more incoming on another page" in page2 and b'href="#c-e"' not in page2
    record = dict(ev, id="x", owner="A", links=[dict(rel="supports", to="q")])
    mixed = board([q, record, dict(record, id="y", owner="B")],
                  "show", "--owner", "A", "--limit", "1", "--html")
    assert b"1 more incoming on another page" in mixed and b"1 more incoming outside filter" in mixed
    assert b"#c-x" not in mixed and b"#c-y" not in mixed and b"register" not in mixed
    bundle = board(cards, "show", "--kind", "evidence", "--dataset")
    assert bundle == board(cards[::-1], "show", "--kind", "evidence", "--dataset")
    assert list(map(json.loads, bundle.splitlines())) == [
        {"card": c, "outside": True} for c in cards if c["kind"] == "evidence"]
    for rel in ("supports", "challenges"):
        linked = dict(ev, links=[dict(rel=rel, to="q")])
        for kind in ("question", "theory", "hypothesis"):
            pair = [linked, dict(q, kind=kind)]
            rows = board(pair, "show", "--dataset").splitlines()
            assert list(map(json.loads, rows)) == [dict(card=c, outside=False) for c in pair]
        board([q, dict(q, id="t", kind="task"), dict(ev, links=[dict(rel=rel, to="t")])],
              "show", "--dataset", fail=True)
    cycle = [dict(q, id=k, links=[dict(rel="relates", to=t)]) for k, t in zip("abc", "bca")]
    assert board(cycle, "show", "--near", "a", "--hops", "4")["total"] == 3
    many = [q] + [dict(ev, id=f"r{i:03}", text="a" * 6500) for i in range(213)]
    assert board(many, "show", "--kind", "question")["items"][0]["inbound"] == 213
    board(many, "show", "--backlinks", "q", "--limit", "51", fail=True)
    for args, count in [(("--backlinks", "q"), 213), (("--kind", "evidence"), 13)]:
        offset, ids = 0, []
        while True:
            batch = board(many[:count + 1], "show", *args, "--offset", str(offset))
            assert batch["total"] == count
            if "--backlinks" in args:
                assert len(batch["items"]) == min(50, count - offset)
            ids += [r["from"] if "from" in r else r["card"]["id"] for r in batch["items"]]
            if not batch["more"]:
                assert batch["next_offset"] is None
                break
            assert batch["next_offset"] == len(ids) > offset
            offset = len(ids)
        assert ids == [c["id"] for c in many[1:count + 1]]
    for bad in ([q, dict(q, text="collision")], [log], [q, dict(ev, source="")], [definition],
                b'{"id":"x","id":"y","kind":"hint","owner":"A","text":"test"}',
                json.dumps(q).encode() + b'\n' + json.dumps(ev).replace('"to":', '"to":"u","to":').encode(),
                b"{}", b'{"PRIVATE":', [dict(q, text="x"*8192)], [q]*20001, many * 7):
        board(bad, "show", fail=True)
    missing = subprocess.run([binary, "local", "board", "show", "--dataset"], input=b"", cwd=root,
                             env=dict(os.environ, LSS_LOCAL_PYTHON=str(root/"PRIVATE")), capture_output=True)
    assert missing.returncode == 2 and not missing.stdout and missing.stderr and b"PRIVATE" not in missing.stderr
    chain = [q, dict(q, id="s", links=[dict(rel="relates", to="q")]),
             dict(q, id="t", links=[dict(rel="relates", to="s")])]
    for hops, expected in enumerate([["q"], ["q", "s"], ["q", "s", "t"]]):
        items = board(chain, "show", "--near", "q", "--hops", str(hops))["items"]
        assert [x["card"]["id"] for x in items] == expected
    board(chain, "show", "--near", "q", "--hops", "5", fail=True)

    def report(data, query="family", question="q", fail=False):
        output = board(data, "report", "--question", question, "--run", "r", "--owner", "a",
                       "--source", "Report", "--query", query, fail=fail)
        if not fail:
            return list(map(json.loads, output.splitlines()))

    raw = "Family defined, p. 8\r\n\fHeading\r\nFami\u00adly   defined.\f".encode()
    log, toc, clue = report(raw)
    assert log["status"] == "hits" and hashlib.sha256(raw).hexdigest() in log["locator"]
    assert clue["kind"] == "hint" and clue["locator"] == "page 2, line 2"
    assert clue["text"] == "Family defined." and toc["locator"] == "page 1, line 1"
    replay = [q, log, toc, clue]
    cov = board(replay, "gaps")["items"][0]["coverage"]
    assert cov["state"] == "hits_to_assess" and cov["supports"] == 0
    assert board(replay, "show", "--backlinks", "r")["items"] == [
        {"from": c["id"], "rel": "cites"} for c in (toc, clue)]
    assert board(replay, "show", "--backlinks", "q")["items"] == [
        {"from": "r", "rel": "investigates"}, {"from": "r.1.1", "rel": "relates"},
        {"from": "r.2.2", "rel": "relates"}]
    hints = board(replay, "show", "--label", "unverified")["items"]
    assert [h["card"] for h in hints] == [toc, clue]
    assert all(c["source"] == "Report" and c["labels"] == ["unverified"] for c in (toc, clue))
    empty, = report(b"")
    assert empty["status"] == "partial" and "0 matching lines, 0 supplied" in empty["locator"]
    assert hashlib.sha256(b"").hexdigest() in empty["locator"]
    long, = report(b"x"*65531 + b"family")
    assert long["status"] == "partial" and "1 matching lines, 0 supplied" in long["locator"]
    assert report(b"x"*65537)[0]["status"] == "no_hits"
    spaced, hint = report("return\u202fvisits".encode(), "return\t visits")
    assert spaced["text"] == hint["text"] == "return visits"
    for separator in ("\x0b", "\x1c", "\x85", "\u2028", "\u2029"):
        report(("return" + separator + "visits").encode(), fail=True)
        report(raw, "return" + separator + "visits", fail=True)
    assert report(raw + b"\f")[0]["status"] == "partial"
    assert report(b"other")[0]["status"] == "no_hits"
    over, = report(b"a"*3000 + b"Family")
    assert over["status"] == "partial" and "1 matching lines, 0 supplied" in over["locator"]
    exact = report((b"a"*2994 + b"family\n")*50)
    assert len(exact) == 51 and exact[0]["status"] == "hits"
    mixed = report(b"a"*3000 + b"family\n" + b"family\n"*50)
    assert mixed[0]["status"] == "partial" and "51 matching lines, 49 supplied" in mixed[0]["locator"]
    assert [card["locator"] for card in mixed[1:]] == [f"page 1, line {i}" for i in range(2, 51)]
    for at_limit in (b"a"*(8 << 20), b"x\f"*20000, b"x\n"*250000):
        assert report(at_limit)[0]["status"] == "no_hits"
    across = ("x"*1023 + "e\u0301\u0316\ufb01").encode()
    assert report(across, "é\u0316fi")[0]["status"] == "hits"
    reordered, = report(("a" + "\u0301"*1000000 + "\u0316"*1000000 + " family").encode())
    assert reordered["status"] == "partial" and "1 matching lines" in reordered["locator"]
    cap = report(b"family\n"*51)
    assert len(cap) == 51 and cap[0]["status"] == "partial"
    for bad in (b"family\n\xff", b"family\rPRIVATE\0", b"\f"*20001, b"\n"*250001, b"x"*(8388608+1)):
        report(bad, fail=True)
    for term in ("\u00ad", " "):
        report(raw, term, fail=True)
    report(raw, question="r.1.1", fail=True)
    board(b'x\nx'+b'"'*2998, "report", "--question", "q", "--run", "r", "--query", "x",
          "--source", "\U00010000"*512, "--owner", '"'*200, fail=True)
    print("Portable local CLI passed")
