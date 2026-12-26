"""Exercise optional DICOM inspection with synthetic pixel data, using the selected interpreter."""
import io
import json
from pathlib import Path
import runpy
import struct
import subprocess
import sys
import tempfile
from unittest.mock import patch
import zlib

from pydicom.dataset import FileDataset, FileMetaDataset
from pydicom.uid import ExplicitVRLittleEndian, MRImageStorage

binary = Path(sys.argv[1]).resolve()
meta = FileMetaDataset()
meta.MediaStorageSOPClassUID = MRImageStorage
meta.MediaStorageSOPInstanceUID = "1.2.3.4"
meta.TransferSyntaxUID = ExplicitVRLittleEndian
ds = FileDataset(None, {}, file_meta=meta, preamble=bytes(128))
ds.Modality = "MR"
ds.PatientName = "PRIVATE"
ds.Rows, ds.Columns, ds.NumberOfFrames = 1, 2, 2
ds.BitsAllocated = ds.BitsStored = 16
ds.HighBit = 15
ds.SamplesPerPixel = ds.PixelRepresentation = 1
ds.PhotometricInterpretation = "MONOCHROME2"
ds.PixelData = struct.pack("<4h", 7, 7, -9, 12)
buf = io.BytesIO()
ds.save_as(buf, enforce_file_format=True)
data = buf.getvalue()

with tempfile.TemporaryDirectory() as d:
    path = Path(d) / "PRIVATE.dcm"

    def check(raw, *args, fail=False):
        import os
        path.write_bytes(raw)
        p = subprocess.run([binary, "local", "inspect", "dicom", path, *args],
                           env=dict(os.environ, LSS_LOCAL_PYTHON=sys.executable),
                           timeout=20, cwd=d, capture_output=True)
        assert not p.stderr and b"PRIVATE" not in p.stdout and bool(p.returncode) == fail, p
        out = json.loads(p.stdout)
        if fail:
            assert set(out) == {"error"}
        else:
            return out["result"]

    assert check(data)["constant"]
    assert check(data, "2") == dict(shape=[1, 2, 2], index=2, stored_min=-9, stored_max=12, constant=False)
    for i in ("0", "3"):
        check(data, i, fail=True)
    check(data[:-2], fail=True)
    check(data.replace(b"IS\x02\x002 ", b"IS\x02\x003 "), fail=True)
    check(data.replace(b"IS\x02\x002 ", b"IS\x08\x00PRIVATE "), fail=True)
    check(data.replace(b"\x01\x01US\x02\x00\x10\x00", b"\x01\x01US\x02\x00\x0c\x00"), fail=True)
    uid = b"1.2.840.10008.1.2.1"
    end = 144 + int.from_bytes(data[140:144], "little")
    deflated = bytearray(data[:end].replace(b"UI\x14\0" + uid + b"\0", b"UI\x16\0" + uid + b".99\0"))
    deflated[140:144] = (len(deflated)-144).to_bytes(4, "little")
    deflated.extend(zlib.compress(data[end:], wbits=-15))
    check(deflated, fail=True)
    inspect = runpy.run_path(str(Path(__file__).resolve().parents[1]/"crates/lss-cli/src/local/inspect_data.py"))
    with patch("zlib.decompress", side_effect=AssertionError), patch("pydicom.filereader.read_dataset", side_effect=AssertionError):
        try:
            inspect["dicom"](bytes(deflated))
        except ValueError:
            pass
        else:
            raise AssertionError
print("Synthetic DICOM checks passed")
