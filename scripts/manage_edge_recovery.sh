#!/bin/sh
# Usage: manage_edge_recovery.sh build|install|rollback|uninstall
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
exec /usr/bin/python3 - "$root" "$@" <<'PY'
import fcntl
import hashlib
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import time

root = Path(sys.argv[1])
label = "com.wiredkvm.edge-recovery"
name = "WiredKVM Edge Recovery.app"
exe = "wiredkvm-edge-recovery"
source = root / "host/edge_recovery.swift"
build_dir = root / "build/edge-recovery"
base = Path.home() / "Library/Application Support/WiredKVM/edge-recovery"
agents = Path.home() / "Library/LaunchAgents"
plist = agents / (label + ".plist")
previous = base / "previous.plist"
domain = f"gui/{os.getuid()}"
job = f"{domain}/{label}"

def require(ok, message):
    if not ok:
        raise ValueError(message)

def run(*args):
    subprocess.run(list(map(str, args)), check=True)

def binary(app):
    return app / "Contents/MacOS" / exe

def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def verify(app):
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    require(not app.is_symlink() and not binary(app).is_symlink() and
            info["CFBundleIdentifier"] == label and info["CFBundleExecutable"] == exe,
            "unexpected application identity")
    run("/usr/bin/codesign", "--verify", "--strict", app)
    result = subprocess.run([binary(app), "--self-test"], check=True, timeout=15,
                            stdout=subprocess.PIPE, text=True)
    require("EDGE_RECOVERY_SELF_TEST_OK" in result.stdout.splitlines(), "self-test did not confirm success")

def build():
    build_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=build_dir) as tmp:
        app = Path(tmp) / name
        executable = binary(app)
        executable.parent.mkdir(parents=True)
        info = dict(CFBundleIdentifier=label, CFBundleName="WiredKVM Edge Recovery",
                    CFBundleExecutable=exe, CFBundlePackageType="APPL",
                    CFBundleVersion="1", CFBundleShortVersionString="1.0",
                    NSPrincipalClass="NSApplication", LSUIElement=True)
        (app / "Contents/Info.plist").write_bytes(plistlib.dumps(info))
        flags = ["-parse-as-library"] if re.search(r"^\s*@main\b", source.read_text(), re.M) else []
        run("/usr/bin/swiftc", "-O", *flags, "-module-cache-path", build_dir / "swift-cache",
            "-framework", "AppKit", "-framework", "Carbon", "-framework", "IOKit",
            source, "-o", executable)
        run("/usr/bin/codesign", "--force", "--sign", "-", app)
        verify(app)
        version = digest(executable)
        output = build_dir / version / name
        output.parent.mkdir(exist_ok=True)
        if not output.exists():
            app.rename(output)
        else:
            require(digest(binary(output)) == version, "build archive changed")
            verify(output)
        return output

def definition(app):
    return {"Label": label, "ProgramArguments": [str(binary(app))],
            "LimitLoadToSessionType": "Aqua", "RunAtLoad": True,
            "KeepAlive": {"SuccessfulExit": False}, "ProcessType": "Interactive"}

def managed_data(path):
    require(not path.is_symlink(), f"unexpected symlink: {path}")
    if not path.exists():
        return None
    data = plistlib.loads(path.read_bytes())
    program = Path(data["ProgramArguments"][0])
    app = program.parents[2]
    require(app.name == name and app.parent.parent == base / "releases" and
            re.fullmatch("[0-9a-f]{64}", app.parent.name) and
            app.resolve() == app and data == definition(app), f"unrecognized login item: {path}")
    require(digest(program) == app.parent.name, "installed executable changed")
    verify(app)
    return data

def publish(path, data):
    if data is None:
        if path.exists():
            path.unlink()
        return
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as handle:
        pending = Path(handle.name)
        try:
            handle.write(plistlib.dumps(data))
            handle.flush()
            os.fsync(handle.fileno())
            os.replace(pending, path)
        finally:
            if pending.exists():
                pending.unlink()

def loaded(data):
    out = subprocess.run(["/bin/launchctl", "print", job], capture_output=True, text=True)
    if out.returncode:
        require("Could not find service" in out.stderr, "cannot inspect login item: " + out.stderr)
        return None
    fields = {line.strip() for line in out.stdout.splitlines()}
    require(data and "path = " + str(plist) in fields and
            "program = " + data["ProgramArguments"][0] in fields, "unexpected running login item")
    return fields

def start_and_check(data):
    run("/bin/launchctl", "bootstrap", domain, plist)
    stable_pid = None
    for _ in range(20):
        fields = loaded(data) or set()
        pid = next((f for f in fields if re.fullmatch(r"pid = [1-9]\d*", f)), None)
        if "state = running" in fields and pid:
            if stable_pid == pid:
                return
            stable_pid = pid
        else:
            stable_pid = None
        time.sleep(0.5)
    raise RuntimeError("edge recovery login item did not stay running")

def stop(data):
    run("/bin/launchctl", "bootout", job)
    for _ in range(40):
        if loaded(data) is None:
            return
        time.sleep(0.1)
    raise RuntimeError("edge recovery login item did not exit")

def switch(old, new):
    active = loaded(old)
    if old == new and (not new or (active and "state = running" in active)):
        return
    if old and active:
        stop(old)
    try:
        publish(plist, new)
        if new:
            start_and_check(new)
    except BaseException:
        if new and loaded(new):
            stop(new)
        publish(plist, old)
        if old and active:
            start_and_check(old)
        raise

def install(app):
    version = digest(binary(app))
    releases = base / "releases"
    releases.mkdir(exist_ok=True)
    version_dir = releases / version
    require(releases.resolve() == releases and version_dir.resolve() == version_dir,
            "unexpected release directory")
    destination = version_dir / name
    if not version_dir.exists():
        with tempfile.TemporaryDirectory(dir=base) as tmp:
            stage = Path(tmp) / "release"
            shutil.copytree(app, stage / name)
            verify(stage / name)
            require(digest(binary(stage / name)) == version, "copy verification failed")
            stage.rename(version_dir)
    require(digest(binary(destination)) == version, "installed release hash mismatch")
    verify(destination)
    return definition(destination)

def manage(action, app):
    marker = base / "owner"
    if action == "uninstall" and not base.exists():
        require(not plist.exists() and not plist.is_symlink() and loaded(None) is None,
                "orphaned login item; inspect before removal")
        return
    require(base.resolve() == base and agents.resolve() == agents, "unexpected login or application directory")
    if not base.exists():
        require(action == "install", "no installed edge recovery")
        base.mkdir(mode=0o700, parents=True)
        marker.write_text(label + "\n")
    require(base.resolve() == base and not marker.is_symlink() and
            marker.read_text() == label + "\n", "unknown installation directory")
    fd = os.open(base, os.O_RDONLY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        old = managed_data(plist)
        prior = managed_data(previous)
        if action == "install":
            agents.mkdir(parents=True, exist_ok=True)
            new = install(app)
        elif action == "rollback":
            require(old and prior, "no previous managed release to restore")
            new = prior
        else:
            new = None
        switch(old, new)
        if action == "uninstall":
            publish(previous, None)
            releases = base / "releases"
            if releases.is_dir() and releases.resolve() == releases:
                for entry in releases.iterdir():
                    if entry.resolve() != entry or not re.fullmatch("[0-9a-f]{64}", entry.name):
                        continue
                    candidate = entry / name
                    if candidate.resolve() == candidate and digest(binary(candidate)) == entry.name:
                        verify(candidate)
                        shutil.rmtree(candidate)
                        if not any(entry.iterdir()):
                            entry.rmdir()
                if not any(releases.iterdir()):
                    releases.rmdir()
            if set(base.iterdir()) == {marker}:
                marker.unlink()
                base.rmdir()
        elif old and old != new:
            publish(previous, old)
    finally:
        os.close(fd)

if len(sys.argv) != 3 or sys.argv[2] not in ("build", "install", "rollback", "uninstall"):
    sys.exit("Usage: manage_edge_recovery.sh build|install|rollback|uninstall")
try:
    action = sys.argv[2]
    app = build() if action in ("install", "build") else None
    if action == "build":
        print(app)
    else:
        manage(action, app)
        print(f"{action} OK: {label}")
except (OSError, ValueError, KeyError, IndexError, subprocess.SubprocessError, RuntimeError) as error:
    sys.exit(str(error))
PY
