#!/bin/bash
# Usage: build-mini-hid-installer.sh mini-component.pkg official-driver.pkg output.pkg
set -euo pipefail
export LC_ALL=C
[[ $# == 3 ]] || { echo "Expected mini component, official driver, and output package" >&2; exit 2; }
die() { echo "$*" >&2; exit 1; }
[[ -f "$1" && -f "$2" ]] || die "Both component packages are required"
[[ ! -d "$3" && ! "$1" -ef "$3" && ! "$2" -ef "$3" ]] || die "Output must be separate from the inputs"
out_dir=$(cd "$(dirname "$3")" && pwd)
out="$out_dir/$(basename "$3")"
work=$(mktemp -d "$out_dir/.mini-hid.XXXXXXXX")
trap 'rm -rf "$work"' EXIT

mini_id=io.github.wiredkvm.thunderbolt.mini.pkg
driver_id=org.pqrs.Karabiner-DriverKit-VirtualHIDDevice
driver_version=8.9.0
driver_sha=bf2416f20094346fc5400a9b82a595ca857aa51d683ceed386f1c91b47663df8
mini=MiniApplication.pkg
driver=VirtualHIDDriver.pkg
cp "$1" "$work/$mini"
cp "$2" "$work/$driver"
cd "$work"
digest() { shasum -a 256 "$1" | awk '{print $1}'; }
[[ $(digest "$driver") == "$driver_sha" ]] || die "Unexpected pqrs package SHA-256"
if [[ -n ${KVM_MINI_COMPONENT_SHA256:-} ]]; then
    [[ $(digest "$mini") == "$KVM_MINI_COMPONENT_SHA256" ]] || die "Unexpected mini package SHA-256"
fi
signature=$(pkgutil --check-signature "$driver") || die "macOS could not verify the official pqrs installer"
grep -Eq '^ *1\. Developer ID Installer: .+ \(G43BCU2T37\)$' <<<"$signature" || die "Unexpected pqrs signing team"

# Extract the original compressed streams so the finished product can be
# compared byte for byte, including the vendor's original installer scripts.
mkdir -p "original/$mini" "original/$driver" product
for name in "$mini" "$driver"; do
    (cd "original/$name" && xar -xf "$work/$name")
done
info() { xmllint --nonet --xpath "string(/pkg-info/$2)" "original/$1/PackageInfo"; }
mini_version=$(info "$mini" @version)
[[ "$mini_version" =~ ^[0-9]+(\.[0-9]+)*$ ]] || die "Invalid mini version"
[[ $(info "$mini" @identifier) == "$mini_id" && $(info "$mini" @install-location) == /Applications &&
   $(info "$mini" 'bundle/@id') == io.github.wiredkvm.thunderbolt.mini &&
   $(info "$mini" 'bundle/@CFBundleShortVersionString') == "$mini_version" && ! -e "original/$mini/Scripts" ]] ||
    die "Unexpected mini application component"
[[ $(info "$driver" @identifier) == "$driver_id" && $(info "$driver" @version) == "$driver_version" &&
   $(info "$driver" @postinstall-action) == none && -f "original/$driver/Scripts" ]] ||
    die "Unexpected pqrs driver component"

cat > Distribution.xml <<EOF
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
    <title>Thunderbolt KVM mini + Karabiner VirtualHIDDevice</title>
    <product id="io.github.wiredkvm.thunderbolt.mini.hid" version="$mini_version"/>
    <options customize="never" require-scripts="true" rootVolumeOnly="true" hostArchitectures="arm64,x86_64"/>
    <domains enable_localSystem="true" enable_anywhere="false" enable_currentUserHome="false"/>
    <volume-check script="checkVersions()">
        <allowed-os-versions><os-version min="13.0"/></allowed-os-versions>
    </volume-check>
    <script><![CDATA[
        function installedVersions(receiptID, bundlePath) {
            var receipt = system.files.plistAtPath('/var/db/receipts/' + receiptID + '.plist');
            var bundle = system.files.plistAtPath(bundlePath + '/Contents/Info.plist');
            return [receipt && receipt.PackageVersion, bundle && bundle.CFBundleShortVersionString];
        }
        function driverVersions() {
            return installedVersions('$driver_id', '/Applications/.Karabiner-VirtualHIDDevice-Manager.app');
        }
        function hasNewer(versions, bundled) {
            for (var i = 0; i < versions.length; ++i) {
                if (versions[i] && system.compareVersions(versions[i], bundled) > 0) return true;
            }
            return false;
        }
        function checkVersions() {
            var mini = installedVersions('$mini_id', '/Applications/Thunderbolt KVM mini.app');
            if (hasNewer(driverVersions(), '$driver_version') || hasNewer(mini, '$mini_version')) {
                my.result.type = 'Fatal';
                my.result.message = 'A newer Thunderbolt KVM mini or Karabiner VirtualHIDDevice is installed.';
                return false;
            }
            return true;
        }
        function needsDriver() {
            var versions = driverVersions();
            return versions[0] != '$driver_version' || versions[1] != '$driver_version';
        }
    ]]></script>
    <choices-outline><line choice="app"/><line choice="driver"/></choices-outline>
    <choice id="app" visible="false"><pkg-ref id="$mini_id"/></choice>
    <choice id="driver" visible="false" selected="needsDriver()"><pkg-ref id="$driver_id"/></choice>
    <pkg-ref id="$mini_id" version="$mini_version">$mini</pkg-ref>
    <pkg-ref id="$driver_id" version="$driver_version">$driver</pkg-ref>
</installer-gui-script>
EOF

args=(--distribution Distribution.xml --package-path "$work")
if [[ -n ${KVM_INSTALLER_SIGN_IDENTITY:-} ]]; then
    signature=$(pkgutil --check-signature "$mini") || die "Signed release requires a trusted mini component"
    grep -Eq '^ *1\. Developer ID Installer:' <<<"$signature" || die "Developer ID Installer mini component required"
    args+=(--sign "$KVM_INSTALLER_SIGN_IDENTITY" --timestamp)
fi
productbuild "${args[@]}" bundled.pkg
if [[ -n ${KVM_INSTALLER_SIGN_IDENTITY:-} ]]; then
    pkgutil --check-signature bundled.pkg || die "Product signature verification failed"
fi
(cd product && xar -xf ../bundled.pkg)
for name in "$mini" "$driver"; do
    diff -qr "original/$name" "product/$name" || die "Product changed $name"
done
mv -f bundled.pkg "$out"
echo "Built $out"
