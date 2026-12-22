# Find small moving features in a local MP4

Use a continuous shot and inspect the returned regions in the original frames.
Camera movement and compression can produce tracks. A track alone cannot
identify an object, establish intent or confirm contact. Slow, brief or
low-contrast motion can go undetected.

The optional script needs Python 3.11+, `numpy`, `opencv-python-headless` and
`ffmpeg` on PATH with `-stats_mux_pre` support. From the repository root, run

```sh
python3 -I crates/lss-cli/src/local/motion.py shot.mp4 42000 73000
python3 -I scripts/test_motion.py
```

The arguments are a trusted, stable local file and integer start and end
milliseconds. The start is inclusive and the end exclusive. Frame zero is
the first decoded frame of the first video stream excluding cover art.
Times use its presentation clock, relative to that frame, rounded to the
nearest microsecond. The decoder reads from the beginning to retain source
frame numbers even at variable frame rates.

The script prints one JSON object. `sha256` covers the entire source.
`decoded` counts frames inside the interval. Each track gives its first
and last observation times, count and a path of source frames, times and
`box_1000` regions. Each box lists left, top, right and bottom edges on
a 0 to 1000 scale per axis, measured from the top left before display rotation.
The ten longest tracks retain up to 64 evenly sampled observations each,
including both ends. `truncated` flags omitted tracks or path samples.
Output fits in 64 KiB. Errors return JSON and exit status 2.

Choose 5 or more frames within the first 22,000 frames and at most 180 seconds.
The script rejects links, files over 2 GiB and frames over 8,847,360 pixels.
Decoding and tracking share a 90 second limit and a 120,000 observation limit.
At up to 800 pixels on the long edge, the detector compares each frame to
two frames earlier and later, allowing 200 ms of context at either boundary.
It skips cluttered frames, considers up to 80 regions per frame and requires
at least nine observations spanning 17 pixels of displacement.

## Reproduce the matched test

The [launch recording](https://svs.gsfc.nasa.gov/31385) had SHA-256
`15879a4f907387f7d649c39ba48fc8fba8d01df741fd075a24331b381ff47aeb`.
The example interval above contained 930 frames and returned four candidates.
For the control, resize frames 1440 through 1799 to 768 by 432 with area
interpolation and encode at 30 fps using `mp4v`. Encode a second copy with
an antialiased rectangle on frames 223 through 254 of that excerpt.
At offset `j` from frame 223, rotate corners `(±3, ±2)` clockwise in image
coordinates by `19*j` degrees about the center `(411+3*j, 155+round(1.5*j+0.08*j*j))`.
Round vertices to pixels and fill with BGR `(18,23,35)`.
Over `[0,12000)` ms the control had no tracks. The second copy recovered
all 32 centers within four pixels using boxes no larger than 12 by 12 pixels.
The offline test uses synthetic footage and needs no downloads.
