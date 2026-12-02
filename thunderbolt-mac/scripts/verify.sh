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
        # Previous releases can still be verified before a rollback.
        if [[ $(plutil -extract KVMInputParentVerification raw -expect bool "$info" 2>/dev/null) == true ]]; then
            # These probes exit before capturing or posting any input.
            "$app/Contents/MacOS/tb-engine" --verify-input-parent "$role"
            other=book; [[ "$role" != book ]] || other=mini
            status=0
            "$app/Contents/MacOS/tb-engine" --verify-input-parent "$other" || status=$?
            [[ "$status" == 77 ]] || { echo "Wrong-role parent returned $status" >&2; exit 1; }
            status=0
            printf '' | "$app/Contents/MacOS/tb-input" --verify-input-parent "$role" || status=$?
            [[ "$status" == 77 ]] || { echo "Unrelated parent returned $status" >&2; exit 1; }
        elif [[ ${3:-} == --require-input-parent ]]; then
            echo "Missing input-parent verification in $role bundle" >&2; exit 1
        fi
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
component="$tmp/unpacked"
if [[ -f "$component/Distribution" ]]; then
    python3 - "$component" <<'PY'
from pathlib import Path
import sys
from xml.etree import ElementTree

root = Path(sys.argv[1])
refs = {
    ref.attrib["id"]: (ref.text or "").strip().lstrip("#")
    for ref in ElementTree.parse(root / "Distribution").iter("pkg-ref")
    if (ref.text or "").strip()
}
expected = {
    "io.github.wiredkvm.thunderbolt.mini.pkg": "MiniApplication.pkg",
    "org.pqrs.Karabiner-DriverKit-VirtualHIDDevice": "VirtualHIDDriver.pkg",
}
components = {p.name for p in root.glob("*.pkg")}
if refs != expected or components != set(expected.values()):
    raise SystemExit("Unexpected components in the mini installer")
PY
    # Verify the original vendor component inside the distribution, including
    # its privileged installation scripts. Fingerprints are from the signed 8.9.0 package.
    mkdir "$tmp/vendor-archive"
    archive="$(cd "$out" && pwd)/mini.pkg"
    (cd "$tmp/vendor-archive"
     xar -xf "$archive" VirtualHIDDriver.pkg
     cd VirtualHIDDriver.pkg
     shasum -a 256 -c <<'SUMS'
81d9a4541d4eafd585de97c2d59e6fc59be11c51e03a371f3a4d289889a45cad  Bom
3513e50cbd94e23f26f2cf8e93194deed647461ed0a60025bf76658d18c72f4d  Payload
cec65d7a5874a3d45b88b0f1c39f55ea4e8c37a559ea4ceec2eb7fe1259b6c9d  Scripts
4e49c08594b77c9fb358c735125db287b129fe3d4aa9b39be99eb211604d5c5a  PackageInfo
SUMS
    )
    component="$component/MiniApplication.pkg"
fi
pkg_info="$component/PackageInfo"
python3 - "$pkg_info" <<'PY'
import sys, xml.etree.ElementTree as ET
doc = ET.parse(sys.argv[1]).getroot()
if doc.get("identifier") != "io.github.wiredkvm.thunderbolt.mini.pkg" or doc.get("install-location") != "/Applications":
    raise SystemExit("Installer identity or installation path differs")
if doc.find("scripts") is not None:
    raise SystemExit("Unexpected installer scripts")
PY
python3 - "$component/Payload" <<'PYDATA'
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
unpacked="$component/Payload/Thunderbolt KVM mini.app"
diff -qr "$unpacked" "$mini"
codesign --verify --strict --deep "$unpacked"
ditto -x -k "$out/Book.zip" "$tmp/book-zip"
diff -qr "$tmp/book-zip/Thunderbolt KVM Book.app" "$book"
codesign --verify --strict --deep "$tmp/book-zip/Thunderbolt KVM Book.app"
echo "Verified both bundles, Mach-O targets, install payload and Book archive."
