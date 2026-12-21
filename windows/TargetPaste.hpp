#pragma once
#include <windows.h>
#include <cstdint>

// Target UI thread observes focus changes. The USB worker can read a token,
// never an HWND over the wire. A switch away and back invalidates old tokens.
namespace target_focus {
inline SRWLOCK lock = SRWLOCK_INIT;
inline uint64_t generation = 1;
inline HWND lastTop = nullptr, lastFocus = nullptr;
inline HWINEVENTHOOK foregroundHook{}, focusHook{};
inline bool enabled = false, sleeping = false, locked = false;

inline void invalidate() {
    AcquireSRWLockExclusive(&lock);
    ++generation;
    ReleaseSRWLockExclusive(&lock);
}
inline void CALLBACK changed(HWINEVENTHOOK, DWORD event, HWND hwnd, LONG, LONG, DWORD, DWORD) {
    if (event == EVENT_SYSTEM_FOREGROUND ||
        (hwnd && GetAncestor(hwnd, GA_ROOT) == GetForegroundWindow()))
        invalidate();
}
inline void start() {
    foregroundHook = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, nullptr, changed, 0, 0, WINEVENT_OUTOFCONTEXT);
    focusHook = SetWinEventHook(EVENT_OBJECT_FOCUS, EVENT_OBJECT_FOCUS, nullptr, changed, 0, 0, WINEVENT_OUTOFCONTEXT);
    AcquireSRWLockExclusive(&lock);
    enabled = foregroundHook && focusHook;
    ReleaseSRWLockExclusive(&lock);
}
inline void stop() {
    AcquireSRWLockExclusive(&lock);
    enabled = false;
    ++generation;
    ReleaseSRWLockExclusive(&lock);
    if (focusHook) UnhookWinEvent(focusHook);
    if (foregroundHook) UnhookWinEvent(foregroundHook);
}
inline void availability(bool power, bool blocked) {
    AcquireSRWLockExclusive(&lock);
    (power ? sleeping : locked) = blocked;
    ++generation;
    ReleaseSRWLockExclusive(&lock);
}
inline uint64_t sample() {
    HWND top = GetForegroundWindow();
    GUITHREADINFO gui{sizeof(GUITHREADINFO)};
    auto thread = top ? GetWindowThreadProcessId(top, nullptr) : 0;
    if (!thread || !GetGUIThreadInfo(thread, &gui) || gui.hwndActive != top || !gui.hwndFocus ||
        gui.flags & (GUI_INMENUMODE | GUI_INMOVESIZE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE) ||
        !input::onInteractiveDesktop()) return 0;
    AcquireSRWLockExclusive(&lock);
    if (top != lastTop || gui.hwndFocus != lastFocus) {
        ++generation; lastTop = top; lastFocus = gui.hwndFocus;
    }
    uint64_t token = enabled && !locked && !sleeping ? generation : 0;
    ReleaseSRWLockExclusive(&lock);
    return token;
}
}
extern "C" uint64_t wk_target_focus() { return target_focus::sample(); }
extern "C" bool wk_target_paste(uint64_t token, uint32_t revision) {
    if (!token || !input::plainReplayModifiers()) return false;
    INPUT keys[4]{};
    const WORD vk[] = {VK_LCONTROL, 'V', 'V', VK_LCONTROL};
    for (int i=0; i<4; ++i) {
        keys[i].type = INPUT_KEYBOARD; keys[i].ki.wVk = vk[i];
        keys[i].ki.dwFlags = i >= 2 ? KEYEVENTF_KEYUP : 0;
        keys[i].ki.dwExtraInfo = input::replayMarker;
    }
    bool ctrl = (GetAsyncKeyState(VK_CONTROL) & 0x8000) != 0;
    if (wk_target_focus() != token || GetClipboardSequenceNumber() != revision) return false;
    auto count = ctrl ? 2u : 4u;
    INPUT *first = keys + (ctrl ? 1 : 0);
    auto sent = SendInput(count, first, sizeof(INPUT));
    if (sent == count) return true;
    if (sent != 0) {
        // Release only synthesized downs accepted before a partial write.
        INPUT releases[2]{};
        UINT n = 0;
        if (sent == (ctrl ? 1u : 2u)) releases[n++] = keys[2];
        if (!ctrl) releases[n++] = keys[3];
        if (n) SendInput(n, releases, sizeof(INPUT));
    }
    return false;
}
