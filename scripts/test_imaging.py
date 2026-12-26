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
    for kind, uid in [("DX", "1.2.840.10008.5.1.4.1.1.1.1"), ("CR", "1.2.840.10008.5.1.4.1.1.1")]:
        ds.Modality = kind
        ds.file_meta.MediaStorageSOPClassUID = uid
        sample = io.BytesIO()
        ds.save_as(sample, enforce_file_format=True)
        assert check(sample.getvalue(), "2")["stored_min"] == -9
    ds.NumberOfFrames, ds.Columns, ds.PixelRepresentation = 1, 3, 0
    for bits, pixels, level in [(8, bytes([255])*3, 255), (16, struct.pack("<3H", *([60000]*3)), 60000)]:
        ds.BitsAllocated = ds.BitsStored = bits
        ds.HighBit = bits - 1
        ds.PixelData = pixels
        sample = io.BytesIO()
        ds.save_as(sample, enforce_file_format=True)
        assert check(sample.getvalue()) == dict(shape=[1, 3, 1], index=1, stored_min=level,
                                                stored_max=level, constant=True)
    check(data.replace(b"1.2.3.4", b"1.02.34"), fail=True)
    check(data.replace(b"1.2.3.4", b"INVALID"), fail=True)
    check(data.replace(b"CS\x02\x00MR", b"CS\x02\x00DX"), fail=True)
    check(data[:156] + b"\0\0" + data[158:], fail=True)
    # Retain a valid group length while omitting each mandatory field.
    pos = 144
    for element in (1, 2, 3, 16, 18):
        assert data[pos:pos+4] == struct.pack("<HH", 2, element)
        header = 12 if element == 1 else 8
        length = int.from_bytes(data[pos+6:pos+8], "little") if element != 1 else 2
        removed = header + length
        changed = bytearray(data[:pos] + data[pos+removed:])
        changed[140:144] = (int.from_bytes(data[140:144], "little") - removed).to_bytes(4, "little")
        check(changed, fail=True)
        pos += removed
    assert check(data, "2") == dict(shape=[1, 2, 2], index=2, stored_min=-9, stored_max=12, constant=False)
    for i in ("0", "3"):
        check(data, i, fail=True)
    check(data[:-2], fail=True)
    check(data.replace(b"IS\x02\x002 ", b"IS\x02\x003 "), fail=True)
    check(data.replace(b"IS\x02\x002 ", b"IS\x08\x00PRIVATE "), fail=True)
    check(data.replace(b"\x01\x01US\x02\x00\x10\x00", b"\x01\x01US\x02\x00\x0c\x00"), fail=True)
    uid = b"1.2.840.10008.1.2.1"
    end = 144 + int.from_bytes(data[140:144], "little")
    def field(group, element, vr, raw):
        return struct.pack("<HH2sH", group, element, vr, len(raw)) + raw

    for element, vr in [(19, b"SH"), (22, b"AE")]:
        for raw in (b"x"*18, b"   "+b" ", b"bad\\", b"bad\x01"):
            meta = bytearray(data[:pos] + field(2, element, vr, raw))
            meta[140:144] = (len(meta)-144).to_bytes(4, "little")
            check(meta + data[end:], fail=True)
    for element, raw in [(22, str(MRImageStorage).encode()), (24, b"1.2.3.4")]:
        pair = field(8, element, b"UI", raw + bytes(len(raw) % 2))
        assert check(data[:end] + pair + data[end:])["constant"]
        check(data[:end] + pair.replace(raw, raw[:-1]+b"2") + data[end:], fail=True)
    deflated = bytearray(data[:end].replace(b"UI\x14\0" + uid + b"\0", b"UI\x16\0" + uid + b".99"))
    assert len(deflated) == end + 2
    deflated[140:144] = (len(deflated)-144).to_bytes(4, "little")
    plain = bytes(deflated) + data[end:]
    check(plain, fail=True)
    deflated.extend(zlib.compress(data[end:], wbits=-15))
    check(deflated, fail=True)
    inspect = runpy.run_path(str(Path(__file__).resolve().parents[1]/"crates/lss-cli/src/local/inspect_data.py"))
    with patch("zlib.decompress", side_effect=AssertionError), patch("pydicom.filereader.read_dataset", side_effect=AssertionError):
        for raw in (plain, bytes(deflated)):
            try:
                inspect["dicom"](raw)
            except ValueError:
                pass
            else:
                raise AssertionError
print("Synthetic DICOM checks passed")
