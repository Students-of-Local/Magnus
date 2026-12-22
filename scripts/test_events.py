"""Deterministic local media checks. No downloads or model sessions required."""
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import wave

from types import SimpleNamespace
from unittest.mock import patch

import av
import numpy as np

TOOL = Path(__file__).resolve().parents[1]/"crates/lss-cli/src/local/events.py"
lib = runpy.run_path(str(TOOL), init_globals={"np": np})


def test_index(root):
    def call(*args, fail=False):
        p = subprocess.run([sys.executable, "-I", TOOL, *args], capture_output=True, timeout=30,
                           cwd=root, env=dict(os.environ, LSS_MODEL_DIR=str(root)))
        assert bool(p.returncode) == fail and not p.stderr and str(root).encode() not in p.stdout, p.stderr
        return json.loads(p.stdout)

    (root/"yamnet.onnx").write_bytes(b"bad")
    assert "checksum" in call("index", "audio", "input.wav", "fresh", fail=True)["error"]
    assert not (root/"fresh").exists()
    data = (root/"input.wav").read_bytes()
    rows = np.zeros(7, dtype=lib["layout"](True))
    rows["start"] = np.arange(7)*480
    rows["end"] = np.minimum(rows["start"]+975, 3200)
    rows["frame"] = np.arange(7)
    rows["values"][:, 0] = 1
    def encode():
        sha = hashlib.sha256(data).digest()
        checksum = hashlib.sha256(bytes([1])+sha+rows.tobytes()).digest()
        return lib["HEADER"].pack(b"LSSAV002", 1, sha, checksum)+rows.tobytes()
    idx = root/"sample"
    idx.write_bytes(encode())
    assert call("find", "sample", "unusual")["hits"] == []
    rows["values"][4, :2] = [0, 1]
    idx.write_bytes(encode())
    hidden = root/"hidden"
    (root/"input.wav").rename(hidden)
    assert call("find", "sample", "unusual")["hits"][0]["start_ms"] == 1920
    (root/"input.wav").write_bytes(data[:-4])
    args = ("extract", "sample", "input.wav", "1000", "2000", "cut.wav")
    call(*args, fail=True)
    assert not (root/"cut.wav").exists()
    (root/"input.wav").write_bytes(data)
    call(*args)
    call(*args, fail=True)
    with wave.open(str(root/"cut.wav")) as result:
        assert result.getnframes() == 16000 and result.readframes(16000) == b"\x05\x01"*16000
    for cut in (1, rows.itemsize):
        idx.write_bytes(encode()[:-cut])
        call("find", "sample", "unusual", fail=True)
    rows["end"][-1] = 6000
    idx.write_bytes(encode())
    call("extract", "sample", "input.wav", "1000", "6000", "short.wav", fail=True)
    assert not (root/"short.wav").exists()
    rows["values"][2, 44] = -.000001
    idx.write_bytes(encode())
    call("find", "sample", "unusual", fail=True)


def test_late_audio(root):
    src, out = root/"long.wav", root/"excerpt.wav"
    signal = np.arange(16000*200, dtype="<i2").tobytes()
    with wave.open(str(src), "wb") as f:
        f.setparams((1, 2, 16000, 0, "NONE", ""))
        f.writeframes(signal)
    rows = np.zeros(1, dtype=lib["layout"](True))
    rows["end"][0] = 200000
    args = SimpleNamespace(file=src, out=out, start=196000, end=198500)
    with tempfile.TemporaryDirectory(dir=root) as folder:
        lib["extract"](args, Path(folder), True, hashlib.sha256(src.read_bytes()).digest(), rows)
    with wave.open(str(out)) as clip:
        assert clip.getnframes() == 40000
        assert clip.readframes(40000) == signal[196*32000:198*32000+16000]


def test_display_intervals(root, index):
    for fps, start, end, expected in [(25, 100, 900, [(0, 800)]),
                                      (1, 100, 1100, [(0, 900), (900, 100)])]:
        src = root / f"delayed-{fps}.mp4"
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i",
            f"nullsrc=s=48x48:r={fps}:d=5,geq=lum='if(eq(N,0),235,16)':cb=128:cr=128",
            "-vf", f"select='eq(n,0)+eq(n,{fps})+eq(n,{fps+1})'", "-fps_mode", "vfr", src], check=True)
        data = index("video", src, 10, root/f"index-{fps}")
        out = root / f"clip-{fps}.mp4"
        with tempfile.TemporaryDirectory(dir=root) as d:
            lib["extract"](SimpleNamespace(file=src, out=out, start=start, end=end), Path(d), *data)
        with av.open(str(out)) as file:
            frames = list(file.decode(video=0))
            assert [(round(f.time*1000), round(f.duration*f.time_base*1000)) for f in frames] == expected
            assert frames[0].to_ndarray(format="gray").mean() > 220
            assert all(f.to_ndarray(format="gray").mean() < 10 for f in frames[1:])


def test_samples(root):
    class Network:
        def run(self, _, inputs):
            if "waveform" in inputs:
                return [np.eye(521, dtype="f")[42:43].repeat(7, axis=0)]
            return [np.ones((1, 512), dtype="f")]

    class Tokenizer:
        @staticmethod
        def from_buffer(_):
            return SimpleNamespace(encode=lambda q: SimpleNamespace(ids=[42]))

    env = lib["build"].__globals__
    with patch.dict(env, model=lambda _: Network(), asset=lambda _: b"display_name\n"+b"noise\n"*42+b"Cough\n"), \
            patch.dict(sys.modules, tokenizers=SimpleNamespace(Tokenizer=Tokenizer)):
        def index(kind, src, hz, folder):
            folder.mkdir()
            args = SimpleNamespace(kind=kind, file=src, index=folder/"result", hz=hz)
            lib["build"](args, folder)
            (folder/"index").unlink()
            return lib["load"](args.index)

        data = index("audio", root/"input.wav", 1, root/"audio")
        query = SimpleNamespace(query="someone coughs", limit=2, gap=481)
        first, second = lib["find"](query, *data)["hits"]
        assert abs(first["start_ms"]-second["start_ms"]) == 960
        test_display_intervals(root, index)
        for fps, hz, target in [(24, 5, 10), (30, 4, 8)]:
            src = root/f"{fps}.mp4"
            subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i",
                f"nullsrc=s=65x49:r={fps}:d=1,format=yuv444p,geq=lum='if(eq(N,{target}),240,16)':cb=128:cr=128",
                "-video_track_timescale", "90000", "-c:v", "libx264", "-pix_fmt", "yuv444p", src], check=True)
            folder = root/str(fps)
            data = index("video", src, hz, folder)
            query = SimpleNamespace(query="bright light", gap=0, limit=10)
            hits = lib["find"](query, *data)["hits"]
            hit = next(h for h in hits if h["frame_zero_based"] == target)
            query.query = "object fell off"
            result = lib["find"](query, *data)
            assert result["hits"] == [] and result["related_windows"] == hits
            clip = folder/"out.mp4"
            args = SimpleNamespace(file=src, out=clip, start=hit["start_ms"], end=hit["end_ms"])
            (folder/"export").mkdir()
            lib["extract"](args, folder/"export", *data)
            with av.open(str(clip)) as out:
                frame, = out.decode(video=0)
                assert (frame.width, frame.height) == (66, 50)
                assert frame.to_ndarray(format="gray")[:49, :65].mean() > 220


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as d:
        with wave.open(str(Path(d)/"input.wav"), "wb") as f:
            f.setparams((1, 2, 16000, 0, "NONE", ""))
            f.writeframes(bytes(32000)+b"\x05\x01"*16000+bytes(38400))
        test_index(Path(d))
        test_samples(Path(d))
        test_late_audio(Path(d))
    print("Event index and nonzero excerpt checks passed")
