#pragma once
#include <windows.h>
#include <wtsapi32.h>
#include "../native/desktop_pointer.hpp"
#include "WinInputRules.hpp"
#include <array>
#include <optional>
#include <algorithm>

extern "C" {
bool wk_start(bool target);
void wk_stop();
bool wk_online();
void wk_release();
bool wk_input(unsigned char kind, int a, int b);
void wk_context(unsigned char side);
void wk_select(bool cut);
bool wk_paste(size_t foreground, unsigned revision);
void wk_cancel();
int wk_poll(size_t foreground, unsigned revision);
}

namespace input {
constexpr ULONG_PTR replayMarker = 0x574b4350;
inline bool left = false, autoReturn = true, raw = false, enabled = false, desktopReady = false;
inline double speed = 1.0;
inline std::optional<wk::DesktopPointer> pointer;
inline POINT anchor{}, previous{};
inline RECT bounds{};
inline bool havePrevious = false;
inline unsigned buttons = 0, modifiers = 0;
inline wk::wininput::Wheel wheel;
inline wk::wininput::Motion motion;
inline wk::wininput::RemotePresses presses;
inline bool sessionLocked = false, suspended = false, internalWarp = false;
inline bool insideRequired = false;
enum class KeyState { up, down, swallowed };
// Keep the physical identity for the whole press even if the layout changes.
// Scan-less keys occupy a separate range indexed by their virtual key.
inline std::array<KeyState, 768> held{};
inline ULONGLONG rearmAfter = 0;
inline ULONGLONG lastTick = 0;
inline bool availableLastTick = false;
inline HHOOK keys = nullptr, mouse = nullptr;
inline bool hookGeneration = false;
inline ULONGLONG nextHookRenewal = 0;
inline bool renewHooks();
inline HWND foreground = nullptr;
inline bool remote() { return pointer && pointer->active(); }
inline bool allowed() { return keys && mouse && enabled && desktopReady && !sessionLocked && !suspended && wk_online(); }
inline bool warp(POINT p) {
    internalWarp = true;
    bool ok = SetCursorPos(p.x, p.y) != FALSE;
    internalWarp = false;
    return ok;
}
inline size_t focus() { return reinterpret_cast<size_t>(GetForegroundWindow()); }
inline void leave(bool restore) {
    wk_cancel();
    wk_release();
    std::optional<POINT> localCursor;
    if (remote() && restore) {
        int y = bounds.top + MulDiv(pointer->y_fraction(), bounds.bottom - bounds.top - 1, 10000);
        localCursor = POINT{left ? bounds.left + 12 : bounds.right - 13, y};
    }
    presses.leave(restore);
    pointer.reset();
    buttons = modifiers = 0;
    held.fill(KeyState::up);
    wheel = {};
    motion = {};
    havePrevious = false;
    insideRequired = true;
    rearmAfter = GetTickCount64() + 500;
    wk_context(0);
    if (localCursor)
        warp(*localCursor);
}
inline bool send(wk::Event e) {
    if (wk_input(static_cast<unsigned char>(e.kind), e.a, e.b))
        return true;
    if (remote())
        leave(desktopReady && !sessionLocked && !suspended);
    return false;
}
inline void sessionChange(WPARAM reason) {
    switch (reason) {
    case WTS_SESSION_LOCK:
    case WTS_SESSION_LOGOFF:
    case WTS_CONSOLE_DISCONNECT:
    case WTS_REMOTE_DISCONNECT:
        sessionLocked = true;
        break;
    case WTS_SESSION_UNLOCK:
    case WTS_SESSION_LOGON:
    case WTS_CONSOLE_CONNECT:
    case WTS_REMOTE_CONNECT:
        sessionLocked = false;
        break;
    default:
        return;
    }
    desktopReady = false;
    leave(false);
}
inline void powerChange(bool sleeping) {
    suspended = sleeping;
    desktopReady = false;
    leave(false);
}
inline bool onInteractiveDesktop() {
    HDESK desk = OpenInputDesktop(0, FALSE, DESKTOP_READOBJECTS);
    if (!desk)
        return false;
    wchar_t name[128]{};
    DWORD count = 0;
    bool ok = GetUserObjectInformationW(desk, UOI_NAME, name, sizeof(name), &count) &&
              !_wcsicmp(name, L"Default");
    CloseDesktop(desk);
    return ok;
}
inline bool physicalButtonOrModifier() {
    const int blocked[] = {VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2,
                           VK_CONTROL, VK_SHIFT,   VK_MENU,    VK_LWIN,     VK_RWIN};
    for (int k : blocked)
        if (GetAsyncKeyState(k) & 0x8000)
            return true;
    return false;
}
inline void localPaste() {
    INPUT events[4]{};
    bool ctrl = (GetAsyncKeyState(VK_CONTROL) & 0x8000) != 0;
    const WORD codes[] = {VK_CONTROL, 'V', 'V', VK_CONTROL};
    for (int i = 0; i < 4; ++i) {
        events[i].type = INPUT_KEYBOARD;
        events[i].ki.wVk = codes[i];
        events[i].ki.dwExtraInfo = replayMarker;
        events[i].ki.dwFlags = i >= 2 ? KEYEVENTF_KEYUP : 0;
    }
    if (ctrl)
        SendInput(2, &events[1], sizeof(INPUT));
    else
        SendInput(4, events, sizeof(INPUT));
}
inline bool plainReplayModifiers() {
    for (int k : {VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN})
        if (GetAsyncKeyState(k) & 0x8000)
            return false;
    return true;
}
inline void remotePaste() {
    if (send({'U', 8, 0}) && send({'T', 25, 1}) && send({'T', 25, 0}))
        send({'U', static_cast<int>(modifiers), 0});
}
inline unsigned logicalClipboardKey(DWORD vk) {
    switch (vk) {
    case 'C': return 6;
    case 'V': return 25;
    case 'X': return 27;
    default: return 0;
    }
}
inline bool routeReady() {
    // A delayed UI thread may miss the desktop or device transition. Release
    // the old route before handling queued input, even if the next tick is late.
    bool ready = allowed() && lastTick && GetTickCount64() - lastTick <= 1000;
    if (!ready && remote())
        leave(desktopReady && !sessionLocked && !suspended);
    return ready;
}
inline void tick() {
    auto nowTick = GetTickCount64();
    bool stalled = lastTick && nowTick - lastTick > 1000;
    lastTick = nowTick;
    desktopReady = !sessionLocked && !suspended && onInteractiveDesktop();
    // A timed-out low-level hook can disappear with no notification. Replace
    // both as a pair, also when the OS timeout was shorter than our stall limit.
    if (desktopReady && enabled && wk_online() && (stalled || nowTick >= nextHookRenewal)) {
        if (stalled)
            leave(false);
        renewHooks();
    }
    bool ready = allowed();
    if ((!ready && availableLastTick) || (remote() && stalled))
        leave(desktopReady);
    availableLastTick = ready;
    if (!ready)
        return;
    HWND now = GetForegroundWindow();
    if (foreground != now) {
        wk_cancel();
        wk_context(remote() ? 1 : 0);
        foreground = now;
    }
    int dest = wk_poll(reinterpret_cast<size_t>(now), GetClipboardSequenceNumber());
    if (dest == 0 && !remote() && enabled && now && now == GetForegroundWindow() &&
        plainReplayModifiers())
        localPaste();
    if (dest == 1 && remote() && allowed() && (!modifiers || wk::wininput::clipModifier(modifiers, raw)))
        remotePaste();
}
inline LRESULT CALLBACK keyboard(int code, WPARAM w, LPARAM l) {
    if (code != HC_ACTION)
        return CallNextHookEx(nullptr, code, w, l);
    const auto &e = *reinterpret_cast<KBDLLHOOKSTRUCT *>(l);
    if (e.dwExtraInfo == replayMarker || (e.flags & LLKHF_INJECTED))
        return CallNextHookEx(nullptr, code, w, l);
    bool up = (w == WM_KEYUP || w == WM_SYSKEYUP);
    bool ext = (e.flags & LLKHF_EXTENDED) != 0;
    unsigned bit = wk::wininput::modifier(e.scanCode, ext);
    bool ready = routeReady();
    bool local = !remote();
    if (local && presses.consumeKey(e.vkCode, up))
        return 1;
    if (!ready)
        return CallNextHookEx(nullptr, code, w, l);
    if (!local)
        presses.key(e.vkCode, !up);
    if (bit && !local) {
        unsigned before = modifiers;
        if (up)
            modifiers &= ~bit;
        else
            modifiers |= bit;
        if (before != modifiers)
            send({'U', static_cast<int>(modifiers), 0});
        return 1;
    }
    unsigned key = wk::wininput::usage(e.scanCode, ext, e.vkCode);
    unsigned press = e.scanCode > 0 && e.scanCode < 256
                         ? e.scanCode + (ext ? 256u : 0u)
                         : 512u + (e.vkCode & 255u);
    auto &state = held[press];
    KeyState before = state;
    if (up)
        state = KeyState::up;
    if (before == KeyState::swallowed)
        return 1;
    bool repeat = before == KeyState::down;
    if (!up)
        state = KeyState::down;
    // In native target mode only physical HID usages describe remote keys.
    // In all other modes Windows has already mapped the active keyboard layout.
    unsigned shortcut = !local && raw ? key : logicalClipboardKey(e.vkCode);
    bool clipboardKey = shortcut == 6 || shortcut == 27 || shortcut == 25;
    bool localPlainCtrl = (GetAsyncKeyState(VK_CONTROL) & 0x8000) &&
                          !(GetAsyncKeyState(VK_SHIFT) & 0x8000) &&
                          !(GetAsyncKeyState(VK_MENU) & 0x8000) &&
                          !(GetAsyncKeyState(VK_LWIN) & 0x8000) && !(GetAsyncKeyState(VK_RWIN) & 0x8000);
    bool clipChord = local ? localPlainCtrl : wk::wininput::clipModifier(modifiers, raw);
    if (!local && !up && wk::wininput::returnChord(key, modifiers)) {
        leave(true);
        return 1;
    }
    if (!up && !bit && !repeat && (!clipChord || !clipboardKey))
        wk_cancel();
    if (clipChord && !up && !repeat) {
        if (shortcut == 6 || shortcut == 27)
            wk_select(shortcut == 27);
        else if (shortcut == 25 && wk_paste(focus(), GetClipboardSequenceNumber())) {
            state = KeyState::swallowed;
            return 1;
        }
    }
    if (local)
        return CallNextHookEx(nullptr, code, w, l);
    if (clipChord && !raw && clipboardKey) {
        if (!repeat && !up) {
            state = KeyState::swallowed;
            if (send({'U', 8, 0}) && send({'T', static_cast<int>(shortcut), 1}) &&
                send({'T', static_cast<int>(shortcut), 0}))
                send({'U', static_cast<int>(modifiers), 0});
        }
    } else if (key && (up || !repeat))
        send({'T', static_cast<int>(key), up ? 0 : 1}); // destination owns typematic repeat
    return 1;
}
inline unsigned buttonBit(WPARAM w, DWORD data) {
    switch (w) {
    case WM_LBUTTONDOWN:
    case WM_LBUTTONUP:
        return 1;
    case WM_RBUTTONDOWN:
    case WM_RBUTTONUP:
        return 2;
    case WM_MBUTTONDOWN:
    case WM_MBUTTONUP:
        return 4;
    case WM_XBUTTONDOWN:
    case WM_XBUTTONUP:
        return HIWORD(data) == XBUTTON1 ? 8 : 16;
    default:
        return 0;
    }
}
inline bool buttonDown(WPARAM w) {
    return w == WM_LBUTTONDOWN || w == WM_RBUTTONDOWN || w == WM_MBUTTONDOWN || w == WM_XBUTTONDOWN;
}
inline LRESULT CALLBACK pointing(int code, WPARAM w, LPARAM l) {
    if (code != HC_ACTION)
        return CallNextHookEx(nullptr, code, w, l);
    const auto &e = *reinterpret_cast<MSLLHOOKSTRUCT *>(l);
    if (internalWarp || (e.flags & LLMHF_INJECTED))
        return CallNextHookEx(nullptr, code, w, l);
    bool ready = routeReady();
    unsigned bit = buttonBit(w, e.mouseData);
    if (!remote() && bit && presses.consumeButton(bit, !buttonDown(w)))
        return 1;
    if (!ready)
        return CallNextHookEx(nullptr, code, w, l);
    if (!remote()) {
        if (w != WM_MOUSEMOVE) {
            if (w != WM_MOUSEWHEEL && w != WM_MOUSEHWHEEL)
                wk_cancel();
            return CallNextHookEx(nullptr, code, w, l);
        }
        const int dx = havePrevious ? e.pt.x - previous.x : 0;
        previous = e.pt;
        havePrevious = true;
        MONITORINFO monitor{};
        monitor.cbSize = sizeof(monitor);
        if (GetTickCount64() < rearmAfter ||
            !GetMonitorInfoW(MonitorFromPoint(e.pt, MONITOR_DEFAULTTONEAREST), &monitor))
            return CallNextHookEx(nullptr, code, w, l);
        auto b = monitor.rcMonitor;
        if (insideRequired) {
            if (e.pt.x >= b.left + 5 && e.pt.x < b.right - 5)
                insideRequired = false;
            return CallNextHookEx(nullptr, code, w, l);
        }
        POINT outside{left ? b.left - 1 : b.right, e.pt.y};
        if (!wk::wininput::wantsEdge(left, e.pt.x, dx, b.left, b.right) ||
            MonitorFromPoint(outside, MONITOR_DEFAULTTONULL) || physicalButtonOrModifier() ||
            std::any_of(held.begin(), held.end(), [](KeyState key) { return key != KeyState::up; }))
            return CallNextHookEx(nullptr, code, w, l);
        bounds = b;
        int width = b.right - b.left, height = b.bottom - b.top;
        if (width < 320 || height < 320 || width > 16384 || height > 16384)
            return CallNextHookEx(nullptr, code, w, l);
        pointer.emplace(wk::DesktopPointerConfig{width, height, autoReturn}, left);
        pointer->enter(std::clamp(MulDiv(e.pt.y - b.top, 10000, height - 1), 0, 10000));
        wk_context(1);
        anchor = {b.left + (b.right - b.left) / 2, b.top + (b.bottom - b.top) / 2};
        if (!warp(anchor)) {
            leave(true);
            return CallNextHookEx(nullptr, code, w, l);
        }
        send(pointer->report());
        return 1;
    }
    if (w == WM_MOUSEMOVE) {
        // Suppressing the low-level move keeps the real Windows cursor at anchor.
        // If another application moved it, re-pin before integrating deltas;
        // using two different origins would produce a remote pointer jump.
        POINT committed{};
        if (!GetCursorPos(&committed)) {
            leave(false);
            return CallNextHookEx(nullptr, code, w, l);
        }
        auto delta = wk::wininput::motionFromAnchor({anchor.x, anchor.y}, {committed.x, committed.y},
                                                    {e.pt.x, e.pt.y});
        if (delta.repin && !warp(anchor)) {
            leave(true);
            return CallNextHookEx(nullptr, code, w, l);
        }
        int dx = motion.consume(0, delta.x, speed), dy = motion.consume(1, delta.y, speed);
        if (pointer->move(dx, dy, buttons != 0)) {
            leave(true);
            return 1;
        }
        if (dx || dy)
            send(pointer->report());
        return 1;
    }
    if (w == WM_MOUSEWHEEL || w == WM_MOUSEHWHEEL) {
        int axis = w == WM_MOUSEHWHEEL;
        int step = wheel.consume(axis, static_cast<short>(HIWORD(e.mouseData)));
        while (step) {
            int packet = std::clamp(step, -127, 127);
            if (!send({'W', axis ? 0 : packet, axis ? packet : 0}))
                break;
            step -= packet;
        }
        return 1;
    }
    if (bit) {
        wk_cancel();
        if (buttonDown(w))
            buttons |= bit;
        else
            buttons &= ~bit;
        presses.mouse = buttons;
        send({'B', static_cast<int>(buttons), 0});
        return 1;
    }
    return CallNextHookEx(nullptr, code, w, l);
}
// The new pair is installed before retiring the old one. Both dispatch on
// this window's thread. Only one generation may consume an input event.
template<bool generation, LRESULT (CALLBACK *callback)(int, WPARAM, LPARAM)>
LRESULT CALLBACK dispatch(int code, WPARAM w, LPARAM l) {
    return generation == hookGeneration && keys && mouse
               ? callback(code, w, l) : CallNextHookEx(nullptr, code, w, l);
}
inline bool renewHooks() {
    bool next = !hookGeneration;
    auto module = GetModuleHandleW(nullptr);
    auto nextKeys = SetWindowsHookExW(WH_KEYBOARD_LL,
        next ? dispatch<true, keyboard> : dispatch<false, keyboard>, module, 0);
    auto nextMouse = nextKeys ? SetWindowsHookExW(WH_MOUSE_LL,
        next ? dispatch<true, pointing> : dispatch<false, pointing>, module, 0) : nullptr;
    auto oldKeys = keys, oldMouse = mouse;
    bool complete = nextKeys && nextMouse;
    hookGeneration = next;
    keys = complete ? nextKeys : nullptr;
    mouse = nextMouse;
    bool oldKeysRemoved = !oldKeys || UnhookWindowsHookEx(oldKeys);
    bool oldMouseRemoved = !oldMouse || UnhookWindowsHookEx(oldMouse);
    if (!complete && nextKeys)
        UnhookWindowsHookEx(nextKeys);
    // A missing member or a failed replacement means events may have been
    // lost. Return ownership to Windows before accepting a fresh edge entry.
    if (!oldKeysRemoved || !oldMouseRemoved || (!complete && (oldKeys || oldMouse)))
        leave(false);
    nextHookRenewal = GetTickCount64() + (complete ? 2000 : 1000);
    return complete;
}
inline bool install() {
    return renewHooks();
}
inline void uninstall() {
    leave(!sessionLocked && !suspended && onInteractiveDesktop());
    if (keys)
        UnhookWindowsHookEx(keys);
    if (mouse)
        UnhookWindowsHookEx(mouse);
    keys = mouse = nullptr;
}
} // namespace input
