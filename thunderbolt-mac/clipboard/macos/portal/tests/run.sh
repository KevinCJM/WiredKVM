#!/bin/sh
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/tb-portal-check.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
swiftc -O -module-cache-path "$work/swift-cache" "$root"/PortalStore.swift "$root"/PortalHTTP.swift "$root"/tests/main.swift -o "$work/portal-check"
"$work/portal-check"
