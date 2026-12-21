#!/bin/bash
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
out="${1:-$root/dist}"
version="${KVM_VERSION:-0.1.15}"
archs="${ARCHS:-$(uname -m)}"
app_sign="${KVM_APP_SIGN_IDENTITY:--}"
pkg_sign="${KVM_INSTALLER_SIGN_IDENTITY:-}"
notary="${KVM_NOTARY_PROFILE:-}"
case "$version" in ""|*[!0-9.]*) echo "KVM_VERSION must be numeric dotted version" >&2; exit 2;; esac
if [[ "$app_sign" == "-" && ( -n "$pkg_sign" || -n "$notary" ) ]] ||
   [[ "$app_sign" != "-" && -z "$pkg_sign" ]]; then
    echo "Developer ID distribution requires both KVM_APP_SIGN_IDENTITY and KVM_INSTALLER_SIGN_IDENTITY" >&2
    exit 2
fi
mkdir -p "$out"
out="$(cd "$out" && pwd)"
stage="$(mktemp -d "$out/.tb-build.XXXXXXXX")"
trap 'rm -rf "$stage"' EXIT
work="$stage/bin"
cache="${KVM_BUILD_CACHE:-$root/.build}"
mkdir -p "$work" "$cache" "$stage/release"
cache="$(cd "$cache" && pwd)"
export MACOSX_DEPLOYMENT_TARGET=13.0
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$cache/cargo}"
mkdir -p "$CARGO_TARGET_DIR"
CARGO_TARGET_DIR="$(cd "$CARGO_TARGET_DIR" && pwd)"
export CARGO_TARGET_DIR
distribution=local
if [[ "$app_sign" != "-" ]]; then distribution=developer-id; fi

sign_code() {
    local identifier="$1" path="$2"
    local options=(--force --sign "$app_sign" --identifier "$identifier" --options runtime)
    if [[ "$app_sign" == "-" ]]; then options+=(--timestamp=none); else options+=(--timestamp); fi
    codesign "${options[@]}" "$path"
}

engines=()
for arch in $archs; do
    case "$arch" in arm64) triple=aarch64-apple-darwin;; x86_64) triple=x86_64-apple-darwin;;
        *) echo "Unsupported architecture: $arch" >&2; exit 2;; esac
    dir="$work/$arch"; mkdir -p "$dir"
    cargo build --manifest-path "$root/Cargo.toml" --release --locked --target "$triple" --bin tb-engine
    cp "$CARGO_TARGET_DIR/$triple/release/tb-engine" "$dir/tb-engine"
    engines+=("$dir/tb-engine")
done
lipo -create "${engines[@]}" -output "$work/tb-engine"

# Seal the allowed parent identities into tb-input itself. The check must
# still hold if someone copies tb-input into a different application bundle.
pins="$stage/PackagedInputParents.swift"
echo 'enum PackagedInputParents {' > "$pins"
for role in book mini; do
    identifier="io.github.wiredkvm.thunderbolt.$role.tb-engine"
    engine="$work/$role/tb-engine"
    mkdir -p "$work/$role"
    cp "$work/tb-engine" "$engine"
    sign_code "$identifier" "$engine"
    matches=""
    for arch in $archs; do
        digest=$(codesign -d --arch "$arch" --verbose=4 "$engine" 2>&1 | sed -n 's/^CDHash=//p')
        [[ "$digest" =~ ^[0-9a-f]{40}$ ]] || { echo "Invalid $role $arch CodeDirectory hash" >&2; exit 1; }
        matches="${matches:+$matches or }cdhash H\"$digest\""
    done
    printf '    static let %s = #"identifier "%s" and (%s)"#\n' "$role" "$identifier" "$matches" >> "$pins"
done
echo '}' >> "$pins"

for arch in $archs; do
    dir="$work/$arch"
    swift_args=(-O -target "$arch-apple-macos13.0" -module-cache-path "$cache/swift-$arch")
    swiftc "${swift_args[@]}" -D WIREDKVM_PARENT_PINS "$root"/input/*.swift "$pins" -o "$dir/tb-input"
    swiftc "${swift_args[@]}" "$root/clipboard/macos/main.swift" -o "$dir/tb-pasteboard"
    swiftc "${swift_args[@]}" "$root"/clipboard/macos/portal/*.swift -o "$dir/tb-file-portal"
    swiftc "${swift_args[@]}" "$root/app/Recovery.swift" "$root/app/PermissionTarget.swift" "$root/app/main.swift" -o "$dir/tb-menu"
    swiftc "${swift_args[@]}" "$root/app/Recovery.swift" "$root/app/guardian/main.swift" -o "$dir/tb-guardian"
done
names=(tb-input tb-pasteboard tb-file-portal tb-guardian tb-menu)
for name in "${names[@]}"; do
    slices=()
    for arch in $archs; do slices+=("$work/$arch/$name"); done
    lipo -create "${slices[@]}" -output "$work/$name"
    chmod 755 "$work/$name"
done

app_bundle() {
    local role="$1" bundle="$2" identifier="io.github.wiredkvm.thunderbolt.$1"
    local bin="$bundle/Contents/MacOS" res="$bundle/Contents/Resources"
    mkdir -p "$bin" "$res"
    python3 - "$bundle/Contents/Info.plist" "$role" "$identifier" "$version" "$distribution" <<'PY'
import pathlib, plistlib, sys
output, role, identifier, version, dist = sys.argv[1:]
name = "Thunderbolt KVM " + ("Book" if role == "book" else "mini")
info = dict(CFBundleDevelopmentRegion="zh_CN", CFBundleExecutable="tb-menu",
            CFBundleDisplayName=name, CFBundleName=name, CFBundleIdentifier=identifier,
            CFBundleInfoDictionaryVersion="6.0", CFBundlePackageType="APPL",
            CFBundleShortVersionString=version, CFBundleVersion=version, LSUIElement=True,
            LSMinimumSystemVersion="13.0", NSHighResolutionCapable=True,
            NSLocalNetworkUsageDescription="通过直连数据线发现并连接另一台 Mac。",
            KVMRole=role, KVMDistribution=dist, KVMInputParentVerification=True)
plist = pathlib.Path(output)
plist.write_bytes(plistlib.dumps(info))
agents = plist.parent / "Library" / "LaunchAgents"
agents.mkdir(parents=True, exist_ok=True)
label = identifier + ".guardian"
job = dict(Label=label, BundleProgram="Contents/MacOS/tb-guardian",
           AssociatedBundleIdentifiers=[identifier], LimitLoadToSessionType="Aqua",
           RunAtLoad=True, KeepAlive=dict(SuccessfulExit=False), ThrottleInterval=5,
           ProcessType="Background")
(agents / (label + ".plist")).write_bytes(plistlib.dumps(job))
PY
    for name in "${names[@]}"; do cp "$work/$name" "$bin/$name"; done
    cp "$work/$role/tb-engine" "$bin/tb-engine"
    for name in tb-input tb-pasteboard tb-file-portal tb-guardian; do sign_code "$identifier.$name" "$bin/$name"; done
    if [[ "$role" == "book" ]]; then cp "$stage/release/mini.pkg" "$res/mini.pkg"; fi
    sign_code "$identifier" "$bundle"
}
mini="Thunderbolt KVM mini.app"
book="Thunderbolt KVM Book.app"
app_bundle mini "$stage/release/$mini"
mkdir -p "$stage/pkgroot"
ditto "$stage/release/$mini" "$stage/pkgroot/$mini"
pkgbuild --analyze --root "$stage/pkgroot" "$stage/components.plist"
# pkgbuild may omit BundleIsRelocatable. plutil handles both absent and existing keys.
[[ "$(plutil -extract 0.RootRelativeBundlePath raw "$stage/components.plist")" == "$mini" ]]
plutil -replace 0.BundleIsRelocatable -bool false "$stage/components.plist"
[[ "$(plutil -extract 0.BundleIsRelocatable raw -expect bool "$stage/components.plist")" == false ]]
pkg_options=(--root "$stage/pkgroot" --component-plist "$stage/components.plist" --install-location /Applications
            --identifier io.github.wiredkvm.thunderbolt.mini.pkg --version "$version" --ownership recommended)
if [[ -n "$pkg_sign" ]]; then pkg_options+=(--sign "$pkg_sign" --timestamp); fi
if [[ -n "${KVM_VIRTUAL_HID_PKG:-}" ]]; then
    pkgbuild "${pkg_options[@]}" "$stage/MiniApplication.pkg"
    bash "$root/scripts/build-mini-hid-installer.sh" "$stage/MiniApplication.pkg" \
        "$KVM_VIRTUAL_HID_PKG" "$stage/release/mini.pkg"
else
    pkgbuild "${pkg_options[@]}" "$stage/release/mini.pkg"
fi
if [[ -n "$notary" ]]; then
    xcrun notarytool submit "$stage/release/mini.pkg" --keychain-profile "$notary" --wait
    xcrun stapler staple "$stage/release/mini.pkg"
    xcrun stapler validate "$stage/release/mini.pkg"
fi
app_bundle book "$stage/release/$book"
ditto -c -k --sequesterRsrc --keepParent "$stage/release/$book" "$stage/Book.zip"
if [[ -n "$notary" ]]; then
    xcrun notarytool submit "$stage/Book.zip" --keychain-profile "$notary" --wait
    xcrun stapler staple "$stage/release/$book"
    xcrun stapler validate "$stage/release/$book"
    ditto -c -k --sequesterRsrc --keepParent "$stage/release/$book" "$stage/release/Book.zip"
else
    mv "$stage/Book.zip" "$stage/release/Book.zip"
fi
"$root/scripts/verify.sh" "$stage/release" "$archs" --require-input-parent
(cd "$stage/release" && shasum -a 256 mini.pkg Book.zip > SHA256SUMS)
# Serialize publication to a shared output directory and restore its previous
# release if a move fails. Staging and backup are on the same volume.
python3 "$root/scripts/publish.py" "$stage/release" "$out"
echo "Built $out ($archs, macOS 13+, $distribution)"
if [[ "$distribution" == local ]]; then
    echo "Local lab build: ad-hoc apps and unsigned installer."
elif [[ -z "$notary" ]]; then
    echo "Developer ID signed. Notarization not requested."
else
    echo "Developer ID signed. mini.pkg and Book.app notarized and stapled."
fi
