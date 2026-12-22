"""Check a copied CLI in isolation. No downloads, models or optional packages."""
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
    for args in [(private,), ("inspect", "python", root/"PRIVATE"), ("book", private)]:
        call(*args, fail=True)
    call("events", "models", runtime=root/"PRIVATE", fail=True)
    assert "yamnet.onnx" in call("events", "models")
    trailing = subprocess.check_output([binary, "local", "events", "models", "--json"], cwd=root,
                                       env=dict(os.environ, LSS_MEDIA_PYTHON=sys.executable))
    assert "yamnet.onnx" in json.loads(trailing)
    assert call("inspect", "python", private)["result"]["issues"][0]["reason"] == "syntax"
    print("Portable local CLI passed")
