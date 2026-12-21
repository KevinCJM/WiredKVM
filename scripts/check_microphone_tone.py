#!/usr/bin/env python3
"""Check a lossless recording of the diagnostic firmware's 1 kHz test tone."""
import argparse
from array import array
import json
import math
import sys
import wave


def measure(path):
    rate = 48000
    block = 48  # One USB audio interval and one test-tone cycle.
    cosine = [math.cos(2 * math.pi * i / block) for i in range(block)]
    sine = [math.sin(2 * math.pi * i / block) for i in range(block)]
    missing = weak = crossings = 0
    previous = None
    # A fixed trim leaves QuickTime time to start recording without hiding an
    # arbitrarily long silence or interruption in the body of the recording.
    with wave.open(str(path), "rb") as src:
        if (src.getnchannels(), src.getsampwidth(), src.getframerate(), src.getcomptype()) != (1, 2, rate, "NONE"):
            raise ValueError("expected 48 kHz mono 16-bit PCM WAV")
        if src.getnframes() < 3 * rate:
            raise ValueError("record at least 3 seconds of tone")
        src.setpos(rate // 2)
        blocks = (src.getnframes() - rate) // block
        for _ in range(blocks):
            samples = array("h")
            samples.frombytes(src.readframes(block))
            if len(samples) != block:
                raise ValueError("truncated recording")
            if sys.byteorder != "little":
                samples.byteswap()
            for sample in samples:
                if previous is not None and previous <= 0 < sample:
                    crossings += 1
                previous = sample
            power = sum(s * s for s in samples)
            if power < block * 32 ** 2:
                missing += 1
                continue
            re = sum(s * c for s, c in zip(samples, cosine))
            im = sum(s * c for s, c in zip(samples, sine))
            # The firmware may use a lookup table. Accept harmonic distortion
            # while still rejecting silence, DC, speech and most other tones.
            if 2 * (re * re + im * im) / (block * power) < 0.75:
                weak += 1
    frequency = crossings * 1000 / blocks
    return {"checked_ms": blocks, "silent_ms": missing, "off_tone_ms": weak,
            "frequency_hz": round(frequency, 2),
            "passed": missing == 0 and weak == 0 and 995 <= frequency <= 1005}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("wav")
    result = measure(parser.parse_args().wav)
    print(json.dumps(result))
    raise SystemExit(0 if result["passed"] else 1)
