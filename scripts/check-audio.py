"""Run from the repository root after ./check.sh with ffmpeg on PATH."""
from pathlib import Path
import os
import math
import random
import runpy
import struct
import tempfile
import wave

search = runpy.run_path("scripts/check-frames.py")["search"]


def write(path, samples, rate=8000, channels=1):
    with wave.open(str(path), "wb") as out:
        out.setparams((channels, 2, rate, 0, "NONE", ""))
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
    assert hit["similarity"] >= .95 and "correlation" in hit["evidence"]
    with wave.open(hit["path"]) as stream:
        stream.setpos(hit["start_ms"] * 8)
        clip = stream.readframes((hit["end_ms"] - hit["start_ms"]) * 8)
    assert clip == struct.pack(f"<{len(original)}h", *original)
    assert not search(ref, [decoy])["items"]
    brief = write(d / "brief.wav", samples[:3200])
    default = search(ref, [brief])
    assert not default["items"] and not default["warnings"]
    zero = search(ref, [brief], start_ms=0)
    assert not zero["items"] and zero["warnings"] == ["Input 0 ends before the excerpt fits"]
    assert search(ref, [source], start_ms=0)["items"] == [hit]
    over = write(d / "c.wav", [0] * 480000 + original)
    partial = search(ref, [over])
    assert partial["warnings"] == ["Input 0 limited to 60 seconds"] and not partial["items"]
    for at in [59713, 71347]:
        late = write(d / "later.wav", [0] * (8 * at) + original + [0] * 1000)
        before = late.read_bytes()
        assert not search(ref, [late])["items"]
        found, = search(ref, [late], start_ms=55000)["items"]
        assert (found["start_ms"], found["end_ms"]) == (at, at + end - start)
        with wave.open(found["path"]) as stream:
            stream.setpos(found["start_ms"] * 8)
            assert stream.readframes(len(original)) == clip
        assert late.read_bytes() == before
    short = search(ref, [late], start_ms=71500)
    assert not short["items"] and short["warnings"]
    for shift in (0, 1):
        at = 115000 - (end - start) + shift
        edge = write(d / "edge.wav", [0] * (at * 8) + original + [0] * 1000)
        window = search(ref, [edge], start_ms=55000)
        assert window["warnings"] == ["Input 0 limited to 60 seconds"]
        assert [x["end_ms"] for x in window["items"]] == ([] if shift else [115000])
    past = search(ref, [late], start_ms=2147483647)
    assert not past["items"] and past["warnings"]
    search(ref, [late], start_frame=0, reject="audio expects")
    cd = write(d / "cd.wav", [0] * 44100 + samples, 44100)
    part = write(d / "part.wav", samples, 44100)
    found, = search(part, [cd], start_ms=997)["items"]
    assert (found["start_ms"], found["end_ms"]) == (1000, 1726)
    for invalid in [[0] * 8000, samples[:1999], samples + samples]:
        q = write(d / "invalid.wav", invalid)
        search(q, [source], reject="non-silent audio reference")
    tone = [int(14000 * math.sin(i * math.pi / 12)) for i in range(24000)]
    peaks = [10000 if i % 100 == 0 else rng.randrange(-3000, 3000) for i in range(2400)]
    high = [round(14000 * math.sin(i * math.pi / 4)) for i in range(48000)]
    for rate, at, signal in [(48000, 48003, tone), (8000, 1232, peaks), (96000, 96001, high)]:
        q = write(d / "q.wav", signal, rate)
        track = write(d / "track.wav", [0] * at + signal + [0] * rate, rate)
        hit, = search(q, [track])["items"]
        assert abs(hit["start_ms"] - at * 1000 / rate) <= 1, hit
        assert abs(hit["end_ms"] - (at + len(signal)) * 1000 / rate) <= 1, hit
    pattern = []
    for _ in range(24):
        group = [5000, -5000] * 49
        rng.shuffle(group)
        group.insert(49, 10000)
        pattern.extend([0] + group)
    decoy = [x if x == 10000 else 0 for x in pattern]
    q = write(d / "peaks.wav", pattern)
    track = write(d / "repeating.wav", decoy * 32 + pattern)
    hit, = search(q, [track])["items"]
    assert (hit["start_ms"], hit["end_ms"]) == (9600, 9900)
    test_waveform(d, rng)
    print("CLI and MCP selected 1379 to 2084 ms. All 5640 source samples matched. Negative and cap passed.")


def test_waveform(d, rng):
    signal = []
    for _ in range(16):
        values = rng.sample([5000, -5000] * 372, k=744)
        signal.extend([0, 6000] + values[:373] + [0] + values[373:] + [-6000, 0, 0])
    q = write(d / "full.wav", signal, 48000)
    weaker = write(d / "weaker.wav", [x if abs(x) < 6000 else 0 for x in signal], 48000)
    assert search(q, [weaker])["items"][0]["similarity"] > .996
    exact = write(d / "exact.wav", signal, 48000)
    assert search(q, [weaker, exact], limit=1)["items"][0]["path"] == str(exact)
    common = [rng.randrange(-500, 500) for _ in range(24000)]
    q, unrelated = d / "left.wav", d / "right.wav"
    for path in (q, unrelated):
        channel = (rng.randrange(-12000, 12000) for _ in common)
        write(path, [x for a, c in zip(channel, common) for x in (a + c, -a + c)], 48000, 2)
    exact.write_bytes(q.read_bytes())
    for limit in (1, 10):
        assert [x["path"] for x in search(q, [unrelated, exact], limit=limit)["items"]] == [str(exact)]


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp))
