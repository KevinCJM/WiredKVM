// Isolated Win32 callback replay. No system hooks, input injection or USB I/O.
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <wtsapi32.h>
#include <algorithm>
#include <cassert>
#include <set>
#include <vector>
#include <iostream>
#include "../native/wk_protocol.hpp"

namespace fake {
ULONGLONG clock = 100;
POINT cursor{500, 400};
bool ctrl = false, online = true, reject = false;
int cuts = 0, copies = 0, pastes = 0, releases = 0, side = 0;
using Callback = LRESULT (CALLBACK *)(int, WPARAM, LPARAM);
Callback keyCallback{};
bool failMouse = false;
unsigned nextHandle = 0;
std::set<HHOOK> hooks;
HHOOK hook(int type, Callback proc, void *, DWORD) {
    if (type == WH_MOUSE_LL && failMouse)
        return nullptr;
    auto handle = reinterpret_cast<HHOOK>(static_cast<uintptr_t>(++nextHandle));
    hooks.insert(handle);
    if (type == WH_KEYBOARD_LL)
        keyCallback = proc;
    return handle;
}
BOOL unhook(HHOOK h) { return static_cast<BOOL>(hooks.erase(h)); }
HDESK desktop(DWORD, BOOL, DWORD) { return reinterpret_cast<HDESK>(1); }
BOOL desktopInfo(HDESK, int, wchar_t *name, DWORD, DWORD *count) {
    constexpr wchar_t desktopName[] = L"Default";
    std::copy(desktopName, desktopName + 8, name);
    *count = sizeof(desktopName);
    return TRUE;
}
BOOL closeDesktop(HDESK) { return TRUE; }
UINT sendInput(UINT, INPUT *, int) { std::abort(); } // this fixture never injects system input
auto monitor(POINT p, DWORD fallback) -> decltype(MonitorFromPoint(p, fallback)) {
    if (fallback == MONITOR_DEFAULTTONULL && (p.x < 0 || p.x >= 1000))
        return nullptr;
    return reinterpret_cast<decltype(MonitorFromPoint(p, fallback))>(1);
}
BOOL monitorInfo(decltype(MonitorFromPoint(POINT{}, 0)), MONITORINFO *info) {
    info->rcMonitor = {0, 0, 1000, 800};
    return TRUE;
}
std::vector<wk::Event> events;
BOOL WINAPI warp(int x, int y) {
    cursor = {x, y};
    return TRUE;
}
BOOL WINAPI readCursor(LPPOINT p) {
    *p = cursor;
    return TRUE;
}
SHORT WINAPI asyncKey(int key) { return key == VK_CONTROL && ctrl ? static_cast<SHORT>(0x8000) : 0; }
ULONGLONG WINAPI ticks() { return clock; }
LRESULT WINAPI next(HHOOK, int, WPARAM, LPARAM) { return 23; }
HWND WINAPI focus() { return nullptr; }
DWORD WINAPI revision() { return 19; }
} // namespace fake
#define SetCursorPos fake::warp
#define GetCursorPos fake::readCursor
#define GetAsyncKeyState fake::asyncKey
#define GetTickCount64 fake::ticks
#define CallNextHookEx fake::next
#define GetForegroundWindow fake::focus
#define GetClipboardSequenceNumber fake::revision
#define SetWindowsHookExW fake::hook
#define UnhookWindowsHookEx fake::unhook
#define OpenInputDesktop fake::desktop
#define GetUserObjectInformationW fake::desktopInfo
#define CloseDesktop fake::closeDesktop
#define MonitorFromPoint fake::monitor
#define GetMonitorInfoW fake::monitorInfo
#define SendInput fake::sendInput
#include "../windows/InputDesktop.hpp"
#undef GetCursorPos
#undef SetCursorPos
#undef GetAsyncKeyState
#undef GetTickCount64
#undef CallNextHookEx
#undef GetForegroundWindow
#undef GetClipboardSequenceNumber
#undef SetWindowsHookExW
#undef UnhookWindowsHookEx
#undef OpenInputDesktop
#undef GetUserObjectInformationW
#undef CloseDesktop
#undef MonitorFromPoint
#undef GetMonitorInfoW
#undef SendInput

extern "C" {
bool wk_start(bool) { return true; }
void wk_stop() {}
bool wk_online() { return fake::online; }
void wk_release() { ++fake::releases; }
bool wk_input(unsigned char k, int a, int b) {
    if (fake::reject)
        return false;
    fake::events.push_back({static_cast<char>(k), a, b});
    return true;
}
void wk_context(unsigned char side) { fake::side = side; }
void wk_select(bool cut) {
    if (cut)
        ++fake::cuts;
    else
        ++fake::copies;
}
bool wk_paste(size_t, unsigned) { ++fake::pastes; return true; }
void wk_cancel() {}
int wk_poll(size_t, unsigned) { return -1; }
}

LRESULT key(WORD vk, WORD scan, bool up = false, DWORD flags = 0) {
    KBDLLHOOKSTRUCT event{};
    event.vkCode = vk;
    event.scanCode = scan;
    event.flags = flags | (up ? LLKHF_UP : 0);
    return input::keyboard(HC_ACTION, up ? WM_KEYUP : WM_KEYDOWN, reinterpret_cast<LPARAM>(&event));
}
LRESULT mouse(WPARAM type, POINT point, DWORD data = 0) {
    MSLLHOOKSTRUCT event{};
    event.pt = point;
    event.mouseData = data;
    return input::pointing(HC_ACTION, type, reinterpret_cast<LPARAM>(&event));
}
void enter() {
    input::bounds = {0, 0, 1000, 800};
    input::anchor = {500, 400};
    fake::cursor = input::anchor;
    input::pointer.emplace(wk::DesktopPointerConfig{1000, 800, true}, false);
    input::pointer->enter(5000);
    fake::side = 1;
}
void at(size_t i, char kind, int a, int b = 0) {
    const auto &e = fake::events.at(i);
    assert(e.kind == kind && e.a == a && e.b == b);
}
int main() {
    assert(input::install() && fake::hooks.size() == 2);
    input::lastTick = fake::clock;
    input::desktopReady = input::enabled = true;
    fake::ctrl = true;
    assert(key('C', 0x2e) == 23 && key('C', 0x2e) == 23 && fake::copies == 1);
    assert(key('C', 0x2e, true) == 23);
    assert(key('V', 0x2f) == 1 && key('V', 0x2f, true) == 1); // one cross-host paste
    assert(key('X', 0x2d) == 23 && key('X', 0x2d, true) == 23 && fake::cuts == 1);
    assert(fake::events.empty());
    fake::ctrl = false;

    // With a non-US layout, semantic remote copy emits macOS Command+C,
    // while sending shortcuts raw continues to use the physical HID usage.
    enter();
    assert(key(VK_LCONTROL, 0x1d) == 1 && key('C', 0x25) == 1);
    size_t n = fake::events.size();
    at(n - 3, 'T', 6, 1);
    at(n - 2, 'T', 6, 0);
    assert(key(VK_LCONTROL, 0x1d, true) == 1 && key('C', 0x25, true) == 1);
    assert(fake::events.size() == n + 1);
    input::raw = true;
    assert(key('C', 0x25) == 1 && key('C', 0x25, true) == 1);
    at(n + 1, 'T', 14, 1);
    at(n + 2, 'T', 14, 0);
    input::raw = false;
    input::leave(false);
    fake::events.clear();
    fake::clock += 600;
    input::lastTick = fake::clock;

    // Repeat and release of an intercepted V, including after Ctrl goes up,
    // must permit a second paste and an immediate edge crossing.
    fake::ctrl = true;
    assert(key('V', 0x2f) == 1 && key('V', 0x2f) == 1 && fake::pastes == 2);
    fake::ctrl = false;
    assert(key('V', 0x2f, true) == 1);
    assert(mouse(WM_MOUSEMOVE, {950, 100}) == 23);
    assert(mouse(WM_MOUSEMOVE, {999, 100}) == 1 && input::remote());
    input::leave(true);
    fake::events.clear();

    // Logical letters move with the user's layout. A layout change between
    // down and up still releases the same physical key.
    fake::ctrl = true;
    assert(key('C', 0x25) == 23 && key('C', 0x25, true) == 23 && fake::copies == 3);
    assert(key('V', 0x25) == 1 && key('K', 0x25, true) == 1 && fake::pastes == 3);
    assert(key('K', 0x2f) == 23 && key('K', 0x2f, true) == 23 && fake::pastes == 3);
    fake::ctrl = false;

    enter();
    assert(key(VK_RCONTROL, 0x1d, false, LLKHF_EXTENDED) == 1);
    assert(key('C', 0x2e) == 1 && key('C', 0x2e) == 1 && key('C', 0x2e, true) == 1);
    assert(fake::events.size() == 5 && fake::copies == 4);
    at(0, 'U', 16);
    at(1, 'U', 8);
    at(2, 'T', 6, 1);
    at(3, 'T', 6, 0);
    at(4, 'U', 16);
    assert(key(VK_RCONTROL, 0x1d, true, LLKHF_EXTENDED) == 1);
    at(5, 'U', 0);
    assert(key('A', 0x1e) == 1 && key('A', 0x1e) == 1);
    at(6, 'T', 4, 1);
    assert(key('A', 0x1e, true) == 1);
    at(7, 'T', 4, 0);
    assert(mouse(WM_MOUSEWHEEL, fake::cursor, MAKELONG(0, 60)) == 1);
    assert(mouse(WM_MOUSEHWHEEL, fake::cursor, MAKELONG(0, 120)) == 1);
    at(8, 'W', 0, 1);
    assert(mouse(WM_MOUSEWHEEL, fake::cursor, MAKELONG(0, 60)) == 1);
    at(9, 'W', 1);
    assert(mouse(WM_LBUTTONDOWN, fake::cursor) == 1);
    at(10, 'B', 1);
    assert(mouse(WM_MOUSEMOVE, {400, 400}) == 1 && input::remote());
    assert(mouse(WM_LBUTTONUP, fake::cursor) == 1);
    assert(mouse(WM_MOUSEMOVE, {450, 400}) == 1 && !input::remote() && fake::side == 0);

    enter();
    assert(key('B', 0x30) == 1);
    int released = fake::releases;
    fake::reject = true;
    assert(key('A', 0x1e) == 1 && !input::remote() && fake::releases == released + 1);
    fake::online = false;
    assert(key('B', 0x30) == 1 && key('B', 0x30, true) == 1 && key('A', 0x1e, true) == 1);
    assert(key('B', 0x30) == 23 && key('B', 0x30, true) == 23);
    fake::online = true;
    fake::reject = false;

    enter();
    assert(key(VK_LCONTROL, 0x1d) == 1 && key(VK_LMENU, 0x38) == 1);
    assert(key(VK_ESCAPE, 1) == 1 && !input::remote());
    assert(key(VK_ESCAPE, 1, true) == 1 && key(VK_LCONTROL, 0x1d, true) == 1 &&
           key(VK_LMENU, 0x38, true) == 1);
    enter();
    fake::clock += 1100;
    assert(key('Z', 0x2c) == 23 && !input::remote()); // UI thread resumed after a long stall
    input::lastTick = fake::clock;
    enter();
    input::sessionChange(WTS_SESSION_LOCK);
    assert(!input::remote() && key('V', 0x2f) == 23 && input::sessionLocked);
    input::sessionChange(WTS_SESSION_UNLOCK);
    assert(!input::sessionLocked && !input::desktopReady); // fresh desktop check required

    // Windows can remove only one callback without notifying the owner.
    // A normal renewal preserves an active route. An incomplete old pair or
    // failed replacement releases it, and the timer retries without USB input.
    fake::clock += 30;
    input::tick();
    enter();
    auto tickFor = [](unsigned ms) {
        while (ms) {
            auto step = std::min(ms, 30u);
            fake::clock += step;
            input::tick();
            ms -= step;
        }
    };
    HHOOK previousKeys = input::keys;
    auto previousCallback = fake::keyCallback;
    tickFor(2100);
    assert(input::remote() && input::keys != previousKeys && fake::hooks.size() == 2);
    KBDLLHOOKSTRUCT oldEvent{};
    oldEvent.vkCode = 'Z'; oldEvent.scanCode = 0x2c;
    auto eventCount = fake::events.size();
    assert(previousCallback(HC_ACTION, WM_KEYDOWN, reinterpret_cast<LPARAM>(&oldEvent)) == 23);
    assert(fake::events.size() == eventCount);
    fake::hooks.erase(input::keys);
    tickFor(2100);
    assert(!input::remote() && fake::hooks.size() == 2 && input::allowed());
    enter();
    fake::failMouse = true;
    tickFor(2100);
    assert(!input::remote() && fake::hooks.empty() && !input::allowed());
    assert(key('C', 0x2e) == 23);
    fake::failMouse = false;
    tickFor(1100);
    assert(input::allowed() && fake::hooks.size() == 2);
    enter();
    auto healthy = input::keys;
    fake::clock += 1200;
    input::tick();
    assert(!input::remote() && input::keys != healthy && input::allowed());
    input::uninstall();
    assert(fake::hooks.empty());
    std::cout << "WINDOWS_INPUT_HOOKS_PASS isolated_callbacks_no_device\n";
}
