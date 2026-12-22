# Find scenes and sounds in a local recording

Use Unix and Python 3.11+ with NumPy, PyAV, ONNX Runtime and tokenizers. Clip export uses FFmpeg for audio and PyAV with libx264 for video. No model download runs automatically. Run the first command below, choose the files you need, and save them with their listed names in a private directory. The tool verifies the listed SHA-256 values before inference.

```bash
events() { python3 -I crates/lss-cli/src/local/events.py "$@"; }
events models
export LSS_MODEL_DIR="$HOME/sound-and-scene-models"
events index audio talk.wav sounds.idx
events find sounds.idx 'somebody coughing' --gap 4500
events extract sounds.idx talk.wav 12000 15000 excerpt.wav
events index video launch.mp4 scenes.idx --hz 2
events find scenes.idx 'close up of rocket engine nozzles firing'
events find scenes.idx unusual
events extract scenes.idx launch.mp4 11000 16500 engines.mp4
python3 -I scripts/test_events.py
```

Audio uses the [YAMNet conversion](https://huggingface.co/mydubber-org/yamnet-onnx) and its class map. Search by exact AudioSet label or a short English phrase for coughs, sneezes, impacts, knocks, breaking glass, barks or cries. A 480 ms step locates overlapping samples. Use a timed transcript for spoken words.

Video uses the [CLIP conversion](https://huggingface.co/Xenova/clip-vit-base-patch32) with both quantized encoders and tokenizer.json. Short scene descriptions match center crops at 1, 2, 4, 5 or 10 frames per second. Peripheral or brief events can be missed. Unusual ranks samples by distance from the average. Treat every result as a lead. A similarity score cannot confirm a fall, injury, detached object or other action. Recognized action requests put possible leads under related_windows.

Use trusted local media and private directories. A file up to 1 GiB is copied temporarily beside each new index or clip. The first stream of the selected type is used. Limits include 100,000 windows, two million decoded frames, 16 megapixels per frame and a 30-minute processing budget. Reuse indexes offline. Choose fresh output names. Validate the original before citing any result.

Times use milliseconds from the first decoded audio sample or video frame. Frame numbers start at zero. The gap separates candidate starts in milliseconds. Export checks the source digest and accepts intervals of up to two minutes within the indexed range. It creates a PCM WAV or silent MP4, with a separate output digest.

Video export retains the frame visible when the interval starts. It verifies each decoded timestamp and duration before publishing. Millisecond boundaries round down. Export pads an odd width or height with one black column or row. Use a constant frame size and increasing timestamps. Index checksums detect corruption. Keep the source and index in trusted storage.
