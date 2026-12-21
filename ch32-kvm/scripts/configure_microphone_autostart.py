"""Upgrade only the Book microphone login item. Keep the previous signed pair."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
LABEL = "com.wiredkvm.microphone-login"
BASE = Path.home() / "Library/Application Support/WiredKVM/microphone-login"
PLIST = Path.home() / "Library/LaunchAgents" / (LABEL + ".plist")
DOMAIN = f"gui/{os.getuid()}"
JOB = f"{DOMAIN}/{LABEL}"
NAME = "wiredkvm-mic-connect"
COMMON = dict(Label=LABEL, LimitLoadToSessionType="Aqua", RunAtLoad=True)


def run(*args):
    subprocess.run(args, check=True)


def agent(binary, app, pin):
    return dict(COMMON, ProgramArguments=[str(binary), app, pin],
                KeepAlive={"SuccessfulExit": False}, ThrottleInterval=15)


def managed(current):
    args = current.get("ProgramArguments", [])
    if len(args) != 3 or current != agent(*args):
        raise ValueError("Unrecognized microphone watcher")
    binary = Path(args[0])
    if (binary.name != NAME or binary.parent.parent != BASE or binary.resolve() != binary
            or hashlib.sha256(binary.read_bytes()).hexdigest() != binary.parent.name):
        raise ValueError("Unexpected watcher path or hash")
    run("/usr/bin/codesign", "--verify", "--strict", binary)
    run(*args, "--check")
    return binary


def replace(data):
    with tempfile.NamedTemporaryFile(dir=PLIST.parent, delete=False) as staged:
        staged.write(data)
    os.replace(staged.name, PLIST)


def unload():
    # bootout can return before launchd releases the job label.
    run("/bin/launchctl", "bootout", JOB)
    for _ in range(100):
        status = subprocess.run(["/bin/launchctl", "print", JOB], capture_output=True, text=True)
        if status.returncode and "Could not find service" in status.stderr:
            return
        time.sleep(0.1)
    raise RuntimeError("Microphone login item did not unload")


def switch(old, new, watch):
    if PLIST.is_symlink() or PLIST.read_bytes() != old:
        raise ValueError("The login item changed during preparation")
    unload()
    started = False
    try:
        replace(new)
        run("/bin/launchctl", "bootstrap", DOMAIN, PLIST)
        started = True
        if watch:
            time.sleep(3)
            status = subprocess.check_output(["/bin/launchctl", "print", JOB], text=True)
            if "state = running" not in status or str(watch) not in status:
                raise RuntimeError("Microphone watcher did not stay running")
    except BaseException:
        if started:
            unload()
        replace(old)
        run("/bin/launchctl", "bootstrap", DOMAIN, PLIST)
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runtime", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--install", action="store_true")
    mode.add_argument("--rollback", action="store_true")
    args = parser.parse_args()
    config = json.loads(args.runtime.read_text())
    if "microphoneApp" in config:
        app = str((args.runtime.resolve().parent / config["microphoneApp"]).resolve(strict=True))
        pin = config["microphoneExecutableSHA256"]
    else:
        app = str(args.runtime.resolve().parent / "WiredKVM 麦克风.app")
        pin = config["sha256"]
        if config["bundleIdentifier"] != "com.wiredkvm.microphone" or config["app"] != app:
            raise ValueError("Unexpected microphone build")
    original = dict(COMMON, ProgramArguments=["/usr/bin/open", "-g", "-a", app])
    old = PLIST.read_bytes()
    current = plistlib.loads(old)
    backup = BASE / "original.plist"
    if args.rollback:
        watcher = managed(current)
        if current["ProgramArguments"][1:] != [app, pin]:
            raise ValueError("Unrecognized microphone login item or backup")
        previous = watcher.parent / (pin + ".previous.plist")
        if previous.is_file():
            backup = previous
        saved = backup.read_bytes()
        prior = plistlib.loads(saved)
        switch(old, saved, None if prior == original else managed(prior))
        return
    with tempfile.TemporaryDirectory() as tmp:
        binary = Path(tmp) / NAME
        run("/usr/bin/swiftc", "-O", "-module-cache-path", ROOT / "build/swift-cache",
            ROOT / "host/microphone/OnConnect.swift", "-o", binary)
        run("/usr/bin/codesign", "--force", "--sign", "-", binary)
        run("/usr/bin/codesign", "--verify", "--strict", binary)
        run(binary, "--self-test")
        run(binary, app, pin, "--check")
        if not args.install:
            return
        watcher = BASE / hashlib.sha256(binary.read_bytes()).hexdigest() / NAME
        new = agent(watcher, app, pin)
        if current == new:
            managed(current)
            return
        if current != original:
            managed(current)
            backup = watcher.parent / (pin + ".previous.plist")
        watcher.parent.mkdir(parents=True, exist_ok=True)
        if not backup.exists():
            with backup.open("xb") as out:
                out.write(old)
        if backup.read_bytes() != old:
            raise ValueError("Saved login item does not match")
        if not watcher.exists():
            shutil.copy2(binary, watcher)
        if watcher.resolve() != watcher or watcher.read_bytes() != binary.read_bytes():
            raise ValueError("Unexpected watcher binary")
        switch(old, plistlib.dumps(new), watcher)
        print("Microphone login item active. Original saved at", backup)


if __name__ == "__main__":
    main()
