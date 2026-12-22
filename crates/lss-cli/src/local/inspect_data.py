"""Inspect one explicitly selected CSV, Python source or STL file."""
import ast
import csv
import hashlib
import io
import json
import logging
import math
import os
import signal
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


def main(mode, path, *args):
    data = read_file(path, 2_000_000 if mode == "python" else 32 << 20)
    match mode, args:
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
