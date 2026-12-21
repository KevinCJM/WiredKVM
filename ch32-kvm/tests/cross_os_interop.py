#!/usr/bin/env python3
"""Build and run Swift WKCompanion <-> Rust Windows Engine in isolation on macOS."""

import argparse
import os
import platform
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "build" / "cross-os-interop"


def run(*argv):
    subprocess.run(list(map(str, argv)), cwd=ROOT,
                   env={**os.environ, "MACOSX_DEPLOYMENT_TARGET": "13.0"}, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--build-only",
        action="store_true",
        help="skip the named pasteboard test when building in a sandbox",
    )
    parser.add_argument("--output", type=Path, default=OUT, help="isolated build output directory")
    args = parser.parse_args()
    out = args.output.resolve()
    if not out.is_relative_to(ROOT / "build") or out == ROOT / "build":
        parser.error("--output must be a directory under project/build")
    out.mkdir(parents=True, exist_ok=True)
    target = out / "rust"
    tree = ROOT / "native" / "transfer-tree"
    state = ROOT / "native" / "clipboard-state"
    run(
        "cargo",
        "build",
        "--offline",
        "--locked",
        "--release",
        "--target-dir",
        target,
        "--manifest-path",
        tree / "Cargo.toml",
    )
    run(
        "cargo",
        "rustc",
        "--offline",
        "--locked",
        "--release",
        "--target-dir",
        target,
        "--manifest-path",
        ROOT / "windows/clipboard/Cargo.toml",
        "--features",
        "cross-os-interop-test",
        "--crate-type",
        "staticlib",
    )
    names = [
        "WKClipboardProtocol",
        "WKOnboarding",
        "WKFnKey",
        "WKScrollRelay",
        "WKGestureRelay",
        "WKInputRelay",
        "WKClipboardContent",
        "WKClipboardTransport",
        "WKFilePortal",
        "WKStreamFiles",
        "WKUSBFileStream",
        "WKTransferTree",
        "WKClipboardState",
        "WKClipboardBundle",
        "WKFilePipelineSelfTest",
        "WKOnDemandClipboard",
        "WiredKVMCompanion",
    ]
    run(
        "/usr/bin/swiftc",
        "-D",
        "WK_PORTABLE",
        "-D",
        "WK_CH32_TEST",
        "-D",
        "WK_TREE",
        "-D",
        "WK_CROSS_OS_TEST",
        "-D",
        "WK_PROGRESSIVE_PORTAL",
        "-parse-as-library",
        "-target",
        platform.machine() + "-apple-macosx13.0",
        "-module-cache-path",
        out / "swift-cache",
        "-I",
        tree / "include",
        "-I",
        state / "include",
        "-framework",
        "AppKit",
        "-framework",
        "IOKit",
        "-lcompression",
        "-import-objc-header",
        ROOT / "tests/cross_os_rust_peer.h",
        *[ROOT / "host/clipboard" / (name + ".swift") for name in names],
        ROOT / "tests/cross_os_interop.swift",
        target / "release/libwiredkvm_transfer_tree.a",
        target / "release/libwiredkvm_windows_clipboard.a",
        "-o",
        out / "interop",
    )
    if not args.build_only:
        run(out / "interop")


if __name__ == "__main__":
    main()
