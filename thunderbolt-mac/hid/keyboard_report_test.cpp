#include "keyboard_report.hpp"

#ifdef NDEBUG
#error Run these report checks with assertions enabled.
#endif
#include <cassert>

using tb::hid::KeyboardReport;
using tb::hid::KeyboardType;
using tb::hid::KeyUpdate;
using tb::hid::keyboard_usage;

static void typing_and_chords() {
    KeyboardReport keyboard(KeyboardType::ansi);
    const auto& report = keyboard.report();
    assert(reinterpret_cast<std::uintptr_t>(&report.keys) % alignof(std::uint16_t) == 0);
    assert(report.keys.empty() && report.modifiers.empty());
    assert(keyboard.update(0x38, true) == KeyUpdate::changed); // Left Shift
    assert(keyboard.update(0x00, true) == KeyUpdate::changed); // A
    assert(report.keys.count() == 1 && report.keys.exists(0x04));
    assert(report.modifiers.get_raw_value() == 0x02);
    const auto held = report;
    assert(keyboard.update(0x00, true) == KeyUpdate::unchanged);
    assert(report == held);
    assert(keyboard.update(0x30, true) == KeyUpdate::changed); // Tab overlaps A
    assert(keyboard.update(0x00, false) == KeyUpdate::changed);
    assert(report.keys.count() == 1 && report.keys.exists(0x2b));
    assert(keyboard.update(0x00, false) == KeyUpdate::unchanged);
    assert(keyboard.update(0x30, false) == KeyUpdate::changed);
    assert(keyboard.update(0x38, false) == KeyUpdate::changed);
    assert(report.keys.empty() && report.modifiers.empty());

    for (int press = 0; press < 2; ++press) {
        assert(keyboard.update(0x39, true) == KeyUpdate::changed); // physical Caps Lock
        assert(report.keys.exists(0x39) && report.modifiers.empty());
        assert(keyboard.update(0x39, false) == KeyUpdate::changed);
        assert(report.keys.empty() && report.modifiers.empty());
    }
}

static void side_modifiers_and_reset() {
    KeyboardReport keyboard(KeyboardType::ansi);
    constexpr std::array<std::uint16_t, 8> modifiers = {
        0x3b, 0x38, 0x3a, 0x37, 0x3e, 0x3c, 0x3d, 0x36,
    };
    for (std::size_t i = 0; i < modifiers.size(); ++i) {
        assert(keyboard.update(modifiers[i], true) == KeyUpdate::changed);
        assert(keyboard.update(modifiers[i], true) == KeyUpdate::unchanged);
        assert(keyboard.report().modifiers.get_raw_value() == (1u << (i + 1)) - 1);
    }
    assert(keyboard.report().keys.empty());
    assert(keyboard.update(0x3b, false) == KeyUpdate::changed); // release only left Ctrl
    assert(keyboard.report().modifiers.get_raw_value() == 0xfe);
    assert(keyboard.update(0x24, true) == KeyUpdate::changed);
    keyboard.reset();
    assert(keyboard.report() == tb::hid::sdk::keyboard_input{});
    assert(keyboard.update(0x3e, false) == KeyUpdate::unchanged);
    assert(keyboard.update(0x24, false) == KeyUpdate::unchanged);
    assert(keyboard.update(0x7b, true) == KeyUpdate::changed);
    assert(keyboard.report().keys.exists(0x50)); // Left arrow
}

static void layouts_and_unsupported_keys() {
    static_assert(keyboard_usage(0x32, KeyboardType::ansi) == 0x35);
    static_assert(keyboard_usage(0x0a, KeyboardType::iso) == 0x35);
    static_assert(keyboard_usage(0x32, KeyboardType::iso) == 0x64);
    static_assert(keyboard_usage(0x5d, KeyboardType::jis) == 0x89); // Yen
    static_assert(keyboard_usage(0x5e, KeyboardType::jis) == 0x87); // Ro
    static_assert(keyboard_usage(0x5f, KeyboardType::jis) == 0x85); // Keypad comma
    static_assert(keyboard_usage(0x66, KeyboardType::jis) == 0x91); // Eisu
    static_assert(keyboard_usage(0x68, KeyboardType::jis) == 0x90); // Kana
    static_assert(keyboard_usage(0x4c, KeyboardType::ansi) == 0x58); // Keypad Enter
    static_assert(keyboard_usage(0x75, KeyboardType::ansi) == 0x4c); // Forward Delete
    static_assert(keyboard_usage(0x5a, KeyboardType::ansi) == 0x6f); // F20

    KeyboardReport keyboard(KeyboardType::jis);
    assert(keyboard.update(0x68, true) == KeyUpdate::changed);
    const auto held = keyboard.report();
    for (auto code : {0x3f, 0x48, 0x49, 0x4a, 0x7f, 0x80, 0x100, 0xffff}) {
        assert(keyboard.update(code, true) == KeyUpdate::unsupported);
        assert(keyboard.update(code, false) == KeyUpdate::unsupported);
    }
    assert(keyboard.report() == held);
    assert(keyboard.update(0x68, false) == KeyUpdate::changed);
    assert(keyboard.report().keys.empty());
}

static void full_report() {
    KeyboardReport keyboard(KeyboardType::ansi);
    // 00..20 contains 32 distinct standard keys and one ISO-only position.
    for (std::uint16_t code = 0; code <= 0x20; ++code) {
        if (code != 0x0a) assert(keyboard.update(code, true) == KeyUpdate::changed);
    }
    assert(keyboard.report().keys.count() == 32);
    const auto held = keyboard.report();
    assert(keyboard.update(0x21, true) == KeyUpdate::report_full);
    assert(keyboard.report() == held);
    assert(keyboard.update(0x21, false) == KeyUpdate::unchanged);
    assert(keyboard.update(0x37, true) == KeyUpdate::changed); // modifier has its own bits
    assert(keyboard.update(0x00, false) == KeyUpdate::changed);
    assert(keyboard.update(0x21, true) == KeyUpdate::changed);
    assert(keyboard.report().keys.exists(0x2f));
    keyboard.reset();
    assert(keyboard.report() == tb::hid::sdk::keyboard_input{});
}

int main() {
    typing_and_chords();
    side_modifiers_and_reset();
    layouts_and_unsupported_keys();
    full_report();
}
