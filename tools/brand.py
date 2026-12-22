"""Build the Magnus portrait directly from the editable, seated vector illustration."""
import argparse
import unittest
from pathlib import Path
from xml.etree import ElementTree as ET

BRAND = Path(__file__).resolve().parents[1] / "docs" / "brand"
LAYERS = {
    "figure", "eyes", "muzzle", "head", "cap", "pipe", "tail", "coat", "chest",
    "grip", "investigate", "glass", "handle", "left-foreleg", "planted-paw",
    "cravat", "shoulder", "hind-left", "hind-right", "pin", "glint", "rim",
}
CROP = """<clipPath id="bust">
  <path d="M132-26H933V603C883 740 717 803 541 803C344 803 191 748 132 603Z"/>
</clipPath>"""


def layers(svg, required):
    root = ET.fromstring(svg)
    ids = [e.get("id") for e in root.iter() if "id" in e.attrib]
    if len(ids) != len(set(ids)) or not required.issubset(ids):
        raise ValueError(f"Missing or duplicate layers {required.difference(ids)}")
    return root


def portrait(master):
    root = layers(master, LAYERS)
    pose = root.find(".//*[@id='investigate']")
    if not {"glass", "handle", "left-foreleg", "grip", "glint"} <= {e.get("id") for e in pose.iter()}:
        raise ValueError("Keep the lens and the paw in one posing group")
    namespace = "http://www.w3.org/2000/svg"
    ET.register_namespace("", namespace)
    root.attrib.update(viewBox="108 -30 860 860", width="860", height="860")
    desc = root.find(f"{{{namespace}}}desc")
    desc.text = desc.text.replace("A seated fawn mastiff", "Portrait of a fawn mastiff")
    root.find(f"{{{namespace}}}defs").append(ET.fromstring(CROP))
    figure = root.find(".//*[@id='figure']")
    cropped = ET.Element(f"{{{namespace}}}g", {"clip-path": "url(#bust)"})
    cropped.text = cropped.tail = "\n"
    for part in list(figure):
        figure.remove(part)
        if part.get("id") not in {"tail", "hind-right", "hind-left", "planted-paw"}:
            cropped.append(part)
    figure.append(cropped)
    return ET.tostring(root, encoding="unicode") + "\n"


class BrandCheckout(unittest.TestCase):
    def test_committed_portrait_rebuilds_from_tracked_assets(self):
        """A file left by a designer outside Git must not make a checkout pass."""
        import subprocess
        import sys
        import tempfile

        root = BRAND.parent.parent
        with tempfile.TemporaryDirectory() as directory:
            checkout = Path(directory)
            for name in ("tools/brand.py", "docs/brand/magnus-full.svg",
                         "docs/brand/wordmark.svg", "docs/brand/magnus.svg"):
                dest = checkout / name
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(subprocess.check_output(
                    ["git", "show", f"HEAD:{name}"], cwd=root
                ))
            cmd = [sys.executable, "-I", "tools/brand.py"]
            subprocess.run([*cmd, "--check"], cwd=checkout, check=True)
            portrait_file = checkout / "docs/brand/magnus.svg"
            original = portrait_file.read_text(encoding="utf-8")
            portrait_file.unlink()
            subprocess.run(cmd, cwd=checkout, check=True)
            self.assertEqual(portrait_file.read_text(encoding="utf-8"), original)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    output = BRAND / "magnus.svg"
    image = portrait((BRAND / "magnus-full.svg").read_text(encoding="utf-8"))
    layers((BRAND / "wordmark.svg").read_text(encoding="utf-8"), set("MAGNUS") | {"spark"})
    if args.check:
        if output.read_text(encoding="utf-8") != image:
            raise SystemExit("Stale portrait. Run python3 tools/brand.py")
    else:
        output.write_bytes(image.encode())
