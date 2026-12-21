#include "../windows/WinInputRules.hpp"
#include "../native/desktop_pointer.hpp"
#include <cassert>
#include <iostream>

int main() {
    using namespace wk::wininput;
    // The same set-1 scan can identify a different key under E0.
    assert(usage(0x1c, false, 0) == 0x28 && usage(0x1c, true, 0) == 0x58);
    assert(usage(0x53, false, 0) == 0x63 && usage(0x53, true, 0) == 0x4c);
    assert(usage(0x48, false, 0) == 0x60 && usage(0x48, true, 0) == 0x52);
    assert(usage(0x56, false, 0) == 0x64 && usage(0x7f, true, 0) == 0);
    assert(usage(0x45, false, 0x13) == 0x48 && usage(0x37, true, 0x2c) == 0x46);
    assert(usage(0, false, 0x7c) == 0x68 && usage(0, false, 0x87) == 0x73);
    assert(usage(0x2e, false, 0) == 6 && usage(0x2d, false, 0) == 27 && usage(0x2f, false, 0) == 25);
    assert(modifier(0x1d, false) == 1 && modifier(0x1d, true) == 16);
    assert(modifier(0x2a, false) == 2 && modifier(0x36, false) == 32);
    assert(modifier(0x38, false) == 4 && modifier(0x38, true) == 64);
    assert(modifier(0x5b, true) == 8 && modifier(0x5c, true) == 128);
    for (unsigned m = 0; m <= 255; ++m) {
        assert(clipModifier(m, true) == (m == 8 || m == 128));
        assert(clipModifier(m, false) == (m == 1 || m == 16));
        assert(returnChord(0x29, m) == (bool(m & 0x11) && bool(m & 0x44)));
        assert(!returnChord(0x28, m));
    }
    wk::Event event{};
    assert(wk::valid({'U', 255, 0}) && !wk::valid({'U', 256, 0}));
    assert(!wk::parse_capture_line("O 2 0", event));
    assert(wk::parse_capture_line("U 240 0", event) && event.kind == 'U' && event.a == 240);
    // A suppressed move leaves the cursor anchored. Some APIs report the new
    // point already committed; either order has to produce the same delta.
    Position anchor{960, 540};
    auto delta = motionFromAnchor(anchor, anchor, {963, 537});
    assert(delta.x == 3 && delta.y == -3 && !delta.repin);
    delta = motionFromAnchor(anchor, {963, 537}, {963, 537});
    assert(delta.x == 3 && delta.y == -3 && delta.repin);
    delta = motionFromAnchor(anchor, {100, 90}, {104, 91});
    assert(delta.x == 4 && delta.y == 1 && delta.repin);
    Motion motion;
    int x = 0, y = 0;
    for (int n = 0; n < 120; ++n) {
        x += motion.consume(0, 1, 0.75);
        y += motion.consume(1, -1, 1.25);
    }
    assert(x == 90 && y == -150);
    Wheel wheel;
    assert(wheel.consume(0, -30) == 0 && wheel.consume(1, 90) == 0);
    assert(wheel.consume(0, -90) == -1 && wheel.consume(1, 30) == 1);
    assert(wheel.consume(0, 60) == 0 && wheel.consume(0, -60) == 0 && wheel.consume(0, 240) == 2);
    assert(wantsEdge(false, -1, 2, -1920, 0) && !wantsEdge(false, -1, -2, -1920, 0));
    assert(wantsEdge(true, -1920, -1, -1920, 0) && !wantsEdge(true, -1917, -1, -1920, 0));
    for (bool left : {false, true}) {
        wk::DesktopPointer device({1920, 1080, true}, left);
        device.enter(6173);
        int out = left ? 1 : -1;
        assert(device.report().a == (left ? 32767 : 0));
        assert(!device.move(120 * out, 0, true)); // drag selection across the edge
        assert(!device.move(47 * out, 0, false));
        assert(!device.move(out, 0, true)); // pressing a button clears the return budget
        assert(!device.move(47 * out, 0, false));
        assert(device.move(out, 0, false));
    }
    RemotePresses presses;
    presses.key(0x41, true);
    presses.key(0xa5, true);
    presses.mouse = 1 | 8;
    presses.leave(true);
    assert(presses.consumeKey(0x41, false) && presses.consumeKey(0x41, true));
    assert(!presses.consumeKey(0x41, false) && !presses.consumeKey(0x43, true));
    assert(presses.consumeButton(1, true) && !presses.consumeButton(1, true));
    assert(!presses.consumeButton(4, false) && presses.consumeButton(8, false));
    presses.leave(false); // keyboard belongs to the secure desktop
    assert(!presses.consumeKey(0xa5, false) && !presses.consumeButton(8, true));
    std::cout << "WINDOWS_INPUT_RULES_PASS mappings shortcuts anchor wheel edges release\n";
}
