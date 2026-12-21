#pragma once

#include "keyboard_report.hpp"
#include <Carbon/Carbon.h>
#include <CoreGraphics/CGEventTypes.h>
#include <IOKit/hidsystem/IOLLEvent.h>

namespace tb::hid {

// Converts the key fields of a Book encodeEvent row into an in-memory report.
// The destination keyboard handles key repeat while a usage remains held.
inline KeyUpdate update_from_quartz(KeyboardReport& keyboard, std::uint16_t code,
                                    CGEventType type, CGEventFlags flags, bool autorepeat) {
    if (type == kCGEventKeyDown || type == kCGEventKeyUp) {
        if (autorepeat) return KeyUpdate::unchanged;
        return keyboard.update(code, type == kCGEventKeyDown);
    }
    if (type != kCGEventFlagsChanged || autorepeat) return KeyUpdate::unsupported;

    // Caps Lock flags describe a latch. They cannot identify a physical press
    // or release, and the destination's Caps Lock state may be different.
    struct Pair {
        std::uint16_t left, right;
        CGEventFlags aggregate, left_side, right_side;
    };
    constexpr Pair pairs[] = {
        {kVK_Shift, kVK_RightShift, kCGEventFlagMaskShift, NX_DEVICELSHIFTKEYMASK, NX_DEVICERSHIFTKEYMASK},
        {kVK_Control, kVK_RightControl, kCGEventFlagMaskControl, NX_DEVICELCTLKEYMASK, NX_DEVICERCTLKEYMASK},
        {kVK_Option, kVK_RightOption, kCGEventFlagMaskAlternate, NX_DEVICELALTKEYMASK, NX_DEVICERALTKEYMASK},
        {kVK_Command, kVK_RightCommand, kCGEventFlagMaskCommand, NX_DEVICELCMDKEYMASK, NX_DEVICERCMDKEYMASK},
    };
    for (const auto& pair : pairs) {
        if (code != pair.left && code != pair.right) continue;
        const bool group_down = (flags & pair.aggregate) != 0;
        const auto sides = flags & (pair.left_side | pair.right_side);
        // A single aggregate bit cannot distinguish releasing left Shift while
        // right Shift is held from pressing left Shift. Leave the report intact.
        if (group_down != (sides != 0)) return KeyUpdate::ambiguous_modifiers;
        const auto left = keyboard.update(pair.left, (sides & pair.left_side) != 0);
        const auto right = keyboard.update(pair.right, (sides & pair.right_side) != 0);
        return left == KeyUpdate::changed || right == KeyUpdate::changed
            ? KeyUpdate::changed : KeyUpdate::unchanged;
    }
    return KeyUpdate::unsupported;
}

} // namespace tb::hid
