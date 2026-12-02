#!/bin/bash
# Run the in-memory keyboard report tests against the manufacturer's SDK.
set -euo pipefail
sdk="${1:?Usage: bash scripts/test-hid-keyboard.sh /path/to/Karabiner-DriverKit-VirtualHIDDevice}"
root="$(cd "$(dirname "$0")/.." && pwd)"
include="$sdk/include"
if [[ ! -f "$include/pqrs/karabiner/driverkit/virtual_hid_device_driver/hid_report/keyboard_input.hpp" ]]; then
    echo "Expected the Karabiner-DriverKit-VirtualHIDDevice v8.9.0 SDK under $include" >&2
    exit 2
fi
work="$(mktemp -d "${TMPDIR:-/tmp}/tb-report-test.XXXXXXXX")"
trap 'rm -rf "$work"' EXIT
xcrun clang++ -std=c++17 -Wall -Wextra -Werror -isystem "$include" \
    "$root/hid/keyboard_report_test.cpp" -o "$work/keyboard-report-test"
"$work/keyboard-report-test"
printf '%s\n' '#include <stddef.h>' 'void check_quartz_reports(const void *bytes, size_t length);' > "$work/check_quartz_reports.h"
xcrun clang++ -std=c++17 -Wall -Wextra -Werror -fobjc-arc -isystem "$include" \
    -c "$root/hid/quartz_report_test.mm" -o "$work/quartz-report-test.o"
xcrun swiftc -module-cache-path "$work/modules" -import-objc-header "$work/check_quartz_reports.h" \
    "$root/input/Quartz.swift" "$root/hid/quartz_report_test.swift" "$work/quartz-report-test.o" \
    -lc++ -o "$work/quartz-report-test"
"$work/quartz-report-test"
