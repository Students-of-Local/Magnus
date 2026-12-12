"""Run after ./check.sh with a recent ffmpeg on PATH. Synthetic files only."""
import hashlib
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile

BIN = os.environ.get("LSS_BIN", "target/debug/lss")


def ff(*args):
    return sp.check_output(["ffmpeg", "-v", "error", "-nostdin", "-n", "-threads", "1", *args])


def search(query, paths, flag="like"):
    args = ["--" + flag] if flag else []
    direct = json.loads(sp.check_output([BIN, "--json", "media", "find", *args, query, *paths]))
    with sp.Popen(["node", "packages/mcp/dist/cli.js"], stdin=sp.PIPE, stdout=sp.PIPE,
                  text=True, env=dict(os.environ, LSS_BIN=BIN)) as proc:
        def rpc(method, params, rid=None):
            msg = dict(jsonrpc="2.0", method=method, params=params)
            if rid:
                msg["id"] = rid
            print(json.dumps(msg), file=proc.stdin, flush=True)
            if rid:
                return json.loads(proc.stdout.readline())["result"]
        rpc("initialize", dict(protocolVersion="2025-03-26", capabilities={},
                               clientInfo=dict(name="fixture", version="1")), 1)
        rpc("notifications/initialized", {})
        options = {flag: True} if flag else {}
        result = rpc("tools/call", dict(name="media_find", arguments=dict(
            queryOrUrl=str(query), paths=list(map(str, paths)), **options)), 2)
        proc.stdin.close()
        lines = result["content"][0]["text"].splitlines()
        assert lines[0].startswith("[BEGIN UNTRUSTED") and lines[-1].startswith("[END UNTRUSTED")
        assert json.loads("\n".join(lines[1:-1])) == direct
    return direct


def check(d):
    clip, still, photo, other, long = (d / s for s in ("x.mkv", "r.png", "a.png", "b.jpg", "y.mkv"))
    ff("-f", "lavfi", "-i", "testsrc2=s=128x80:r=10:d=2", "-f", "lavfi", "-i",
       "anullsrc=d=3", "-vf", r"setpts=PTS+3+5*gte(N\,7)", "-fps_mode", "passthrough",
       "-c:v", "ffv1", "-output_ts_offset", "4", clip)
    ff("-i", clip, "-vf", r"select=eq(n\,7)", "-frames:v", "1", still)
    ff("-i", still, "-vf", "scale=256:160", photo)
    ff("-f", "lavfi", "-i", "color=purple:s=64x64", "-frames:v", "1", other)
    ff("-f", "lavfi", "-i", "color=black:s=32x32:r=30:d=61", "-c:v", "ffv1", long)
    def hashes():
        return {p: hashlib.sha256(p.read_bytes()).digest() for p in d.iterdir()}
    before = hashes()
    result = search(still, [other, clip, photo])
    assert not result["warnings"], result
    video, image = sorted(result["items"], key=lambda x: x["kind"], reverse=True)
    assert image["path"] == str(photo) and image["similarity"] >= .94 and "frame" not in image
    assert (video["path"], video["frame"], video["pts_us"]) == (str(clip), 7, 1500000), video
    raw = ["-f", "rawvideo", "-pix_fmt", "rgb24", "-"]
    assert ff("-i", clip, "-vf", rf"select=eq(n\,{video['frame']})", "-frames:v", "1", *raw) == ff("-i", still, *raw)
    assert not search(other, [clip, photo])["items"]
    partial = search(still, [long])
    assert partial["warnings"] and not partial["items"]
    assert before == hashes()
    missing = sp.run([str(Path(BIN).resolve()), "--json", "media", "find", "--like", still, clip],
                     env=dict(os.environ, PATH=str(d)), capture_output=True)
    assert missing.returncode and "ffmpeg" in json.loads(missing.stdout)["error"]
    print("CLI and MCP matched the photo and frame 7 at 1500000 us. Negative, cap and missing decoder passed.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp))
