"""Run with the inspection interpreter. Optionally pass the SymPy interpreter."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import trimesh

LOCAL = Path(__file__).resolve().parents[1] / "crates/lss-cli/src/local"
MATH = sys.argv[1] if len(sys.argv) > 1 else sys.executable


def run(mode, *args, reject=False, embedded=True):
    math = mode in {"diff", "integrate", "series", "factor"}
    script = LOCAL / ("calculus.py" if math else "inspect_data.py")
    source = ["-c", script.read_text(encoding="utf-8")] if embedded else [script]
    p = subprocess.run([MATH if math else sys.executable, "-I", *source, mode, *args],
                       capture_output=True, timeout=20)
    assert not p.stderr and len(p.stdout) <= 16_385 and b"PRIVATE" not in p.stdout, p
    report = json.loads(p.stdout)
    assert p.returncode == (2 if reject else 0) and ("error" in report) == reject, report
    return report


with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    src = root / "PRIVATE.csv"
    src.write_text('note,y\n"a\nb",1\nb,\nc,5\n')
    stats = run("csv", src, "y", embedded=False)["result"]
    assert (stats["n"], stats["missing"], stats["linear_slope_per_record"]) == (2, 1, 2)
    src.write_text("y\n" + "".join(f"{200 if i == 943 else i % 5}\n" for i in range(1, 10001)))
    stats = run("csv", src, "y")["result"]
    assert stats["outlier_count"] == 1 and stats["outliers"][0]["record"] == 943
    src.write_text("y\nPRIVATE\n")
    run("csv", src, "y", reject=True)
    path = root / "solid.stl"
    box = trimesh.creation.box()
    (box + box.copy().apply_translation([6, 0, 0])).export(path)
    mesh = run("stl", path, "--near", "6", "2", "0")["result"]
    assert mesh["components"] == 2 and mesh["watertight"] and mesh["bad_edges"] == 0
    assert mesh["largest"][1]["bounds"] == [[5.5, -.5, -.5], [6.5, .5, .5]]
    near = mesh["nearest"]
    assert near["distance"] == 1.5 and near["point"] == [6, .5, 0] and near["face_zero_based"] >= 12
    box.update_faces(list(range(1, 12)))
    box.export(path)
    broken = run("stl", path)["result"]
    assert broken["bad_edges"] == 3 and not broken["watertight"] and broken["components"] == 1
    marker = root / "executed"
    src.write_text(f"open({str(marker)!r},'w')\ndef f(x=[]):\n return x\n return 2\ndef f(): pass\n")
    assert run("python", src)["result"]["issue_count"] == 3 and not marker.exists()
    src.write_text("def PRIVATE(:\n")
    assert run("python", src)["result"]["issues"][0]["reason"] == "syntax"
    src.write_text("(" * 5000 + "x" + ")" * 5000)
    assert run("python", src)["result"]["issues"][0]["reason"] == "syntax"
    src.write_bytes(b"#" * 2_000_000)
    assert run("python", src)["result"]["issue_count"] == 0
    src.write_bytes(b"#" * 2_000_001)
    run("python", src, reject=True)
    run("diff", f"open({str(marker)!r},'w')", reject=True)
    assert not marker.exists()

assert run("diff", "sin(x**2)", embedded=False)["result"] == "2*x*cos(x**2)"
integral = run("integrate", "x**2*sin(x)")
assert integral["derivative_verified"] and integral["result"] == "-x**2*cos(x) + 2*x*sin(x) + 2*cos(x)"
assert run("series", "exp(x)")["result"] == "1 + x + x**2/2 + x**3/6 + x**4/24 + x**5/120 + x**6/720 + O(x**7)"
factors = run("factor", "x**2-1")["result"]
assert factors == "(x - 1)*(x + 1)" and run("series", factors)["result"] == "x**2 - 1"
assert run("diff", "(x**10)**10")["result"] == "100*x**99"
assert run("diff", "x".ljust(160))["result"] == "1"
for bad in ("x".ljust(161), "x**11", "(((100000**10)**10)**10)**10", "1/(1/0)", "PRIVATE(x)", "x.__class__"):
    run("diff", bad, reject=True)
print("Passed CSV, Python, STL, symbolic operations and limits")
