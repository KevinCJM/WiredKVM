#pragma once
#include <algorithm>
#include <array>
#include <cstdint>

namespace wk::wininput {
// Windows scan set 1 -> physical Keyboard/Keypad HID usage. Extended keypad,
// navigation and left/right modifiers must be distinguished before mapping.
inline unsigned usage(unsigned scan, bool ext, unsigned vk) {
    if (vk == 0x13)
        return 0x48;
    if (vk == 0x2c)
        return 0x46;
    if (vk >= 0x7c && vk <= 0x87)
        return 0x68 + (vk - 0x7c); // VK_F13..VK_F24

    if (ext) {
        switch (scan) {
        case 0x1c:
            return 0x58;
        case 0x35:
            return 0x54;
        case 0x47:
            return 0x4a;
        case 0x48:
            return 0x52;
        case 0x49:
            return 0x4b;
        case 0x4b:
            return 0x50;
        case 0x4d:
            return 0x4f;
        case 0x4f:
            return 0x4d;
        case 0x50:
            return 0x51;
        case 0x51:
            return 0x4e;
        case 0x52:
            return 0x49;
        case 0x53:
            return 0x4c;
        case 0x5d:
            return 0x65;
        default:
            return 0;
        }
    }
    static constexpr unsigned char map[] = {
        0,  41, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 45, 46, 42, 43, 20, 26,  8,  21, 23, 28, 24,
        12, 18, 19, 47, 48, 40, 0,  4,  22, 7,  9,  10, 11, 13, 14, 15, 51, 52,  53, 0,  49, 29, 27,
        6,  25, 5,  17, 16, 54, 55, 56, 0,  85, 0,  44, 57, 58, 59, 60, 61, 62,  63, 64, 65, 66, 67,
        83, 71, 95, 96, 97, 86, 92, 93, 94, 87, 89, 90, 91, 98, 99, 0,  0,  100, 68, 69};
    return scan < sizeof(map) ? map[scan] : 0;
}
inline unsigned modifier(unsigned scan, bool ext) {
    if (scan == 0x1d)
        return ext ? 16 : 1;
    if (scan == 0x2a && !ext)
        return 2;
    if (scan == 0x36 && !ext)
        return 32;
    if (scan == 0x38)
        return ext ? 64 : 4;
    if (ext && scan == 0x5b)
        return 8;
    if (ext && scan == 0x5c)
        return 128;
    return 0;
}

// Preserve subpixel/high-resolution motion independently on each axis.
// Integrating each individual 1-pixel delta with truncation stalls at 0.75x.
struct Motion {
    double remainder[2]{};
    int consume(int axis, int delta, double scale) {
        double exact = remainder[axis] + double(delta) * scale;
        int whole = static_cast<int>(exact);
        remainder[axis] = exact - whole;
        return whole;
    }
};
struct Wheel {
    int remainder[2]{};
    int consume(int axis, int16_t delta) {
        remainder[axis] += delta;
        int ticks = remainder[axis] / 120;
        remainder[axis] %= 120;
        return ticks;
    }
};
inline bool clipModifier(unsigned mask, bool native) {
    return native ? (mask == 8 || mask == 128) : (mask == 1 || mask == 16);
}
inline bool returnChord(unsigned usage, unsigned mask) {
    return usage == 0x29 && (mask & 0x11) && (mask & 0x44);
}
struct Position {
    long x, y;
};
struct AnchorDelta {
    int x, y;
    bool repin;
};
inline AnchorDelta motionFromAnchor(Position anchor, Position committed, Position proposed) {
    bool repin = committed.x != anchor.x || committed.y != anchor.y;
    // When Windows already committed this event, the anchor remains its origin.
    // An unrelated move of the system cursor instead establishes a new origin.
    bool foreign = repin && (committed.x != proposed.x || committed.y != proposed.y);
    auto origin = foreign ? committed : anchor;
    return {static_cast<int>(proposed.x - origin.x), static_cast<int>(proposed.y - origin.y), repin};
}
inline bool wantsEdge(bool left, long x, long dx, long minX, long maxX) {
    return left ? (dx < 0 && x <= minX + 2) : (dx > 0 && x >= maxX - 3);
}
// A key or mouse button already sent down only on the other computer
// must not produce a local repeat or an unmatched up following handoff.
struct RemotePresses {
    std::array<bool, 256> keys{}, returning{};
    unsigned mouse = 0, returnMouse = 0;
    void key(unsigned vk, bool down) {
        if (vk < keys.size())
            keys[vk] = down;
    }
    void leave(bool localDesktop) {
        if (localDesktop) {
            for (unsigned i = 0; i < keys.size(); ++i)
                returning[i] = returning[i] || keys[i];
            returnMouse |= mouse;
        } else {
            returning.fill(false);
            returnMouse = 0;
        }
        keys.fill(false);
        mouse = 0;
    }
    bool consumeKey(unsigned vk, bool up) {
        if (vk >= returning.size() || !returning[vk])
            return false;
        if (up)
            returning[vk] = false;
        return true;
    }
    bool consumeButton(unsigned bit, bool up) {
        if (!(returnMouse & bit))
            return false;
        if (up)
            returnMouse &= ~bit;
        return true;
    }
};
} // namespace wk::wininput
