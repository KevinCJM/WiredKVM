#!/usr/bin/env python3
"""Generate meeting-audio markers and measure them on a shared recording timeline."""
import argparse
from array import array
import json
import math
import sys
import wave


RATE = 48000
MARKERS = 24
DURATION = 25
BLOCK = RATE // 1000
TONE = [math.sin(2 * math.pi * i / BLOCK) for i in range(BLOCK)]
QUADRATURE = [math.cos(2 * math.pi * i / BLOCK) for i in range(BLOCK)]


def make_reference(path):
    pulse = array("h", (round(sample * 5000) for sample in TONE * 18))
    if sys.byteorder != "little":
        pulse.byteswap()
    with open(path, "xb") as file, wave.open(file, "wb") as out:
        out.setparams((1, 2, RATE, 0, "NONE", ""))
        out.writeframes(bytes(RATE * 2))
        for _ in range(MARKERS):
            out.writeframes(pulse.tobytes())
            out.writeframes(bytes((RATE - len(pulse)) * 2))


def analyze(path):
    # The emitted marker starts on seconds 1..24. Both tracks must be
    # exported from exactly the same zero point, without DAW latency compensation.
    strengths = []
    with wave.open(str(path), "rb") as src:
        if (src.getframerate(), src.getsampwidth(), src.getnchannels(), src.getcomptype()) != (RATE, 2, 1, "NONE"):
            raise ValueError("expected 48 kHz mono 16-bit PCM")
        if src.getnframes() < DURATION * RATE:
            raise ValueError("export the entire 25-second timeline")
        for _ in range(DURATION * 1000):
            frame = array("h")
            frame.frombytes(src.readframes(BLOCK))
            if len(frame) != BLOCK:
                raise ValueError("truncated recording")
            if sys.byteorder != "little":
                frame.byteswap()
            re = sum(a*b for a, b in zip(frame, TONE))
            im = sum(a*b for a, b in zip(frame, QUADRATURE))
            strengths.append(2 * math.hypot(re, im) / BLOCK)
    delays = []
    for mark in range(1, MARKERS + 1):
        t = mark * 1000
        quiet = sorted(strengths[t-200:t-10])
        window = strengths[t:t+500]
        threshold = max(32.0, 5 * quiet[len(quiet)//2], 0.20 * max(window))
        runs = []
        start = None
        for i, value in enumerate([*window, 0]):
            if start is None and value >= threshold:
                start = i
            elif start is not None and value < threshold:
                if i-start >= 8:
                    runs.append((start, i-start))
                start = None
        if len(runs) != 1 or runs[0][1] > 80:
            raise ValueError(f"marker {mark} missing or ambiguous; check reference, noise and common start time")
        delays.append(runs[0][0])
    p95 = sorted(delays)[math.ceil(len(delays)*0.95)-1]
    return {"markers": MARKERS, "delays_ms": delays, "p95_ms": p95, "passed": p95 <= 100}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--generate", metavar="NEW_REFERENCE_WAV")
    action.add_argument("--analyze", metavar="ALIGNED_MIC_WAV")
    args = parser.parse_args()
    if args.generate:
        make_reference(args.generate)
    else:
        result = analyze(args.analyze)
        print(json.dumps(result))
        raise SystemExit(0 if result["passed"] else 1)
