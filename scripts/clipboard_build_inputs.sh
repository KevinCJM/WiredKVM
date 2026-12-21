# Shared inputs for the non-portable CH32 Swift targets. The clipboard state
# ABI is part of the runtime even when collection transfer (WK_TREE) is off.
wk_clipboard_inputs() {
    local root="$1" build="$2" arch="$3" target name
    case "$arch" in
        arm64) target=aarch64-apple-darwin ;;
        x86_64) target=x86_64-apple-darwin ;;
        *) echo "Unsupported macOS architecture: $arch" >&2; return 1 ;;
    esac
    WK_CLIP_SOURCES=()
    for name in WKClipboardProtocol WKOnboarding WKFnKey WKScrollRelay WKGestureRelay WKInputRelay \
        WKClipboardContent WKClipboardTransport WKFilePortal WKStreamFiles WKUSBFileStream \
        WKClipboardState WKClipboardBundle WKClipboardSelfTest WKFilePipelineSelfTest \
        WKOnDemandClipboard WKCompanionInstall WiredKVMCompanion; do
        WK_CLIP_SOURCES+=("$root/host/clipboard/$name.swift")
    done
    local crate="$root/native/clipboard-state" artifacts="$build/clipboard-rust"
    MACOSX_DEPLOYMENT_TARGET=13.0 cargo build --offline --locked --release --target "$target" \
        --manifest-path "$crate/Cargo.toml" --target-dir "$artifacts"
    WK_CLIP_LINK=(-I "$crate/include" "$artifacts/$target/release/libwiredkvm_clipboard_state.a" -lcompression)
}
