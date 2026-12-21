"""Build and exercise Book microphone logic using synthetic data only."""
import platform
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "host/microphone"


@unittest.skipUnless(platform.system() == "Darwin", "uses the macOS SDK")
class BookMicrophoneTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory(prefix="wiredkvm-mic-tests-")
        cls.addClassCleanup(cls.tmp.cleanup)
        cls.out = Path(cls.tmp.name)
        cls.objects = []
        for name in ["AudioFIFO", "AudioInput", "MicrophoneUSB"]:
            obj = cls.out / (name + ".o")
            subprocess.run(["/usr/bin/clang", "-std=gnu11", "-O2", "-Wall", "-Wextra", "-Werror",
                            "-c", SOURCE / (name + ".c"), "-o", obj], check=True)
            cls.objects.append(obj)

    def test_wire_resampling_drift_and_bounds(self):
        exe = self.out / "audio-test"
        subprocess.run(["/usr/bin/clang", "-std=gnu11", "-O2", "-Wall", "-Wextra", "-Werror",
                        ROOT / "tests/microphone_host_audio.c", ROOT / "firmware/ch32v407/microphone.c", *self.objects, "-framework", "AudioUnit",
                        "-framework", "CoreFoundation", "-framework", "IOKit", "-o", exe], check=True)
        subprocess.run([exe], check=True)

    def test_session_admission_and_revocation(self):
        exe = self.out / "policy-test"
        subprocess.run(["/usr/bin/swiftc", "-module-cache-path", self.out / "swift-cache", "-parse-as-library",
                        "-import-objc-header", SOURCE / "Microphone.h", SOURCE / "AudioSession.swift",
                        ROOT / "tests/microphone_policy_tests.swift", *self.objects,
                        "-framework", "IOKit", "-framework", "AudioUnit", "-o", exe], check=True)
        subprocess.run([exe], check=True)

    def test_connection_and_hang_recovery(self):
        exe = self.out / "microphone-monitor"
        subprocess.run(["/usr/bin/swiftc", "-module-cache-path", self.out / "swift-cache",
                        SOURCE / "OnConnect.swift", "-o", exe], check=True)
        subprocess.run([exe, "--self-test"], check=True)


if __name__ == "__main__":
    unittest.main()
