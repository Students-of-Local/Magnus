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
    head = lib["HEADER"].pack(b"LSSAV001", 1, hashlib.sha256(data).digest())
    idx = root/"sample"
    idx.write_bytes(head+rows.tobytes())
    assert call("find", "sample", "unusual")["hits"] == []
    rows["values"][4, :2] = [0, 1]
    idx.write_bytes(head+rows.tobytes())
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
    idx.write_bytes(head+rows.tobytes()[:-1])
    call("find", "sample", "unusual", fail=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as d:
        with wave.open(str(Path(d)/"input.wav"), "wb") as f:
            f.setparams((1, 2, 16000, 0, "NONE", ""))
            f.writeframes(bytes(32000)+b"\x05\x01"*16000+bytes(38400))
        test_index(Path(d))
    print("Event index and nonzero excerpt checks passed")
