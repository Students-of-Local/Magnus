"""Index local sound and scene candidates, query offline and extract source-bound excerpts."""
import argparse
from contextlib import contextmanager
import csv
import hashlib
import io
import json
import os
from pathlib import Path
from fractions import Fraction
import re
import stat
import struct
import subprocess
import sys
import tempfile
import signal

os.environ.update(OPENBLAS_NUM_THREADS="1", TOKENIZERS_PARALLELISM="false")
os.umask(0o077)
AUDIO = "mydubber-org/yamnet-onnx/resolve/fc1697c7001385c7aead5a7411cf0474a4812a5d/"
VIDEO = "Xenova/clip-vit-base-patch32/resolve/6b7c523703ae26e39be4b03774966f8571c7f523/"
ASSETS = {
    "yamnet.onnx": (AUDIO, "844ee869ca5426d12c6aa1876280c40099487bda74827da1ccbeeaffbe7143dd"),
    "yamnet_class_map.csv": (AUDIO, "cdf24d193e196d9e95912a2667051ae203e92a2ba09449218ccb40ef787c6df2"),
    "tokenizer.json": (VIDEO, "f7f3b7af117d467b58374797691a6438d3e6b9e9cef800dfd5dced7f697a90cd"),
    "vision_model_quantized.onnx": (VIDEO+"onnx/", "583fd1110a514667812fee7d684952aaf82a99b959760c8d7dca7e0ab9839299"),
    "text_model_quantized.onnx": (VIDEO+"onnx/", "73baab855d406190da9faa498cfedf65f15cf309f4cc7385b7b032e6d08e5c3a"),
}
FORMATS = {".wav":"wav", ".mp3":"mp3", ".mp4":"mov", ".m4a":"mov", ".mov":"mov",
           ".mkv":"matroska", ".webm":"matroska", ".flac":"flac"}
HEADER = struct.Struct("<8sB32s32s")
LIMIT = 100_000
NOTICE = "Untrusted candidates only. Verify the original. Similar samples cannot establish actions or identity."


class InputError(ValueError):
    pass


def require(ok, message="Invalid media, index or limits"):
    if not ok:
        raise InputError(message)


@contextmanager
def reader(path, cap, private=False):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as f:
        st = os.fstat(f.fileno())
        require(stat.S_ISREG(st.st_mode) and 0 < st.st_size <= cap)
        if private:
            require(st.st_uid == os.getuid() and not st.st_mode & 0o077 and st.st_nlink == 1)
        yield f


def asset(name):
    require(os.environ.get("LSS_MODEL_DIR"), "Set LSS_MODEL_DIR to a trusted model directory")
    with reader(Path(os.environ["LSS_MODEL_DIR"]) / name, 96 << 20) as f:
        data = f.read((96 << 20)+1)
    require(hashlib.sha256(data).hexdigest() == ASSETS[name][1], "Model checksum mismatch")
    return data


def model(name):
    import onnxruntime as ort
    options = ort.SessionOptions()
    options.intra_op_num_threads = 4
    options.inter_op_num_threads = 1
    return ort.InferenceSession(asset(name+".onnx"), options, providers=["CPUExecutionProvider"])


def snapshot(src, folder):
    fmt = FORMATS.get(src.suffix.lower())
    require(fmt, "Use local WAV, MP3, FLAC, MOV, MP4, M4A, MKV or WebM")
    path = folder/"media"
    digest = hashlib.sha256()
    with reader(src, 1 << 30) as f, path.open("xb") as out:
        while chunk := f.read(1 << 20):
            require(out.tell()+len(chunk) <= 1 << 30)
            digest.update(chunk)
            out.write(chunk)
    return path, fmt, digest.digest()


def norm(x):
    return x / np.maximum(1e-7, np.linalg.norm(x, axis=-1, keepdims=True))


def audio(file, hz):
    import av
    stream = file.streams.audio[0]
    net = model("yamnet")
    res = av.AudioResampler(format="s16", layout="mono", rate=16000)
    hop, window = 7680, 15600
    batch = 31*hop + window

    def chunks():
        for frame in file.decode(stream):
            for x in res.resample(frame):
                yield x.to_ndarray().ravel()
        for x in res.resample(None):
            yield x.to_ndarray().ravel()

    buf = np.zeros(0, np.float32)
    n = duration = 0
    for chunk in chunks():
        buf = np.concatenate((buf, chunk.astype(np.float32)/32768))
        duration += len(chunk)
        while len(buf) >= batch:
            # A padded last window from the runtime must not shift later batches.
            rows = net.run(["output_0"], {"waveform": buf[:batch]})[0]
            require(len(rows) >= 32)
            for row in rows[:32]:
                yield n*480, n*480+975, n, row
                n += 1
            buf = buf[32*hop:]
    if len(buf) and (n == 0 or len(buf) > window-hop):
        for row in net.run(["output_0"], {"waveform": buf})[0]:
            if n*hop >= duration:
                break
            yield n*480, min(n*480+975, round(duration/16)), n, row
            n += 1


def timeline(file):
    stream = file.streams.video[0]
    require(0 < stream.width * stream.height <= 16_000_000)
    first, last = None, -1
    pending = None
    size = stream.width, stream.height
    for k, frame in enumerate(file.decode(stream)):
        require(k < 2_000_000 and frame.pts is not None and frame.width*frame.height <= 16_000_000)
        require((frame.width, frame.height) == size, "Use a constant frame size")
        timestamp = frame.pts * frame.time_base
        if first is None:
            first = timestamp
        ms = int((timestamp-first)*1000)
        require(ms > last, "Need increasing timestamps at least one millisecond apart")
        last = ms
        if pending is not None:
            yield start, ms, k-1, pending
        start, pending = ms, frame
    if pending is not None:
        duration = float(frame.duration * frame.time_base) if frame.duration else 1/float(stream.average_rate or 30)
        yield start, start+max(1, round(duration*1000)), k, pending


def video(file, hz):
    net = model("vision_model_quantized")
    mean = np.array([.48145466, .4578275, .40821073], np.float32)
    sd = np.array([.26862954, .26130258, .27577711], np.float32)
    next_ms = 0
    for ms, end, k, frame in timeline(file):
        if ms < next_ms:
            continue
        next_ms = (ms*hz//1000+1)*1000/hz
        w, h = max(224, round(224*frame.width/frame.height)), max(224, round(224*frame.height/frame.width))
        require(max(w, h) <= 2240)
        rgb = frame.reformat(width=w, height=h, format="rgb24", interpolation="BICUBIC").to_ndarray()
        x, y = (w-224)//2, (h-224)//2
        crop = rgb[y:y+224, x:x+224]
        pixels = ((crop.astype(np.float32)/255-mean)/sd).transpose(2, 0, 1)[None]
        vector = net.run(None, {"pixel_values": pixels})[0][0]
        yield ms, end, k, norm(vector)


def layout(sound):
    return np.dtype([("start", "<i8"), ("end", "<i8"), ("frame", "<i8"), ("values", "<f4", 521 if sound else 512)])


def build(args, folder):
    import av
    src, fmt, sha = snapshot(args.file, folder)
    sound = args.kind == "audio"
    tmp = folder/"index"
    dtype = layout(sound)
    count = 0
    with av.open(str(src), format=fmt, options={"protocol_whitelist":"file", "threads":"2"}) as file, tmp.open("xb") as out:
        digest = hashlib.sha256(bytes([sound])+sha)
        out.seek(HEADER.size)
        for start, end, k, values in (audio if sound else video)(file, args.hz):
            require(count < LIMIT and 0 <= start < end <= 86_400_000 and np.isfinite(values).all())
            row = np.array((start, end, k, values), dtype=dtype).tobytes()
            out.write(row)
            digest.update(row)
            count += 1
        out.seek(0)
        out.write(HEADER.pack(b"LSSAV002", sound, sha, digest.digest()))
    require(count, "No samples in the selected stream")
    tmp.chmod(0o600)
    os.link(tmp, args.index)
    return dict(kind=args.kind, windows=count, sha256=sha.hex(), last_start_ms=start)


def load(path):
    with reader(path, 210_800_000+HEADER.size, True) as f:
        magic, sound, sha, expected = HEADER.unpack(f.read(HEADER.size))
        require(magic == b"LSSAV002" and sound in (0, 1))
        dtype = layout(sound)
        rows = np.frombuffer(f.read(LIMIT*dtype.itemsize+1), dtype)
    digest = hashlib.sha256(bytes([sound])+sha)
    digest.update(rows)
    require(digest.digest() == expected)
    a, b = rows["start"], rows["end"]
    require(0 < len(rows) <= LIMIT and a[0] == 0 and np.all(a[1:] > a[:-1]))
    require(np.all(b > a) and b.max() <= 86_400_000 and np.all(rows["frame"] >= 0))
    require(np.isfinite(rows["values"]).all() and np.abs(rows["values"]).max() <= 1.001)
    if sound:
        require(rows["values"].min() >= 0 and rows["values"].max() <= 1)
    return sound, sha, rows


SOUNDS = [
    (r"cough(?:ed|s|ing)?", [42]), (r"sneez\w*", [44]), (r"knock\w*", [353]),
    (r"(?:break\w*|broken|shatter\w*) (?:a |the )?glass|glass (?:break\w*|shatter\w*)", [437,435]),
    (r"dog\w*|bark\w*", [69,70]), (r"fall\w*|fell|thud\w*|thump\w*|impact\w*|hit\w*|whack\w*", [454,460,462,463]),
    (r"crying|yell\w*|scream\w*|groan\w*|moan\w*", [9,11,21,22,33])]


def scores(v, query, sound):
    if query in ("unusual", "odd", "anomaly", "anomalies"):
        distance = 1-norm(v)@norm(v.mean(axis=0))
        distance[np.linalg.norm(v, axis=1) < .001] = 0
        median = float(np.median(distance))
        mad = float(np.median(np.abs(distance-median)))
        cutoff = max(median+.035, min(median+2*mad, float(np.quantile(distance, .98))))
        return distance, cutoff, "Distance from average content"
    if not sound:
        from tokenizers import Tokenizer
        ids = Tokenizer.from_buffer(asset("tokenizer.json")).encode(query).ids
        require(len(ids) <= 77, "Use a shorter scene description")
        text = model("text_model_quantized").run(None, {"input_ids": np.asarray([ids], np.int64)})[0][0]
        return v@norm(text), .18, "Sampled frame similarity"
    names = [r["display_name"] for r in csv.DictReader(io.StringIO(asset("yamnet_class_map.csv").decode()))]
    ids = [i for i, label in enumerate(names) if label.lower() == query]
    if not ids:
        ids = next((group for pat, group in SOUNDS if re.search(r"\b(?:"+pat+r")\b", query)), [])
    require(ids, "Use a sound label or unusual. Search a transcript for words.")
    values, cutoff = v[:, ids].max(axis=1), .20
    if ids in ([42], [44]):
        # Reduce confusion between coughs and sneezes using neighboring windows.
        kernel = np.ones(min(5, len(v)), dtype=np.float32)
        mass = np.convolve(values, kernel, mode="same")
        rival = np.convolve(v[:, 44 if ids == [42] else 42], kernel, mode="same")
        values, cutoff = values*mass/(mass+rival+1e-6), .55
    return values, cutoff, [names[i] for i in ids]


def find(args, sound, sha, rows):
    query = args.query.lower().strip()
    require(0 < len(query) <= 512 and 1 <= args.limit <= 50 and 0 <= args.gap <= 60000)
    values, cutoff, method = scores(rows["values"], query, sound)
    require(np.isfinite(values).all())
    hits = []
    for i in np.argsort(-values, kind="stable"):
        if values[i] < cutoff:
            break
        ms = int(rows["start"][i])
        if any(abs(ms-hit["start_ms"]) < args.gap for hit in hits):
            continue
        hit = dict(start_ms=ms, end_ms=int(rows["end"][i]), score=round(float(values[i]), 5))
        if not sound:
            hit["frame_zero_based"] = int(rows["frame"][i])
        hits.append(hit)
        if len(hits) >= args.limit:
            break
    result = dict(sha256=sha.hex(), kind="audio" if sound else "video", method=method, hits=hits,
                  cutoff=round(cutoff, 5), safety_notice=NOTICE)
    if re.search(r"\b(fall\w*|fell|hurt|ow|breaks? off|drop\w*|strik\w*|struck|hit\w*|beat\w*|detach\w*|separat\w*)\b", query):
        result.update(hits=[], related_windows=hits, limitation="No action verification. Review related samples manually.")
    return result


def clip_video(src, fmt, tmp, a, b):
    import av
    clock = Fraction(1, 1000)
    durations = {}
    with av.open(str(src), format=fmt, options={"protocol_whitelist":"file"}) as file, av.open(str(tmp), "w") as out:
        stream = out.add_stream("libx264", options={"bf":"0", "crf":"17", "preset":"veryfast"})
        stream.codec_context.time_base = stream.time_base = clock
        stream.thread_count = 2
        stream.pix_fmt = "yuv420p"

        def emit(frame):
            for packet in stream.encode(frame):
                packet.duration = durations[packet.pts]
                out.mux(packet)

        for start, end, _, frame in timeline(file):
            if end <= a:
                continue
            if start >= b:
                break
            h, w = frame.height, frame.width
            if not durations:
                stream.width, stream.height = w+w%2, h+h%2
            if w%2 or h%2:
                pixels = np.zeros((h+h%2, w+w%2, 3), np.uint8)
                pixels[:h,:w] = frame.to_ndarray(format="rgb24")
                frame = av.VideoFrame.from_ndarray(pixels, format="rgb24")
            # Keep the frame already visible at a, including its remaining display time.
            frame.pts = max(start, a)-a
            frame.time_base = clock
            durations[frame.pts] = min(end, b)-max(start, a)
            emit(frame)
            if end >= b:
                break
        require(sum(durations.values()) == b-a)
        emit(None)
    with av.open(str(tmp)) as check:
        actual = [(round(f.time*1000), round(f.duration*f.time_base*1000)) for f in check.decode(video=0)]
        require(actual == list(durations.items()), "Video display times changed during export")


def extract(args, folder, sound, sha, rows):
    src, fmt, actual = snapshot(args.file, folder)
    require(sha == actual, "Source differs from the indexed file")
    a, b = args.start, args.end
    require(0 <= a < b <= rows["end"][-1] and b-a <= 120000, "Select at most two indexed minutes")
    suffix = ".wav" if sound else ".mp4"
    require(args.out.suffix.lower() == suffix, "Use WAV for sound or MP4 for silent video")
    tmp = folder/("clip"+suffix)
    if sound:
        import av
        cut = f"asettb=1/sr,asetpts=N,atrim=start={a/1000}:end={b/1000},asetpts=PTS-STARTPTS"
        subprocess.run(["ffmpeg","-v","error","-nostdin","-n","-threads","2","-protocol_whitelist","file",
                        "-f",fmt,"-i",str(src),"-map_metadata","-1","-map_chapters","-1",
                        "-map","0:a:0","-af",cut,"-c:a","pcm_s16le",str(tmp)],
                       timeout=300, check=True, stderr=subprocess.DEVNULL)
        with av.open(str(tmp)) as file:
            samples = sum(f.samples for f in file.decode(audio=0))
            rate = file.streams.audio[0].rate
            require(samples and abs(samples-(b-a)*rate/1000) <= 1+rate/1000)
    else:
        clip_video(src, fmt, tmp, a, b)
    tmp.chmod(0o600)
    with tmp.open("rb") as f:
        digest = hashlib.file_digest(f, "sha256").hexdigest()
    os.link(tmp, args.out)
    return dict(source_sha256=sha.hex(), clip_sha256=digest, start_ms=a, end_ms=b, sound=bool(sound))


class Parser(argparse.ArgumentParser):
    def error(self, message):
        raise InputError("Invalid arguments. See events --help")


def main():
    global np
    p = Parser(description=__doc__, prog="events")
    sub = p.add_subparsers(dest="action", required=True)
    sub.add_parser("models", help="Show pinned model URLs and checksums. Never downloads files.")
    index = sub.add_parser("index", help="Analyze local sound or video once")
    index.add_argument("kind", choices=["audio","video"])
    index.add_argument("file", type=Path)
    index.add_argument("index", type=Path)
    index.add_argument("--hz", type=int, choices=(1,2,4,5,10), default=2)
    search = sub.add_parser("find", help="Query an index by sound label, scene or unusual")
    search.add_argument("index", type=Path)
    search.add_argument("query")
    search.add_argument("--limit", type=int, default=5)
    search.add_argument("--gap", type=int, default=2500)
    clip = sub.add_parser("extract", help="Export a verified source interval in milliseconds")
    clip.add_argument("index", type=Path)
    clip.add_argument("file", type=Path)
    clip.add_argument("start", type=int)
    clip.add_argument("end", type=int)
    clip.add_argument("out", type=Path)
    args = p.parse_args()
    if args.action == "models":
        return {name: dict(url="https://huggingface.co/"+prefix+name, sha256=sha)
                for name, (prefix, sha) in ASSETS.items()}
    require(os.name == "posix", "Use a Unix host")
    import numpy as np
    if args.action == "find":
        return find(args, *load(args.index))
    dst = args.index if args.action == "index" else args.out
    require(not os.path.lexists(dst), "Use a new output path")
    with tempfile.TemporaryDirectory(dir=dst.absolute().parent) as folder:
        if args.action == "index":
            return build(args, Path(folder))
        return extract(args, Path(folder), *load(args.index))


if __name__ == "__main__":
    try:
        if hasattr(signal, "alarm"):
            def expired(*_):
                raise InputError("Processing time limit exceeded")
            signal.signal(signal.SIGALRM, expired)
            signal.alarm(1800)
        print(json.dumps(main(), allow_nan=False))
    except Exception as error:
        message = "Check input, optional dependencies, model checksums and output directory"
        if isinstance(error, InputError):
            message = str(error)
        print(json.dumps({"error": message}))
        sys.exit(2)
