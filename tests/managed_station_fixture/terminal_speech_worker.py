#!/usr/bin/python3
"""Render terminal review speech as synthetic PCM over the Sherpa pipe."""

import json
import math
import struct
import sys
from pathlib import Path

BUSY_PERIOD = tuple(0.25 * math.sin(math.tau * index / 8) for index in range(8))

for line in sys.stdin:
    job = json.loads(line)
    model = Path(job["model"])
    if model.name != "progress-80.onnx":
        sys.stdout.buffer.write(struct.pack("<I", 0))
        sys.stdout.buffer.flush()
        continue
    assert model.read_bytes() == b"synthetic voice\n"
    busy = job["text"] == "The line is busy."
    if not job["idle"]:
        with model.with_suffix(".requests").open("a", encoding="ascii") as requests:
            requests.write("busy\n" if busy else "other\n")
    samples = BUSY_PERIOD * 800 if busy else (0.0,)
    sys.stdout.buffer.write(struct.pack("<I", 8000))
    for start in range(0, len(samples), 1024):
        block = samples[start : start + 1024]
        sys.stdout.buffer.write(struct.pack(f"<I{len(block)}f", len(block), *block))
    sys.stdout.buffer.write(struct.pack("<I", 0))
    sys.stdout.buffer.flush()
