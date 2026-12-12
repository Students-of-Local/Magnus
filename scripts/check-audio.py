"""Run from the repository root after ./check.sh with ffmpeg on PATH."""
from pathlib import Path
import os
import random
import runpy
import struct
import tempfile
import wave

search = runpy.run_path("scripts/check-frames.py")["search"]


def write(path, samples):
    with wave.open(str(path), "wb") as out:
        out.setparams((1, 2, 8000, 0, "NONE", ""))
        out.writeframes(struct.pack(f"<{len(samples)}h", *samples))
    return path


def check(d):
    rng = random.Random(294)
    samples = [rng.randrange(-8000, 8000) for _ in range(32000)]
    start, end = 1379, 2084
    original = samples[start * 8:end * 8]
    ref = write(d / "r.wav", [2 * x for x in original])
    source = write(d / "a.wav", samples)
    decoy = write(d / "b.wav", samples[::-1])
    alias = d / "alias.wav"
    os.link(source, alias)
    wrong = d / "alias.jpg"
    os.link(source, wrong)
    found = search(ref, [decoy, source, alias])
    assert search(ref, [wrong, source])["items"] == found["items"]
    assert not found["warnings"], found
    hit, = found["items"]
    assert (hit["path"], hit["start_ms"], hit["end_ms"]) == (str(source), start, end)
    with wave.open(hit["path"]) as stream:
        stream.setpos(hit["start_ms"] * 8)
        clip = stream.readframes((hit["end_ms"] - hit["start_ms"]) * 8)
    assert clip == struct.pack(f"<{len(original)}h", *original)
    assert not search(ref, [decoy])["items"]
    over = write(d / "c.wav", [0] * 480000 + original)
    partial = search(ref, [over])
    assert partial["warnings"] == ["Input 0 limited to 60 seconds"] and not partial["items"]
    print("CLI and MCP selected 1379 to 2084 ms. All 5640 source samples matched. Negative and cap passed.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp))
