"""Verify local CLI and MCP timing on generated PCM and a Podcasting 2.0 transcript."""
import json
import os
from pathlib import Path
import random
import runpy
import struct
import tempfile
import wave

helpers = runpy.run_path("scripts/check-audio.py")
search, write = helpers["search"], helpers["write"]

with tempfile.TemporaryDirectory() as folder:
    rng = random.Random(279)
    samples = [rng.randrange(-32000, 32000) for _ in range(48000)]
    audio = write(Path(folder) / "episode.wav", samples)
    transcript = audio.with_name(audio.name + ".transcript.json")
    query = "time and tide wait here"
    timings = [1117, 1541, 1881, 2252, 2873, 3029]
    rows = [dict(body=word, startTime=a / 1000, endTime=b / 1000, speaker="Host")
            for word, a, b in zip(query.split(), timings, timings[1:])]
    transcript.write_text(json.dumps(dict(version="1.0.0", segments=rows)), encoding="utf-8")
    hit, = search(query, [audio], flag=None)["items"]
    assert (hit["source"], hit["start_ms"], hit["end_ms"]) == (str(transcript), 1117, 3029)
    assert hit["evidence"] == "Supplied segment times (ms) | " + query
    with wave.open(str(audio)) as stream:
        stream.setpos(hit["start_ms"] * 8)
        excerpt = stream.readframes((hit["end_ms"] - hit["start_ms"]) * 8)
    original = samples[1117 * 8:3029 * 8]
    assert excerpt == struct.pack(f"<{len(original)}h", *original)
    assert not search("tide and time", [audio], flag=None)["items"]
    if os.name == "posix":
        transcript.rename(transcript.with_suffix(".bak"))
        os.mkfifo(transcript)
        assert not search(query, [audio], flag=None)["items"]
    print(f"CLI and MCP located 1117 to 3029 ms. Verified {len(original)} PCM samples.")
