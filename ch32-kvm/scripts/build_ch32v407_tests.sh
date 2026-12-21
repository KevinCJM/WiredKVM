#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
BUILD="${WK_BUILD_DIR:-$ROOT/build/ch32v407/tests}"
mkdir -p "$BUILD"
for name in bridge protocol sim; do
    case "$name" in bridge) src="$ROOT/firmware/ch32v407/bridge.c";; protocol) src="$ROOT/firmware/main/wire_protocol.c";; sim) src="$ROOT/tests/ch32v407_sim.c";; esac
    clang -mmacosx-version-min=13.0 -std=c11 -O2 -Wall -Wextra -Werror -I"$ROOT/firmware/ch32v407" -I"$ROOT/firmware/main" -c "$src" -o "$BUILD/$name.o"
done
source "$ROOT/scripts/clipboard_build_inputs.sh"
arch="$(uname -m)"
wk_clipboard_inputs "$ROOT" "$BUILD" "$arch"
swiftc -target "$arch-apple-macosx13.0" -D WK_CH32_TEST -O -parse-as-library -module-cache-path "$BUILD/swift-cache" \
    -framework AppKit -framework IOKit -import-objc-header "$ROOT/tests/ch32v407_sim.h" \
    "${WK_CLIP_SOURCES[@]}" "${WK_CLIP_LINK[@]}" "$ROOT/host/clipboard/WKFilePortalSelfTest.swift" "$ROOT/tests/ch32v407_stream_test.swift" "$ROOT/tests/usb_file_stream_selftest.swift" "$BUILD/bridge.o" "$BUILD/protocol.o" "$BUILD/sim.o" \
    -o "$BUILD/stream-test"
echo 'BUILD_OK: isolated stream test; no physical devices or system clipboard accessed.'
