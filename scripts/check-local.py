#!/usr/bin/env python3
"""Exercise the local index only against generated exports."""

import json
from pathlib import Path
import runpy
import statistics
import subprocess
import sys
import tempfile
import time

tool = Path(__file__).resolve().with_name("lss-local")


def call(*args, fail=False, stdin=""):
    p = subprocess.run([sys.executable, tool, "--db", db, *args], capture_output=True, input=stdin.encode(), timeout=30)
    assert len(p.stdout) <= 8192 and b"SENTINEL" not in p.stdout + p.stderr
    if fail:
        assert p.returncode and not p.stdout and b"Check export" in p.stderr, p
        return
    assert not p.returncode and not p.stderr, p
    return json.loads(p.stdout)


def row(n, text, **extra):
    return dict({"thread": str(n % 47), "id": str(n), "role": "user", "text": text, "visible": True}, **extra)


def node(parent, text="SENTINEL", **extra):
    msg = dict(id="m", author={"role": "assistant"}, content={"parts": [text], "content_type": "text"},
               metadata={}, recipient="all")
    return {"parent": parent, "message": {**msg, **extra}}


def test_identifier_fields(folder):
    path = folder / "incident.txt"
    path.write_text("email=a@example.org src:192.0.2.1 +44 20 7946 0958\n"
                    "name=a@example.org workemail=a@example.org foo%a@example.org\n"
                    "MAIL=a@example.org 7946 0958\n"
                    "foo+email=a@example.org alias.mail=a@example.org\n", encoding="utf-8")
    call("build", path)
    for value, expected in [("a@example.org", [1, 3]), ("192.0.2.1", [1]),
                            ("7946 0958", [3]), ("20 7946 0958", []), ("+44 20 7946 0958", [1])]:
        assert sorted(h["line"] for h in call("search", "--literal", value)["hits"]) == expected, value


def test_phone_spans(folder):
    path = folder / "calls.txt"
    path.write_text("tel:+44 20 7946 0958\nphone=+44-20 7946 0958\n"
                    "field=(020) 7946 0958\nphone=+44 20 7946 0958; other=7946 0958\n"
                    "src:192.0.2.1 7946 0958\n7946 0958 1234\n", encoding="utf-8")
    call("build", path)
    for value, expected in [("20 7946 0958", []), ("7946 0958", [4, 5]),
                            ("+44-20 7946 0958", [2]), ("(020) 7946 0958", [3]),
                            ("+44 20 7946 0958", [1, 4]), ("020", []), ("7946", [])]:
        assert sorted(h["line"] for h in call("search", "--literal", value)["hits"]) == expected, value


def test_ambiguous_evidence(folder):
    path = folder / "ambiguous.txt"
    path.write_text("555-0100 555-0199\n+44 20 7946 0958\n555-0100, 555-0199\n"
                    "555-0100 555-0199; confirmed=555-0100\n", encoding="utf-8")
    call("build", path)
    find = lambda q, n=5: call("search", "--literal", q, "--limit", str(n))
    result = find("555-0100")
    assert sorted(hit["line"] for hit in result["hits"]) == [3, 4]
    assert [hit["line"] for hit in result["possible"]] == [1]
    assert result["possible"][0]["reason"] == "adjacent_numeric_group"
    suffix = find("7946 0958")
    assert not suffix["hits"] and suffix["possible"][0]["line"] == 2
    assert find("555-0199", 1)["hits"][0]["line"] == 3 and find("555-0199", 1)["more"]
    assert not find("555-0199", 1)["possible"]


with tempfile.TemporaryDirectory() as root:
    folder = Path(root).resolve()
    db = folder / "private" / "snapshot.db"
    notes, chats, history = (folder / f for f in ("notes.md", "chats.jsonl", "conversations.json"))
    notes.write_text("one\nLunar transit 東京\nEND\nBEGIN\n", encoding="utf-8")
    records = [row(1, "Lunar eclipse password=SENTINEL", thread="token=SENTINEL"),
               row(2, "SENTINEL", role="system"), row(3, "SENTINEL", visible=False),
               row(4, "a@example.org 192.0.2.1 555-0100 [2001:db8::1]", role="assistant"),
               row(5, "a.example.org 192-0-2-1 555.0100 2001:db8::1:2 foo%a@example.org +1 555-0100"), row(6, "a@example.org.net 192.0.2.11 555-0100-4"),
               row(7, "Lunar launch", id="password=SENTINEL")]
    records.append(row(8, "co\u0301de\u2028and\u2029t\u0301est"))
    chats.write_bytes(b"\r\n".join(json.dumps(r, ensure_ascii=False).encode() for r in records) + b"\n")
    chain = {"root": node(None, "moon rise"), "side": node("root"), "tool": node("root", recipient="private"),
             "hidden": node("tool", metadata={"is_visually_hidden_from_conversation": True}),
             "mixed": node("hidden", content={"content_type": "text", "parts": ["SENTINEL", {}]}),
             "internal": node("mixed", channel="analysis"), "call": node("internal", channel="final", tool_calls=[{"name": "find"}]),
             "last": node("call", "setting sun", channel="final")}
    export = [{"id": "sky", "current_node": "last", "mapping": chain}]
    history.write_text(json.dumps(export), encoding="utf-8")
    assert call("build", notes, chats, history) == {"indexed": 12, "skipped": 8}
    assert db.stat().st_mode & 0o777 == 0o600 and db.parent.stat().st_mode & 0o777 == 0o700
    snapshot = db.read_bytes()
    assert b"SENTINEL" not in snapshot
    assert len(call("search", "lunar")["hits"]) == 3
    assert call("search", "東京 lunar")["hits"][0]["line"] == 2
    assert call("search", "--phrase", "moon rise")["hits"][0]["thread"] == "sky"
    for query in ["end begin", "rise setting", "eclipse launch", 'lunar" OR "transit']:
        assert not call("search", "--phrase", query)["hits"]
    for mode in [[], ["--phrase"]]:
        assert call("search", *mode, "co\u0301de and t\u0301est")["hits"][0]["message"] == "8"
    for identifier in ["a@example.org", "192.0.2.1", "555-0100", "2001:db8::1"]:
        assert [h["message"] for h in call("search", "--literal", "-", stdin=identifier)["hits"]] == ["4"]

    call("search", "--stream", stdin="x" * 481 + "\n", fail=True)
    assert call("search", "--stream", stdin="東京\n")["hits"][0]["line"] == 2
    bad = folder / "SENTINEL.jsonl"
    for line in [json.dumps(records[0]) + "\n\n" + json.dumps(records[1]),
                 json.dumps({k: v for k, v in records[0].items() if k != "visible"}), "SENTINEL", json.dumps(row(1, "test", id=" ")), json.dumps(row(1, "test", thread="")), json.dumps({**records[0], "channel": "analysis"}), json.dumps(records[0]).replace(
            '"visible": true', '"visible": false, "visible": true'), json.dumps({"text": "SENTINEL"})]:
        bad.write_text(line, encoding="utf-8")
        call("build", notes, bad, fail=True)
    for content in [{"content_type": "text"}, {"content_type": "text", "parts": "SENTINEL"}]:
        chain["last"] = node("internal", content=content)
        history.write_text(json.dumps(export), encoding="utf-8")
        call("build", notes, history, fail=True)
        assert db.read_bytes() == snapshot
    chain["last"] = node("internal", "setting sun")
    history.write_text(json.dumps(export).replace('"id": "sky"', '"id": "x", "id": "sky"'), encoding="utf-8")
    call("build", notes, history, fail=True)
    for parent in ["last", "absent"]:
        chain["root"]["parent"] = parent
        history.write_text(json.dumps(export), encoding="utf-8")
        call("build", notes, history, fail=True)
    for name in [".private.md", "tokens.txt", "auth.txt", "notes.csv", "api_keys.txt", "apikey.txt", "API-Key.md"]:
        invalid = folder / name
        invalid.write_text("SENTINEL", encoding="utf-8")
        call("build", notes, invalid, fail=True)
    real_db = db
    db = folder / "SENTINEL.db"
    db.symlink_to(db)
    call("search", "test", fail=True)
    db = real_db
    linked = folder / "linked.txt"
    linked.symlink_to(notes)
    bridge = folder / "bridge"
    bridge.symlink_to(folder, target_is_directory=True)
    for path in [linked, bridge / notes.name, folder]:
        call("build", path, fail=True)
    with bad.open("wb") as f:
        f.truncate(64 * 1024 * 1024 + 1)
    call("build", notes, bad, fail=True)
    db.chmod(0o644)
    call("search", "lunar", fail=True)
    db.chmod(0o600)
    db.parent.chmod(0o755)
    call("build", notes, fail=True)
    db.parent.chmod(0o700)
    assert db.read_bytes() == snapshot
    assert call("search", "lunar")["hits"]

    test_identifier_fields(folder)
    test_phone_spans(folder)
    test_ambiguous_evidence(folder)
    second = folder / "sub" / notes.name
    second.parent.mkdir()
    second.write_bytes(notes.read_bytes())
    prefix = "x" * 129
    chats.write_text("\n".join(json.dumps(row(i, text, id=prefix + str(i), thread=prefix + str(i)))
                               for i, text in enumerate(["+44 20 7946 0958", "src:192.0.2.1 client:2001:db8::1",
                                                         "ip:2001:db8::192.0.2.1", "7946 0958"])))
    call("build", notes, second, chats)
    assert {h["source_no"] for h in call("search", "lunar")["hits"]} == {1, 2}
    assert {h["thread"] for h in call("search", "7946")["hits"]} == {prefix + "0", prefix + "3"}
    for identifier, want in [("7946 0958", [3]), ("+44 20 7946 0958", [0]), ("20 7946 0958", []),
                             ("+44 20 7946", []), ("192.0.2.1", [1]), ("2001:db8::1", [1])]:
        assert [h["message"] for h in call("search", "--literal", identifier)["hits"]] == [prefix + str(i) for i in want]
    notes = folder / "authors.txt"
    notes.write_text(("match " + "🌍" * 600 + " x\n") * 20, encoding="utf-8")
    call("build", notes)
    assert not call("search", "lunar")["hits"]
    assert call("search", "match", "--limit", "10")["more"]
    # Use small limits for exact byte boundaries and combined-budget rollback.
    build = runpy.run_path(str(tool))["build"]
    build.__globals__["LIMIT"] = notes.stat().st_size
    build.__globals__["LIMIT"] -= 1
    try:
        build(db, [notes])
        raise AssertionError("per-file budget")
    except ValueError:
        pass
    build.__globals__["LIMIT"] += 1
    build(db, [notes, notes])
    snapshot = db.read_bytes()
    try:
        build(db, [notes, notes, chats])
        raise AssertionError("aggregate budget")
    except ValueError:
        assert db.read_bytes() == snapshot

    if "--bench" in sys.argv:
        with chats.open("w", encoding="utf-8") as f:
            for i in range(10000):
                print(json.dumps(row(i, f"Please check the draft notes for release {i}. See reference project{i}.")), file=f)
        start = time.perf_counter()
        assert call("build", chats)["indexed"] == 10000
        elapsed = time.perf_counter() - start
        samples = []
        for i in range(10):
            start = time.perf_counter()
            assert call("search", f"project{i * 997}")["hits"][0]["message"] == str(i * 997)
            samples.append((time.perf_counter() - start) * 1000)
        print(f"10,000 messages: build {elapsed:.3f} s, median of 10 separate query processes {statistics.median(samples):.1f} ms")
        with subprocess.Popen([sys.executable, tool, "--db", db, "search", "--stream"],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
            warm = []
            for i in range(101):
                start = time.perf_counter()
                proc.stdin.write(f"project{i}\n".encode())
                proc.stdin.flush()
                assert json.loads(proc.stdout.readline())["hits"][0]["message"] == str(i)
                warm.append((time.perf_counter() - start) * 1000)
            proc.stdin.close()
            assert proc.wait(timeout=5) == 0
        print(f"100 warm requests, median {statistics.median(warm[1:]):.3f} ms")
    print("Local export, privacy, rollback and search checks passed.")
