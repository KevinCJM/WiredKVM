#!/usr/bin/env python3
"""Build the Book-only microphone utility in a fresh directory. Never launches it."""
import argparse
import hashlib
import json
from pathlib import Path
import platform
import plistlib
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "host/microphone"
BUNDLE = "com.wiredkvm.microphone"


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--identity", default="-", help="codesign identity (default local ad-hoc)")
    args = p.parse_args()
    out = args.output.resolve()
    if not out.is_relative_to(ROOT / "build") or out == ROOT / "build":
        p.error("output must be a new directory within project/build")
    out.mkdir(parents=True, exist_ok=False)
    app = out / "WiredKVM 麦克风.app"
    contents = app / "Contents"
    exe = contents / "MacOS/WiredKVMMicrophone"
    exe.parent.mkdir(parents=True)
    target = platform.machine() + "-apple-macosx13.0"
    swift = [SOURCE / n for n in ("AudioSession.swift", "App.swift")]
    c = [SOURCE / n for n in ("AudioFIFO.c", "AudioInput.c", "MicrophoneUSB.c")]
    sources = [*swift, *c, SOURCE / "Microphone.h", Path(__file__).resolve()]
    digests = {str(f.relative_to(ROOT)): sha(f) for f in sources}
    with tempfile.TemporaryDirectory(prefix=".microphone-build-", dir=out) as scratch:
        temp = Path(scratch)
        objs = []
        for path in c:
            obj = temp / (path.stem + ".o")
            subprocess.run(["/usr/bin/clang", "-std=gnu11", "-O2", "-Wall", "-Wextra", "-Werror",
                            "-target", target, "-c", path, "-o", obj], check=True)
            objs.append(obj)
        subprocess.run(["/usr/bin/swiftc", "-O", "-parse-as-library", "-target", target,
                        "-module-cache-path", temp / "modules", "-import-objc-header", SOURCE / "Microphone.h",
                        "-framework", "CoreAudio", "-framework", "AudioUnit", "-framework", "IOKit",
                        "-framework", "AVFoundation", "-framework", "AppKit",
                        *swift, *objs, "-o", exe], check=True)
    info = dict(CFBundleIdentifier=BUNDLE, CFBundleExecutable=exe.name, CFBundlePackageType="APPL",
                CFBundleName=app.stem, CFBundleDisplayName=app.stem, CFBundleVersion="2",
                CFBundleShortVersionString="1.1", LSUIElement=True, LSMultipleInstancesProhibited=True, LSMinimumSystemVersion="13.0",
                WKMicrophonePulse=True,
                NSMicrophoneUsageDescription="mini 使用 USB 麦克风时传送本机麦克风的声音。默认输入被虚拟设备占用或不可用时，可自动使用内置麦克风。")
    (contents / "Info.plist").write_bytes(plistlib.dumps(info))
    entitlements = out / "microphone.entitlements"
    entitlements.write_bytes(plistlib.dumps({"com.apple.security.device.audio-input": True}))
    subprocess.run(["/usr/bin/codesign", "--force", "--options", "runtime", "--sign", args.identity,
                    "--entitlements", entitlements, app], check=True)
    subprocess.run(["/usr/bin/codesign", "--verify", "--strict", "--deep", app], check=True)
    if digests != {str(f.relative_to(ROOT)): sha(f) for f in sources}:
        raise RuntimeError("microphone sources changed while building")
    record = dict(app=str(app), binary=str(exe), sha256=sha(exe), bundleIdentifier=BUNDLE,
                  sources=digests, launched=False)
    (out / "manifest.json").write_text(json.dumps(record, ensure_ascii=False, indent=2) + "\n")
    print(app)


if __name__ == "__main__":
    main()
