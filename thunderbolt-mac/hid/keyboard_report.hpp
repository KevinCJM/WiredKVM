#pragma once

#include <array>
#include <cstdint>
#include <pqrs/karabiner/driverkit/virtual_hid_device_driver/hid_report/keyboard_input.hpp>

namespace tb::hid {

namespace sdk = pqrs::karabiner::driverkit::virtual_hid_device_driver::hid_report;

enum class KeyboardType : std::uint8_t { ansi, iso, jis };
enum class KeyUpdate { changed, unchanged, unsupported, ambiguous_modifiers, report_full };

// Indices follow the macOS Events.h virtual key codes. Entries are Keyboard/Keypad
// (0x07) usages, with zero for undefined, consumer, and Apple vendor keys.
// Geometry refers to the physical source keyboard, independent of input language.
constexpr std::uint8_t keyboard_usage(std::uint16_t code, KeyboardType geometry) {
    constexpr std::array<std::uint8_t, 128> usages = {
        // First virtual code in each row, followed by its eight key positions.
        /* 00: A S D F H G Z X */                  0x04, 0x16, 0x07, 0x09, 0x0b, 0x0a, 0x1d, 0x1b,
        /* 08: C V ISO B Q W E R */                0x06, 0x19,    0, 0x05, 0x14, 0x1a, 0x08, 0x15,
        /* 10: Y T 1 2 3 4 6 5 */                  0x1c, 0x17, 0x1e, 0x1f, 0x20, 0x21, 0x23, 0x22,
        /* 18: = 9 7 - 8 0 ] O */                  0x2e, 0x26, 0x24, 0x2d, 0x25, 0x27, 0x30, 0x12,
        /* 20: U [ I P Return L J Quote */         0x18, 0x2f, 0x0c, 0x13, 0x28, 0x0f, 0x0d, 0x34,
        /* 28: K ; Backslash , / N M . */          0x0e, 0x33, 0x31, 0x36, 0x38, 0x11, 0x10, 0x37,
        /* 30: Tab Space Grave Delete - Esc R⌘ ⌘ */ 0x2b, 0x2c, 0x35, 0x2a,    0, 0x29, 0xe7, 0xe3,
        /* 38: Shift Caps Opt Ctrl R⇧ R⌥ R⌃ Fn */  0xe1, 0x39, 0xe2, 0xe0, 0xe5, 0xe6, 0xe4,    0,
        /* 40: F17 KP. - KP* - KP+ - KPClear */    0x6c, 0x63,    0, 0x55,    0, 0x57,    0, 0x53,
        /* 48: Vol+ Vol- Mute KP/ KPEnter - KP- F18 */ 0,    0,    0, 0x54, 0x58,    0, 0x56, 0x6d,
        /* 50: F19 KP= KP0 KP1 KP2 KP3 KP4 KP5 */  0x6e, 0x67, 0x62, 0x59, 0x5a, 0x5b, 0x5c, 0x5d,
        /* 58: KP6 KP7 F20 KP8 KP9 Yen Ro KP, */   0x5e, 0x5f, 0x6f, 0x60, 0x61, 0x89, 0x87, 0x85,
        /* 60: F5 F6 F7 F3 F8 F9 Eisu F11 */       0x3e, 0x3f, 0x40, 0x3c, 0x41, 0x42, 0x91, 0x44,
        /* 68: Kana F13 F16 F14 - F10 Menu F12 */  0x90, 0x68, 0x6b, 0x69,    0, 0x43, 0x65, 0x45,
        /* 70: - F15 Help Home PgUp Del F4 End */     0, 0x6a, 0x49, 0x4a, 0x4b, 0x4c, 0x3d, 0x4d,
        /* 78: F2 PgDn F1 Left Right Down Up - */  0x3b, 0x4e, 0x3a, 0x50, 0x4f, 0x51, 0x52,    0,
    };
    if (geometry == KeyboardType::iso) {
        // macOS exchanges the virtual codes for the two physical ISO positions.
        if (code == 0x0a) return 0x35;  // left of 1
        if (code == 0x32) return 0x64;  // right of left Shift
    }
    return code < usages.size() ? usages[code] : 0;
}

class alignas(std::uint16_t) KeyboardReport {
public:
    explicit KeyboardReport(KeyboardType geometry) : geometry_(geometry) {}

    const sdk::keyboard_input& report() const { return report_; }
    void reset() { report_ = {}; }

    // down means the physical position is held, including for Caps Lock.
    // A repeated down, or release of an absent key, leaves the report unchanged.
    KeyUpdate update(std::uint16_t code, bool down) {
        const auto usage = keyboard_usage(code, geometry_);
        if (usage == 0) return KeyUpdate::unsupported;
        if (usage >= 0xe0 && usage <= 0xe7) {
            const auto modifier = static_cast<sdk::modifier>(1u << (usage - 0xe0));
            if (report_.modifiers.exists(modifier) == down) return KeyUpdate::unchanged;
            if (down) report_.modifiers.insert(modifier);
            else report_.modifiers.erase(modifier);
            return KeyUpdate::changed;
        }

        if (report_.keys.exists(usage) == down) return KeyUpdate::unchanged;
        if (down) {
            report_.keys.insert(usage);
            if (!report_.keys.exists(usage)) return KeyUpdate::report_full;
        } else {
            report_.keys.erase(usage);
        }
        return KeyUpdate::changed;
    }

private:
    // The SDK's packed v8.9.0 report has three bytes before its uint16_t key
    // array. Placing its first byte at offset 1 aligns SDK key iteration.
    KeyboardType geometry_;
    sdk::keyboard_input report_;
};

} // namespace tb::hid
