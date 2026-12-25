"""Run after ./check.sh with a recent ffmpeg on PATH. Synthetic files only."""
import hashlib
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile

BIN = os.environ.get("LSS_BIN", "target/debug/lss")


def ff(*args):
    # Keep the report canary on the product under test, never on the independent decoder.
    env = os.environ.copy()
    env.pop("FFREPORT", None)
    return sp.check_output(["ffmpeg", "-v", "error", "-nostdin", "-n", "-threads", "1", *args], env=env)


def search(query, paths, flag="like", limit=10, reject=None, *, start_frame=None, start_ms=None):
    args = ["--" + flag] if flag else []
    options = {flag: True} if flag else {}
    for key, option, value in [("startFrame", "--start-frame", start_frame), ("startMs", "--start-ms", start_ms)]:
        if value is not None:
            args.extend([option, str(value)])
            options[key] = value
    cmd = [BIN, "--json", "media", "find", *args, query, *paths, "--limit", str(limit)]
    run = sp.run(cmd, capture_output=True)
    direct = json.loads(run.stdout) if run.stdout else {}
    if reject:
        assert run.returncode and reject in direct.get("error", run.stderr.decode()), run
    else:
        run.check_returncode()
    return agent_query(query, paths, limit, options, direct, reject)


def agent_query(query, paths, limit, options, direct, reject, bin_path=BIN):
    with sp.Popen(["node", "packages/mcp/dist/cli.js"], stdin=sp.PIPE, stdout=sp.PIPE,
                  text=True, env=dict(os.environ, LSS_BIN=bin_path)) as proc:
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
        args = dict(queryOrUrl=str(query), limit=limit, **options)
        if paths is not None:
            args["paths"] = list(map(str, paths))
        result = rpc("tools/call", dict(name="media_find", arguments=args), 2)
        proc.stdin.close()
        if reject:
            assert result.get("isError") is True, result
            if direct is None:
                assert reject in result["content"][0]["text"], result
            return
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
    edge, blue, red = (d / s for s in ("edge.mkv", "blue.png", "red.png"))
    ff("-f", "lavfi", "-i", "color=black:s=32x32:r=30:d=61", "-vf",
       r"drawbox=c=blue:t=fill:enable=eq(n\,1799),drawbox=c=red:t=fill:enable=eq(n\,1800)",
       "-frames:v", "1801", "-c:v", "ffv1", long)
    ff("-i", long, "-frames:v", "1800", "-c:v", "copy", edge)
    for n, dest in [(1799, blue), (1800, red)]:
        ff("-i", long, "-vf", rf"select=eq(n\,{n})", "-frames:v", "1", dest)
    alias, copy = d / "alias.png", d / "copy.png"
    cover, wrong = d / "cover.mp4", d / "audio.wav"
    ff("-f", "lavfi", "-i", "sine=duration=1", "-i", other, "-map", "0:a", "-map", "1:v",
       "-c:v", "copy", "-disposition:v", "attached_pic", cover)
    os.link(photo, wrong)
    os.link(photo, alias)
    copy.write_bytes(photo.read_bytes())
    bad_image, bad_video = d / "false.png", d / "false.mp4"
    bad_image.write_bytes(clip.read_bytes())
    bad_video.write_bytes(still.read_bytes())
    def hashes():
        return {p: hashlib.sha256(p.read_bytes()).digest() for p in d.iterdir()}
    before = hashes()
    # Even if validation regresses, a missing CLI keeps these requests offline.
    for files, args, message in [
        (None, dict(like=True, startFrame=0), "Local mode requires paths"),
        ([clip], dict(like=True, startFrame=0, mode="search"), "no remote mode"),
        (None, dict(startMs=0), "one local offset with like"),
    ]:
        agent_query(still, files, 1, args, None, message, str(d / "no-cli"))
    result = search(still, [other, clip, photo])
    assert not result["warnings"], result
    video, image = sorted(result["items"], key=lambda x: x["kind"], reverse=True)
    assert image["path"] == str(photo) and image["similarity"] >= .94 and "frame" not in image
    assert (video["path"], video["frame"], video["pts_us"]) == (str(clip), 7, 1500000), video
    raw = ["-f", "rawvideo", "-pix_fmt", "rgb24", "-"]
    assert ff("-i", clip, "-vf", rf"select=eq(n\,{video['frame']})", "-frames:v", "1", *raw) == ff("-i", still, *raw)
    assert not search(other, [clip, photo])["items"]
    os.environ["FFREPORT"] = "file=" + str(d / "report.log")
    art = search(other, [cover])
    assert art["warnings"] and not art["items"]
    matches = search(still, [wrong, photo, alias, copy], limit=2)
    assert [x["path"] for x in matches["items"]] == [str(photo), str(copy)]
    mismatches = search(still, [bad_image, bad_video])
    assert not mismatches["items"] and len(mismatches["warnings"]) == 2
    invalid = sp.run([BIN, "--json", "media", "find", "--like", bad_image, clip], capture_output=True)
    assert invalid.returncode and "decode reference" in json.loads(invalid.stdout)["error"]
    complete = search(blue, [edge])
    assert not complete["warnings"] and complete["items"][0]["frame"] == 1799
    partial = search(blue, [long])
    assert partial["warnings"] == ["Input 0 limited to 1800 frames"]
    assert partial["items"][0]["frame"] == 1799
    assert not search(red, [long])["items"]
    late, = search(red, [long], start_frame=1800)["items"]
    assert (late["frame"], late["pts_us"]) == (1800, 60000000)
    assert ff("-i", long, "-vf", rf"select=eq(n\,{late['frame']})", "-frames:v", "1", *raw) == ff("-i", red, *raw)
    assert search(still, [clip], start_frame=6)["items"] == [video]
    assert not search(blue, [long], start_frame=1800)["items"]
    past = search(red, [long], start_frame=2147483647)
    assert not past["items"] and past["warnings"]
    assert search(still, [photo], start_frame=0)["warnings"]
    search(red, [long], start_ms=0, reject="still expects")
    search(red, [long], start_frame=0, start_ms=0, reject="--start-ms")
    search(red, [long], start_frame=2147483648, reject="offset exceeds")
    search(red, [long], start_frame=0, flag=None, reject="--like")
    search(red, [long], flag="d1", reject="--d1", start_ms=0)
    search("sky", [red], flag="d1", reject="expected a local video", start_frame=0)
    assert before == hashes()
    # Decoding a new resolution used to restart trim and lose the second scene.
    stream = d / "switch.h264"
    movie = d / "switch.mkv"
    with stream.open("wb") as out:
        for size, color in [("64x64", "black"), ("128x96", "blue")]:
            out.write(ff("-f", "lavfi", "-i", f"color={color}:s={size}:r=10:d=1",
                         "-vf", r"drawbox=c=red:t=fill:enable=eq(n\,2)",
                         "-c:v", "libx264", "-bf", "0", "-preset", "ultrafast", "-f", "h264", "-"))
    ff("-framerate", "10", "-i", stream, "-c:v", "copy", movie)
    switched, = search(red, [movie], start_frame=12)["items"]
    assert (switched["frame"], switched["pts_us"]) == (12, 1200000)
    decoded = ff("-reinit_filter", "0", "-i", movie, "-vf", "scale=32:32", *raw)
    # The H.264 color conversion differs from the lossless red reference by 2/255.
    pixels = ff("-i", red, *raw)
    assert len(decoded) == 20 * len(pixels)
    for n in (11, 12, 13):
        frame = decoded[n * len(pixels):(n + 1) * len(pixels)]
        assert (max(abs(a - b) for a, b in zip(frame, pixels)) <= 2) == (n == 12)
    missing = sp.run([str(Path(BIN).resolve()), "--json", "media", "find", "--like", still, clip],
                     env=dict(os.environ, PATH=str(d)), capture_output=True)
    assert missing.returncode and "ffmpeg" in json.loads(missing.stdout)["error"]
    print("CLI and MCP matched the photo and frame 7 at 1500000 us. Negative, cap and missing decoder passed.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp))
