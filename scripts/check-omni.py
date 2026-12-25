"""Loopback contract test with synthetic media. No model accuracy claims."""
import base64
from http.server import BaseHTTPRequestHandler, HTTPServer
import io
import json
import os
from pathlib import Path
import runpy
import socket
import subprocess
import tempfile
from threading import Thread
import wave

fixtures = runpy.run_path("scripts/check-frames.py")
search, ff = fixtures["search"], fixtures["ff"]
calls, visits, patches = [], [], []


class Fixture(BaseHTTPRequestHandler):
    mode = "normal"
    swap = None

    def reply(self, obj):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(json.dumps(obj).encode())

    def do_GET(self):
        visits.append(self.path)
        assert self.path == "/v1/models"
        if self.swap:
            path, other = self.swap
            path.rename(path.with_suffix(".old"))
            path.symlink_to(other)
        if self.mode == "redirect":
            self.send_response(307)
            self.send_header("Location", "/forbidden")
            self.end_headers()
            return
        outputs = ["text"] if self.mode == "wrong" else ["decisions"]
        inputs = [self.mode] if self.mode in ("image", "audio") else ["image", "audio"]
        model = self.mode if self.mode.startswith("d1-") else "LiquidAI/d1-Omni-2B-GGUF:Q8_0"
        info = dict(id=model, architecture=dict(input_modalities=inputs, output_modalities=outputs))
        self.reply(dict(data=[info] * {"empty": 0, "multiple": 2}.get(self.mode, 1)))

    def do_POST(self):
        visits.append(self.path)
        assert self.path == "/v1/systemone" and "Authorization" not in self.headers
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert req["state"] is None and req["questions"]["match"]["type"] == "noul"
        audio = "files" in req
        uri, = req["files" if audio else "images"]
        kind, data = uri.split(",")
        raw = base64.b64decode(data, validate=True)
        if audio:
            assert kind == "data:audio/wav;base64"
            with wave.open(io.BytesIO(raw)) as reader:
                assert reader.getframerate() == 16000 and 4000 <= reader.getnframes() <= 32000
        else:
            assert kind == "data:image/jpeg;base64" and raw.startswith(b"\xff\xd8")
        calls.append(audio)
        if self.mode == "patch":
            # Score the received pixels independently of frame number or request order.
            pixels = subprocess.check_output(
                ["ffmpeg", "-v", "error", "-threads", "1", "-f", "mjpeg", "-i", "pipe:0",
                 "-vf", "scale=16:16,format=gray", "-f", "rawvideo", "-"], input=raw)
            assert len(pixels) == 256
            bright = sum(p > 128 for p in pixels)
            patches.append(bright)
            if len(patches) % 8 == 2:
                self.reply(dict(answers={}))
            else:
                self.reply(dict(answers=dict(match=dict(type="noul", noul=.98 if 0 < bright < 100 else .1))))
            return
        if self.mode == "partial" and audio:
            self.send_error(503)
            return
        score = {"flip": .77 if audio else .94,
                 "negative": .2, "bad": 1.3, "badtype": .92}.get(self.mode, .91 if audio else .78)
        kind = "other" if self.mode == "badtype" else "noul"
        self.reply(dict(answers=dict(match=dict(type=kind, noul=score))))


def test_models(photo, audio):
    for Fixture.mode in ("empty", "multiple", "d1-Omni-2B-distilled", "d1-Omni-2B:unknown"):
        calls.clear()
        assert search("surf", [photo], "d1")["items"][0]["path"] == str(photo) and not calls
    for Fixture.mode in ("image", "audio"):
        calls.clear()
        result = search("waves", [photo, audio], "d1")
        assert calls == [Fixture.mode == "audio"] * 2 and "1 unsupported" in result["warnings"][0]


def test_partial(video, audio):
    Fixture.mode = "partial"
    cue = audio.with_name(audio.name + ".vtt")
    cue.write_text("WEBVTT\n\n00:00.100 --> 00:00.300\nwaves")
    result = search("waves", [video, audio], "d1", limit=2)
    assert [x["source"] for x in result["items"]] == [str(video), str(cue)], result
    assert "1 of 2" in result["warnings"][0] and "1 failed" in result["warnings"][0]


def test_short_video(d):
    Fixture.mode = "d1-Omni-2B-Q8_0.gguf"
    for n in (1, 2, 3):
        video = d / f"short{n}.mkv"
        ff("-f", "lavfi", "-i", "color=black:s=64x64:r=5:d=1", "-vf",
           r"negate=enable=eq(n\,1)", "-frames:v", str(n), "-c:v", "ffv1", video)
        calls.clear()
        items = search("waves", [video], "d1")["items"]
        assert len(items) < n and len(calls) == 2 * len(items), (n, items, calls)
        if n > 1:
            assert items[0]["frame"] == 0


def test_limits(photo, alias, video):
    single = search("surf", [photo], "d1", limit=1)["items"]
    assert single[0]["d1_probability"] > .7
    repeated = search("surf", [photo, alias], "d1", limit=1)
    assert repeated["items"] == single and "1 duplicate" in repeated["warnings"][0], repeated
    videos = [video.with_name(f"copy{i}.mkv") for i in range(5)]
    for path in videos:
        path.write_bytes(video.read_bytes())
    for n in (4, 5):
        calls.clear()
        result = search("waves", videos[:n], "d1")
        assert len(calls) == 16 and len(result["items"]) == 8
        assert f"{2*n-8} skipped samples" in result["warnings"][0]


def test_source(d):
    Fixture.mode = "normal"
    shifted = d / "shifted.mkv"
    ff("-f", "lavfi", "-i", "color=blue:s=64x64:r=10:d=1", "-vf", "setpts=PTS+10/TB",
       "-fps_mode", "passthrough", "-c:v", "ffv1", shifted)
    for start in (0, 4):
        result = search("blue", [shifted], "d1", start_frame=start)
        assert result["items"] and all(
            h["pts_us"] == 10000000 + h["frame"] * 100000 for h in result["items"]
        ), result


def test_replace(d):
    if os.name != "posix":
        return
    Fixture.mode = "normal"
    video = d / "checked.mkv"
    ff("-f", "lavfi", "-i", "color=black:s=64x64:r=10:d=1", "-c:v", "ffv1", video)
    Fixture.swap = video, d / "shifted.mkv"
    count = len(calls)
    try:
        run = subprocess.run([fixtures["BIN"], "--json", "media", "find", "--d1",
                              "--start-frame", "0", "blue", video], capture_output=True, timeout=20)
        assert video.is_symlink() and run.returncode and len(calls) == count, run.stdout[:350]
    finally:
        Fixture.swap = None


def test_window(d):
    Fixture.mode = "patch"
    video = d / "patch.mkv"
    ff("-f", "lavfi", "-i", "color=black:s=64x64:r=10:d=251", "-vf",
       r"drawbox=c=white:t=fill:enable=eq(n\,1)+eq(n\,2509),"
       r"drawbox=x=24:y=24:w=12:h=12:c=white:t=fill:enable=eq(n\,2331),setpts=PTS+5*gte(N\,2200)",
       "-fps_mode", "passthrough", "-c:v", "ffv1", video)
    video.with_name("patch.mkv.vtt").write_text("WEBVTT\n\n00:00.000 --> 00:00.500\npatch")
    prior = len(visits)
    search("patch", [video, video], "d1", start_frame=0, reject="exactly one video")
    search("patch", [video], "d1", start_frame=2147483648, reject="2147483647")
    assert len(visits) == prior
    for offset, next_frame in [(0, 1800), (1, 1801), (709, 2509), (710, None), (1800, None)]:
        patches.clear()
        result = search("patch", [video], "d1", start_frame=offset)
        window = result["video_window"]
        chosen = window["selected_frames"]
        assert window["start_frame"] == offset and window["next_frame"] == next_frame
        assert window["inspected_frames"] == min(1800, 2510-offset)
        assert len(patches) == 16 and len(set(chosen)) == 8 and 1 not in chosen
        assert window["scored_frames"] == chosen[:1]+chosen[2:]
        assert all(offset <= f < min(2510, offset+1800) for f in chosen)
        assert any("could not be scored" in w for w in result["warnings"])
        if offset <= 709:
            assert max(patches) < 100, patches
        if offset < 709:
            assert result["items"] == [], result
        else:
            hit, = result["items"]
            assert (hit["frame"], hit["pts_us"]) == (2331, 233600000), result
    Fixture.mode = "wrong"
    search("patch", [video], "d1", start_frame=0, reject="unavailable")
    Fixture.mode = "normal"
    search("patch", [video], "d1", start_frame=2510, reject="No eligible")
    search("patch", [d / "short1.mkv"], "d1", start_frame=0, reject="No eligible")


def check(d, server):
    photo, video, audio = [d / name for name in ["surf.jpg", "b.mkv", "c.wav"]]
    for src, path in [("color=red:s=64x64:d=0.04", photo), ("color=blue:s=80x80:r=5:d=3", video),
                      ("sine=duration=1", audio)]:
        ff("-f", "lavfi", "-i", src, path)
    os.environ["LSS_LIQUID_URL"] = f"http://127.0.0.1:{server.server_port}"
    for mode in ["normal", "flip", "bad", "badtype", "negative", "redirect", "wrong"]:
        Fixture.mode = mode
        calls.clear()
        items = search("waves", [photo, video, audio], "d1")["items"]
        if mode in ["normal", "flip"]:
            assert items[0]["kind"] == ("audio" if mode == "normal" else "image"), items
            assert any(x.get("frame") == 0 and x["pts_us"] == 0 for x in items)
            assert any(x.get("frame") == 10 and x["pts_us"] == 2000000 for x in items)
            assert any(x.get("end_ms") == 500 and x["start_ms"] == 0 for x in items)
            assert 0 < len(calls) <= 16
        else:
            assert not items
            if mode in ["redirect", "wrong"]:
                assert not calls
                assert search("surf", [photo], "d1")["items"][0]["path"] == str(photo)
    Fixture.mode = "normal"
    alias = d / "alias.jpg"
    os.link(photo, alias)
    test_limits(photo, alias, video)
    assert len(search("waves", [photo, alias], "d1")["items"]) == 1
    wrong = d / "alias.wav"
    os.link(photo, wrong)
    assert len(search("waves", [wrong, photo], "d1")["items"]) == 1
    extra = [d / f"{n}.jpg" for n in range(9)]
    for p in extra:
        p.write_bytes(photo.read_bytes())
    calls.clear()
    capped = search("waves", extra, "d1")
    assert len(capped["items"]) == 8 and len(calls) == 16 and "1 outside budget" in capped["warnings"][0]
    test_models(photo, audio)
    test_short_video(d)
    test_partial(video, audio)
    test_source(d)
    test_replace(d)
    test_window(d)
    assert set(visits) == {"/v1/models", "/v1/systemone"}
    os.environ["LSS_LIQUID_URL"] += "/not-an-origin"
    visits.clear()
    assert search("surf", [photo], "d1")["items"][0]["path"] == str(photo) and not visits
    with socket.socket() as unavailable:
        unavailable.bind(("127.0.0.1", 0))
        os.environ["LSS_LIQUID_URL"] = f"http://127.0.0.1:{unavailable.getsockname()[1]}"
        assert "text only" in search("surf", [photo], "d1")["warnings"][0]
    print("Loopback double passed CLI and MCP ranking, timing, rejection and fallback.")


with tempfile.TemporaryDirectory() as tmp, HTTPServer(("127.0.0.1", 0), Fixture) as srv:
    Thread(target=srv.serve_forever, daemon=True).start()
    check(Path(tmp), srv)
