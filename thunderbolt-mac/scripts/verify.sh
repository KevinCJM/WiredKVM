#!/bin/bash
set -euo pipefail
out="${1:?Usage: verify.sh OUTPUT_DIRECTORY [ARCHS]}"
mini="$out/Thunderbolt KVM mini.app"; book="$out/Thunderbolt KVM Book.app"
archs="${2:-$(lipo -archs "$book/Contents/MacOS/tb-engine")}"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/tb-verify.XXXXXXXX")"
trap 'rm -rf "$tmp"' EXIT
for app in "$mini" "$book"; do
    role=mini; [[ "$app" != "$book" ]] || role=book
    info="$app/Contents/Info.plist"
    plutil -lint "$info" >/dev/null
    [[ "$(plutil -extract CFBundleIdentifier raw "$info")" == "io.github.wiredkvm.thunderbolt.$role" ]]
    [[ "$(plutil -extract KVMRole raw "$info")" == "$role" ]]
    [[ "$(plutil -extract LSMinimumSystemVersion raw "$info")" == 13.0 ]]
    codesign --verify --deep --strict "$app"
    python3 - "$app" "$role" <<'PYJOB'
from pathlib import Path
import plistlib, sys
app, role = Path(sys.argv[1]), sys.argv[2]
identifier = "io.github.wiredkvm.thunderbolt." + role
label = identifier + ".guardian"
folder = app / "Contents/Library/LaunchAgents"
assert {p.name for p in folder.iterdir()} == {label + ".plist"}
job = plistlib.loads((folder / (label + ".plist")).read_bytes())
assert job["Label"] == label and job["BundleProgram"] == "Contents/MacOS/tb-guardian"
assert job["AssociatedBundleIdentifiers"] == [identifier] and job["LimitLoadToSessionType"] == "Aqua"
assert job["RunAtLoad"] is True and job["KeepAlive"] == {"SuccessfulExit": False}
assert not ({"Program","ProgramArguments","UserName","GroupName","RootDirectory"} & job.keys())
PYJOB
    for tool in tb-engine tb-pasteboard tb-file-portal tb-input tb-guardian tb-menu; do
        path="$app/Contents/MacOS/$tool"
        codesign --verify --strict "$path"
        for arch in $archs; do
            lipo "$path" -verify_arch "$arch"
            v="$(xcrun vtool -arch "$arch" -show-build "$path" | awk '$1=="minos"{print $2}')"
            python3 -c 'import sys; v=sys.argv[1]; assert v and tuple(map(int,v.split(".")))[:2]<=(13,0),v' "$v"
        done
    done
    if lipo "$app/Contents/MacOS/tb-menu" -verify_arch "$(uname -m)" 2>/dev/null; then
        "$app/Contents/MacOS/tb-menu" --bundle-check
        # Query the packaged helper without prompting, capturing or posting.
        "$app/Contents/MacOS/tb-input" --permissions | python3 -c 'import json,sys; o=json.load(sys.stdin); assert set(o)=={"accessibility","post","listen"} and all(type(v) is bool for v in o.values())'
    fi
done
# Exercise the Intel slice on Apple Silicon when Rosetta is already installed.
# The verifier never requests translation software or starts the GUI.
if [[ "$(uname -m)" == arm64 && -x /Library/Apple/usr/libexec/oah/libRosettaRuntime ]] &&
   lipo "$book/Contents/MacOS/tb-input" -verify_arch x86_64 2>/dev/null; then
    arch -x86_64 "$book/Contents/MacOS/tb-input" --self-test
    arch -x86_64 "$book/Contents/MacOS/tb-guardian" --self-test
    arch -x86_64 "$book/Contents/MacOS/tb-menu" --bundle-check
    arch -x86_64 "$mini/Contents/MacOS/tb-menu" --bundle-check
fi
if lipo "$book/Contents/MacOS/tb-input" -verify_arch "$(uname -m)" 2>/dev/null; then
    "$book/Contents/MacOS/tb-input" --self-test
    "$book/Contents/MacOS/tb-guardian" --self-test
fi
cmp "$out/mini.pkg" "$book/Contents/Resources/mini.pkg"
pkgutil --expand-full "$out/mini.pkg" "$tmp/unpacked"
pkg_info="$tmp/unpacked/PackageInfo"
python3 - "$pkg_info" <<'PY'
import sys, xml.etree.ElementTree as ET
doc = ET.parse(sys.argv[1]).getroot()
if doc.get("identifier") != "io.github.wiredkvm.thunderbolt.mini.pkg" or doc.get("install-location") != "/Applications":
    raise SystemExit("Installer identity or installation path differs")
if doc.find("scripts") is not None:
    raise SystemExit("Unexpected installer scripts")
PY
python3 - "$tmp/unpacked/Payload" <<'PYDATA'
from pathlib import Path
import sys
entries = list(Path(sys.argv[1]).iterdir())
if len(entries) != 1 or entries[0].name != "Thunderbolt KVM mini.app" or entries[0].is_symlink():
    raise SystemExit("Unexpected installation payload")
PYDATA
if [[ "$(plutil -extract KVMDistribution raw "$mini/Contents/Info.plist")" == developer-id ]]; then
    pkgutil --check-signature "$out/mini.pkg"
    signature="$(codesign --display --verbose=4 "$mini" 2>&1)"
    [[ "$signature" == *"Authority=Developer ID Application:"* ]]
fi
unpacked="$tmp/unpacked/Payload/Thunderbolt KVM mini.app"
diff -qr "$unpacked" "$mini"
codesign --verify --strict --deep "$unpacked"
ditto -x -k "$out/Book.zip" "$tmp/book-zip"
diff -qr "$tmp/book-zip/Thunderbolt KVM Book.app" "$book"
codesign --verify --strict --deep "$tmp/book-zip/Thunderbolt KVM Book.app"
echo "Verified both bundles, Mach-O targets, install payload and Book archive."
