"""Inspect one explicitly selected local research file."""
import ast
import csv
import hashlib
import io
import json
import logging
import math
import os
import re
import signal
import struct
import stat
import sys
import threading
import warnings


def read_file(path, limit):
    before = os.lstat(path)
    if not stat.S_ISREG(before.st_mode) or before.st_size > limit:
        raise ValueError
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    with os.fdopen(os.open(path, flags), "rb") as source:
        if not os.path.samestat(before, os.fstat(source.fileno())):
            raise ValueError
        data = source.read(limit + 1)
    if len(data) != before.st_size:
        raise ValueError
    return data


def column(data, key):
    import numpy as np

    csv.field_size_limit(32 << 20)
    rows = csv.reader(io.StringIO(data.decode("utf-8-sig"), newline=""), strict=True)
    header = next(rows)
    if not key or header.count(key) != 1:
        raise ValueError
    index = header.index(key)
    values = []
    for record, row in enumerate(rows, 1):
        if not row and len(header) == 1:
            row = [""]
        if record > 1_000_000 or len(row) != len(header):
            raise ValueError
        cell = row[index].strip()
        if not cell:
            values.append(np.nan)
            continue
        value = float(cell)
        if not math.isfinite(value) or abs(value) > 1e100:
            raise ValueError
        values.append(value)

    positions = np.flatnonzero(np.isfinite(values))
    y = np.asarray(values)[positions]
    if len(y) < 2:
        raise ValueError
    x = positions - positions.mean()
    median = float(np.median(y))
    delta = np.abs(y - median)
    mad = float(np.median(delta))
    q05, q25, q75, q95 = np.quantile(y, [.05, .25, .75, .95])
    scale = mad / .67448975 if mad else (q75 - q25) / 1.349
    hits = np.flatnonzero(delta > 3.5 * scale)
    examples = [
        dict(record=int(positions[i]) + 1, value=float(y[i]),
             robust_z=float((y[i] - median) / scale) if scale and delta[i] / sys.float_info.max <= scale else None)
        for i in hits[np.argsort(-delta[hits], kind="stable")[:30]]
    ]
    return dict(n=len(y), missing=len(values) - len(y), median=median, mad=mad,
                mean=float(y.mean()), stddev_sample=float(y.std(ddof=1)), p05_p95=[q05, q95],
                linear_slope_per_record=float(x @ (y - y.mean()) / (x @ x)),
                outlier_count=len(hits), outliers=examples)


def mesh(data, point):
    import numpy as np
    import trimesh

    stl = trimesh.exchange.stl.load_stl(io.BytesIO(data))
    solids = stl["geometry"].values() if "geometry" in stl else [stl]
    vertices = np.vstack([solid["vertices"] for solid in solids])
    if not 0 < len(vertices) <= 1_200_000 or not (np.abs(vertices) <= 1e9).all():
        raise ValueError
    unique, inverse = np.unique(vertices, axis=0, return_inverse=True)
    m = trimesh.Trimesh(unique, inverse.reshape(-1, 3), process=False)
    edges, edge_ids, counts = np.unique(m.edges_sorted, axis=0, return_inverse=True, return_counts=True)
    bad = np.flatnonzero(counts != 2)
    issues = [dict(edge=m.vertices[edges[i]].tolist(), adjacent_faces=int(counts[i])) for i in bad[:20]]
    # Connect faces through their edges, even when three or more share one edge.
    n = len(m.faces)
    links = np.column_stack((m.edges_face, n + edge_ids.ravel()))
    labels = trimesh.graph.connected_component_labels(links, n + len(edges))[:n]
    sizes = np.bincount(labels)
    parts = []
    for i in np.argsort(-sizes, kind="stable")[:20]:
        points = m.triangles[labels == i].reshape(-1, 3)
        parts.append(dict(faces=int(sizes[i]), bounds=[points.min(0).tolist(), points.max(0).tolist()]))
    result = dict(faces=len(m.faces), watertight=bool(m.is_watertight),
                  winding_consistent=bool(m.is_winding_consistent), components=len(sizes),
                  largest=parts, bad_edges=len(bad), edge_examples=issues,
                  degenerate_faces=int((~m.nondegenerate_faces()).sum()),
                  duplicate_faces=int((~m.unique_faces()).sum()))
    if point:
        if not (np.abs(point) <= 1e9).all():
            raise ValueError
        q, distance, face = trimesh.proximity.closest_point_naive(m, [point])
        result["nearest"] = dict(face_zero_based=int(face[0]), point=q[0].tolist(),
                                 distance=float(distance[0]), triangle=m.triangles[face[0]].tolist())
    return result


def lint(data):
    try:
        tree = ast.parse(data.decode("utf-8-sig"))
        compile(tree, "<source>", "exec", dont_inherit=True)  # Check statement context without running it.
    except SyntaxError as exc:
        return dict(issue_count=1, issues=[dict(line=exc.lineno, reason="syntax", column=exc.offset)])
    findings = []
    count = 0

    def issue(node, reason):
        nonlocal count
        count += 1
        if count <= 100:
            findings.append(dict(line=node.lineno, column=node.col_offset + 1, reason=reason))

    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            for value in node.args.defaults + node.args.kw_defaults:
                if isinstance(value, (ast.List, ast.Dict, ast.Set)):
                    issue(value, "shared mutable default")
        for _, body in ast.iter_fields(node):
            if not isinstance(body, list) or not body or not isinstance(body[0], ast.stmt):
                continue
            names = set()
            for i, stmt in enumerate(body):
                if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                    if stmt.name in names and not stmt.decorator_list:
                        issue(stmt, "repeated definition")
                    names.add(stmt.name)
                if i and isinstance(body[i - 1], (ast.Return, ast.Raise, ast.Break, ast.Continue)):
                    issue(stmt, "unreachable statement")
    return dict(issue_count=count, issues=findings)


def require(ok):
    if not ok:
        raise ValueError


def locations(values):
    hits = []
    for n in values:
        if len(hits) == 64:
            return dict(locations=hits, more=True)
        hits.append(n)
    return dict(locations=hits, more=False)


def find_bytes(data, encoding, query):
    import base64
    require(0 < len(query) <= 2048)
    match encoding:
        case "utf8":
            needle = query.encode()
        case "hex":
            require(re.fullmatch("[a-fA-F0-9]+", query))
            needle = bytes.fromhex(query)
        case "base64":
            needle = base64.b64decode(query, validate=True)
            require(base64.b64encode(needle).decode() == query)
        case _:
            raise ValueError
    require(len(needle) <= 1024)

    def offsets():
        pos = 0
        while (index := data.find(needle, pos)) >= 0:
            yield index
            pos = index + 1

    return dict(unit="byte_offset", **locations(offsets()))


def lines(data):
    for n, line in enumerate(io.BytesIO(data), 1):
        require(n <= 2_000_000 and len(line) <= 1 << 20 and b"\0" not in line)
        yield n, line.decode("utf-8").strip()


def assembly(data, mnemonic):
    token = r"[A-Za-z][A-Za-z0-9_.]{0,47}"
    require(re.fullmatch(token, mnemonic))
    # One optional label, followed by the first opcode in a simple listing.
    pattern = re.compile(r"(?:[.\w$]+:\s*)?(" + token + r")(?=\s|;|#|//|$)")
    hits = []
    for n, line in lines(data):
        m = pattern.match(line)
        if m and m[1].lower() == mnemonic.lower() and len(hits) < 65:
            hits.append(n)
    return dict(unit="line", **locations(hits))


def fasta(data, record=None):
    require(record is None or (0 < len(record) <= 512 and record.split() == [record]))
    count = total = 0
    found = []
    current = None
    for n, line in lines(data):
        if line.startswith(">"):
            require(len(line) > 1 and not line[1].isspace() and
                    (not current or current["length"] > 0))
            count += 1
            current = dict(record=count, line=n, length=0)
            if len(found) < 65 and (record is None or record == line[1:].split(None, 1)[0]):
                found.append(current)
        elif line:
            require(current and re.fullmatch("[ACGTURYSWKMBDHVNacgturyswkmbdhvn]+", line))
            current["length"] += len(line)
            current["end_line"] = n
            total += len(line)
    require(current and current["length"])
    return dict(records=count, total_length=total, **locations(found))


def plane(data, shape, bits, signed, little, index):
    from array import array
    height, width, depth = shape
    size = width * height * (bits // 8)
    require(min(shape) > 0 and len(data) == size * depth and re.fullmatch("[1-9][0-9]{0,8}", index))
    n = int(index)
    require(n <= depth)
    code = "b" if bits == 8 else "h"
    samples = array(code if signed else code.upper())
    samples.frombytes(data[size * (n-1):size * n])
    if little != (sys.byteorder == "little"):
        samples.byteswap()
    low, high = min(samples), max(samples)
    return dict(shape=shape, index=n, stored_min=low, stored_max=high, constant=low == high)


def nifti(data, index="1"):
    require(len(data) >= 352 and data[344:352] == b"n+1\0" + bytes(4))
    endian = "<" if data[:4] == struct.pack("<i", 348) else ">"
    require(struct.unpack_from(endian + "i", data)[0] == 348)
    dims, x, y, z = struct.unpack_from(endian + "4h", data, 40)
    code, bits = struct.unpack_from(endian + "2h", data, 70)
    offset, = struct.unpack_from(endian + "f", data, 108)
    require(dims == 3 and offset >= 352 and offset % 16 == 0 and
            (code, bits) in {(2, 8), (256, 8), (4, 16), (512, 16)})
    return plane(memoryview(data)[int(offset):], (y, x, z), bits, code in {4, 256}, endian == "<", index)


def dicom(data, index="1"):
    # Validate a bounded, flat Part 10 subset before any library parser sees it.
    require(data[128:132] == b"DICM")
    pos, last = 132, -1
    meta = {0: b"UL", 1: b"OB", 2: b"UI", 3: b"UI", 16: b"UI", 18: b"UI",
            19: b"SH", 22: b"AE", 23: b"AE", 24: b"AE"}
    fields = {0x80060: b"CS", 0x280002: b"US", 0x280004: b"CS", 0x280008: b"IS",
              0x280010: b"US", 0x280011: b"US", 0x280100: b"US", 0x280101: b"US",
              0x280102: b"US", 0x280103: b"US"}
    selected = bytearray()
    end = None
    meta_values = {}
    modalities = {b"1": "CR", b"1.1": "DX", b"1.1.1": "DX", b"4": "MR", b"4.1": "MR", b"4.4": "MR"}
    for _ in range(10000):
        start = pos
        group, element, vr, length = struct.unpack_from("<HH2sH", data, pos)
        tag = group << 16 | element
        require(tag > last and re.fullmatch(b"[A-Z]{2}", vr))
        last = tag
        pos += 8
        if vr in b"OB OD OF OL OV OW SQ SV UC UN UR UT UV".split():
            require(length == 0)
            length, = struct.unpack_from("<I", data, pos)
            pos += 4
        require(length % 2 == 0 and pos + length <= len(data))
        value = memoryview(data)[pos:pos + length]
        pos += length
        if group == 2:
            require(vr == meta[element] and length <= 64)
            if element == 0:
                require(start == 132 and length == 4)
                end = pos + int.from_bytes(value, "little")
            raw = bytes(value)
            if element == 1:
                require(raw == b"\0\1")
            if vr == b"UI":
                raw = raw.removesuffix(b"\0")
                components = raw.split(b".")
                require(len(components) >= 2 and all(re.fullmatch(b"0|[1-9][0-9]*", v) for v in components))
                require(components[0] in {b"0", b"1", b"2"} and
                        (components[0] == b"2" or int(components[1]) <= 39))
            if vr in (b"SH", b"AE"):
                require(len(raw) <= 16 and raw.strip() and b"\\" not in raw
                        and all(32 <= c <= 126 for c in raw))
            if element == 16:
                require(raw == b"1.2.840.10008.1.2.1")
            meta_values[element] = raw
            require(pos <= end)
        else:
            require(start >= end)
            if start == end:
                require({0, 1, 2, 3, 16, 18} <= meta_values.keys())
                prefix = b"1.2.840.10008.5.1.4.1.1."
                require(meta_values[2].startswith(prefix))
                modality = modalities[meta_values[2][len(prefix):]]
            if tag == 0x7fe00010:
                require(vr in (b"OW", b"OB") and pos == len(data))
                break
            if tag in (0x80016, 0x80018):
                uid = meta_values[2 if tag == 0x80016 else 3]
                require(vr == b"UI" and value == uid + b"\0" * (len(uid) % 2))
            if tag in fields:
                require(vr == fields[tag] and (length == 2 if vr == b"US" else 0 < length <= 16))
                if vr == b"IS":
                    require(re.fullmatch(rb"[1-9][0-9]* ?", value))
                selected.extend(data[start:pos])
    else:
        raise ValueError

    from pydicom.filereader import read_dataset
    ds = read_dataset(io.BytesIO(selected), is_implicit_VR=False, is_little_endian=True)
    require(ds.Modality == modality and ds.SamplesPerPixel == 1 and
            ds.PhotometricInterpretation in {"MONOCHROME1", "MONOCHROME2"})
    bits, frames = ds.BitsAllocated, int(ds.get("NumberOfFrames", 1))
    require(bits in {8, 16} and ds.BitsStored == bits == ds.HighBit + 1 and
            ds.PixelRepresentation in (0, 1) and (bits == 8 or vr == b"OW"))
    size = ds.Rows * ds.Columns * frames * (bits // 8)
    require(len(value) == size + size % 2)
    return plane(value[:size], (ds.Rows, ds.Columns, frames), bits, ds.PixelRepresentation, True, index)


def main(mode, path, *args):
    data = read_file(path, 2_000_000 if mode == "python" else 32 << 20)
    match mode, args:
        case "bytes", [encoding, query]:
            result = find_bytes(data, encoding, query)
        case "asm", [mnemonic]:
            result = assembly(data, mnemonic)
        case "fasta" | "dicom" | "nifti", [] | [_]:
            result = {"fasta": fasta, "dicom": dicom, "nifti": nifti}[mode](data, *args)
        case "csv", [key]:
            result = column(data, key)
        case "python", []:
            result = lint(data)
        case "stl", []:
            result = mesh(data, None)
        case "stl", ["--near", x, y, z]:
            result = mesh(data, [float(x), float(y), float(z)])
        case _:
            raise ValueError
    return dict(sha256=hashlib.sha256(data).hexdigest(), result=result,
                notice="Check reported locations against the original file.")


def timeout():
    os.write(1, b'{"error":"Inspection timed out"}\n')
    os._exit(2)


if __name__ == "__main__":
    # The OS can stop a native operation even if the timer thread cannot run.
    if hasattr(signal, "SIGALRM"):
        signal.signal(signal.SIGALRM, signal.SIG_DFL)
        signal.alarm(15)
    timer = threading.Timer(15 - 0.1, timeout)
    timer.daemon = True
    timer.start()
    try:
        if sys.platform.startswith("linux"):
            import resource
            soft, hard = resource.getrlimit(resource.RLIMIT_AS)
            if soft == resource.RLIM_INFINITY or soft > 1536 << 20:
                resource.setrlimit(resource.RLIMIT_AS, (1536 << 20, hard))
        os.environ["OPENBLAS_NUM_THREADS"] = "1"
        warnings.simplefilter("ignore")
        logging.disable(logging.CRITICAL)
        output = json.dumps(main(*sys.argv[1:]), allow_nan=False)
        if len(output) > 16_384:
            raise ValueError
    except ImportError:
        print('{"error":"Missing inspection dependency"}')
        sys.exit(2)
    except Exception:
        print('{"error":"Invalid arguments, file or inspection limit"}')
        sys.exit(2)
    finally:
        timer.cancel()
    print(output)
