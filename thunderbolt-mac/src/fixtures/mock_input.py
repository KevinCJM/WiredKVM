#!/usr/bin/env python3
"""File-backed input adapter for the session test. No Quartz access."""
import json
import sys
import threading
import time
from pathlib import Path

base = Path(__file__).parent


def emit_events():
    with (base / "events").open() as events:
        pending = ""
        while True:
            row = events.readline()
            pending += row
            if pending.endswith("\n"):
                print(pending.rstrip(), flush=True)
                pending = ""
            if not row:
                time.sleep(0.01)


threading.Thread(target=emit_events, daemon=True).start()
with (base / "commands").open("a", buffering=1) as log:
    for row in sys.stdin:
        log.write(row)
    log.write(json.dumps({"kind": "fixture-eof"}) + "\n")
