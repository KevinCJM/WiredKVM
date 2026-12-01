"""Publish verified files on one volume. Concurrent builds retain whole releases."""
import fcntl
import os
from pathlib import Path
import signal
import sys
import tempfile


def interrupt(signum, frame):
    raise InterruptedError(f"publication interrupted by signal {signum}")


def publish(source, output):
    names = ("Thunderbolt KVM mini.app", "Thunderbolt KVM Book.app", "mini.pkg", "Book.zip", "SHA256SUMS")
    if not all(os.path.lexists(source / name) for name in names):
        raise FileNotFoundError("incomplete staged release")
    with (output / ".tb-publish-lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        backup = None
        if any(os.path.lexists(output / name) for name in names):
            backup = Path(tempfile.mkdtemp(prefix="previous.", dir=output))
        try:
            for name in names:
                if os.path.lexists(output / name):
                    os.rename(output / name, backup / name)
                os.rename(source / name, output / name)
        except BaseException:
            for name in reversed(names):
                if not os.path.lexists(source / name) and os.path.lexists(output / name):
                    os.rename(output / name, source / name)
                if backup is not None and os.path.lexists(backup / name):
                    os.rename(backup / name, output / name)
            if backup is not None:
                backup.rmdir()
            raise
        if backup is not None:
            print(f"Previous release: {backup}")


if __name__ == "__main__":
    for signum in (signal.SIGHUP, signal.SIGTERM):
        signal.signal(signum, interrupt)
    publish(Path(sys.argv[1]), Path(sys.argv[2]))
