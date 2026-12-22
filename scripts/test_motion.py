"""Offline localization, clock and limit checks for the optional motion program."""
import hashlib
import json
import math
import os
from pathlib import Path
import runpy
import subprocess as sp
import sys
import tempfile
from unittest.mock import patch

import numpy as np

SCRIPT = Path(__file__).resolve().parents[1] / "crates/lss-cli/src/local/motion.py"


def run(path, start, end, reject=None, *, env=None, embedded=False):
    entry = ["-c", SCRIPT.read_text(encoding="utf-8")] if embedded else [SCRIPT]
    proc = sp.run([sys.executable, "-I", *entry, path, str(start), str(end)],
                  capture_output=True, env=env, timeout=20)
    assert len(proc.stdout) <= 65536 and not proc.stderr, proc
    assert os.fsencode(path) not in proc.stdout
    result = json.loads(proc.stdout)
    if reject:
        assert proc.returncode == 2 and reject in result["error"], result
    else:
        assert proc.returncode == 0 and "safety_notice" in result, result
        assert result["sha256"] == hashlib.sha256(path.read_bytes()).hexdigest()
    return result


def encode(path, *args, raw=None):
    env = os.environ.copy()
    env.pop("FFREPORT", None)
    sp.run(["ffmpeg", "-v", "error", "-nostdin", *args, "-threads", "1", "-c:v", "mpeg4", path],
           input=raw, env=env, timeout=20, check=True)


def fragments(path, count):
    frames = np.zeros((100, 192, 384), dtype=np.uint8)
    for k, image in enumerate(frames):
        x = 15 + 3 * k
        for j in range(count):
            y = 7 + 16 * j
            image[y-2:y+3, x-2:x+3] = 255
    encode(path, "-f", "rawvideo", "-pix_fmt", "gray", "-s", "384x192", "-r", "25", "-i", "pipe:0",
           "-vf", r"setpts=PTS+3*gte(N\,20)", "-fps_mode", "passthrough", "-output_ts_offset", "4",
           raw=frames.tobytes())


def check_limits():
    program = runpy.run_path(str(SCRIPT))
    encode_result = program["encode_result"]
    assert len(encode_result("x" * 65533)) == 65535
    try:
        encode_result("x" * 65534)
        raise AssertionError("Oversized output accepted")
    except program["InputError"] as error:
        assert "Output limit" in str(error)
    sleeper = [sys.executable, "-I", "-c", "import time; time.sleep(5)"]
    with sp.Popen(sleeper, stdout=sp.PIPE, stderr=sp.PIPE) as proc:
        with patch.object(sp, "Popen", return_value=proc):
            try:
                next(program["decode"]("unused", 0, 100, timeout=.05))
                raise AssertionError("Decoder did not time out")
            except program["InputError"] as error:
                assert "time limit" in str(error) and proc.returncode


def check(folder):
    check_limits()
    clip, many, still = (folder / s for s in ("clip.mp4", "many.mp4", "still.mp4"))
    fragments(clip, 1)
    fragments(many, 12)
    fragments(still, 0)
    assert run(still, 0, 180000)["tracks"] == []
    stamps = [40 * (k + 3 * (k >= 20)) for k in range(100)]
    for start, end in [(599, 1679), (600, 1680), (601, 1681)]:
        data = run(clip, start, end, embedded=True)
        expected = [(k, t) for k, t in enumerate(stamps) if start <= t < end]
        track, = data["tracks"]
        assert data["decoded"] == track["frames"] == len(expected)
        assert not data["truncated"]
        assert [(p["frame"], p["ms"]) for p in track["path"]] == expected
        for p in track["path"]:
            x, y, r, b = p["box_1000"]
            assert 0 < (r-x)*.384 <= 7 and 0 < (b-y)*.192 <= 7
            assert math.dist(((x+r)*.192, (y+b)*.096), (15 + 3*p["frame"], 7)) < 2
    report = folder / "report.log"
    data = run(many, 0, 5000, env=dict(os.environ, FFREPORT=f"file={report}"))
    assert not report.exists() and data["truncated"]
    assert data["total_tracks"] == 12 and len(data["tracks"]) == 10
    for track in data["tracks"]:
        assert len(track["path"]) == 64 and track["frames"] == 96
        assert track["path"][0]["frame"] == 2 and track["path"][-1]["frame"] == 97
    for start, end in [(-1, 10), (2, 2), (4, 1), (0, 180001)]:
        run(clip, start, end, "interval")
    run(clip, 0, 159, "five frames")
    run(clip, 0, 200, "ffmpeg", env=dict(os.environ, PATH=str(folder)))
    bad = folder / "bad.mp4"
    bad.write_bytes(b"invalid")
    run(bad, 0, 500, "header")
    bad.write_bytes(b"xxxxftypxxxx")
    run(bad, 0, 500, "Decode")
    link = folder / "link.mp4"
    os.link(clip, link)
    run(link, 0, 500, "links")
    if os.name != "nt":
        alias = folder / "alias.mp4"
        alias.symlink_to(still)
        run(alias, 0, 500, "links")
    for height in (2160, 2162):
        big = folder / f"big{height}.mp4"
        encode(big, "-f", "lavfi", "-i", f"color=s=4096x{height}:r=25", "-frames:v", "5")
        run(big, 0, 200, "dimensions" if height > 2160 else None)
    long = folder / "long.mp4"
    encode(long, "-f", "lavfi", "-i", "color=s=32x32:r=125", "-frames:v", "22001")
    assert run(long, 0, 176000)["decoded"] == 22000
    run(long, 0, 176001, "Frame limit")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve())
    print("Motion checks passed")
