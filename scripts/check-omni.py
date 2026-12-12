"""Loopback contract test with synthetic media. No model accuracy claims."""
import base64
from http.server import BaseHTTPRequestHandler, HTTPServer
import io
import json
import os
from pathlib import Path
import runpy
import tempfile
from threading import Thread
import wave

fixtures = runpy.run_path("scripts/check-frames.py")
search, ff = fixtures["search"], fixtures["ff"]
calls, visits = [], []


class Fixture(BaseHTTPRequestHandler):
    mode = "normal"

    def reply(self, obj):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(json.dumps(obj).encode())

    def do_GET(self):
        visits.append(self.path)
        assert self.path == "/v1/models"
        if self.mode == "redirect":
            self.send_response(307)
            self.send_header("Location", "/forbidden")
            self.end_headers()
            return
        outputs = ["text"] if self.mode == "wrong" else ["decisions"]
        self.reply(dict(data=[dict(id="LiquidAI/d1-Omni-2B-GGUF:Q8_0", architecture=dict(
            input_modalities=["image", "audio"], output_modalities=outputs))]))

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
        score = {"normal": .91 if audio else .78, "flip": .77 if audio else .94,
                 "negative": .2, "bad": 1.3, "badtype": .92}[self.mode]
        kind = "other" if self.mode == "badtype" else "noul"
        self.reply(dict(answers=dict(match=dict(type=kind, noul=score))))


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
    assert len(search("waves", [photo, alias], "d1")["items"]) == 1
    wrong = d / "alias.wav"
    os.link(photo, wrong)
    assert len(search("waves", [wrong, photo], "d1")["items"]) == 1
    extra = [d / f"{n}.jpg" for n in range(9)]
    for p in extra:
        p.write_bytes(photo.read_bytes())
    calls.clear()
    assert len(search("waves", extra, "d1")["items"]) == 8 and len(calls) == 16
    assert set(visits) == {"/v1/models", "/v1/systemone"}
    os.environ["LSS_LIQUID_URL"] += "/not-an-origin"
    visits.clear()
    assert search("surf", [photo], "d1")["items"][0]["path"] == str(photo) and not visits
    print("Loopback double passed CLI and MCP ranking, timing, rejection and fallback.")


with tempfile.TemporaryDirectory() as tmp, HTTPServer(("127.0.0.1", 0), Fixture) as srv:
    Thread(target=srv.serve_forever, daemon=True).start()
    check(Path(tmp), srv)
