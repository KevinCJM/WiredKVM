// Minimal declarations for the isolated low-level callback fixture on Unix.
// Compile tests/windows_input_hooks.cpp with -Itests/win32_input_stub.
// Production Windows builds always include the Windows SDK instead.
#pragma once
#include <cstdint>
#include <cwchar>

#define WINAPI
#define CALLBACK
#define _wcsicmp wcscasecmp
using WORD = uint16_t;
using SHORT = int16_t;
using DWORD = uint32_t;
using UINT = uint32_t;
using ULONGLONG = uint64_t;
using ULONG_PTR = uintptr_t;
using WPARAM = uintptr_t;
using LPARAM = intptr_t;
using LRESULT = intptr_t;
using BOOL = int;
using HHOOK = void *;
using HWND = void *;
using HDESK = void *;
using HMONITOR = void *;
struct POINT { long x, y; };
using LPPOINT = POINT *;
struct RECT { long left, top, right, bottom; };
struct KBDLLHOOKSTRUCT { DWORD vkCode, scanCode, flags, time; ULONG_PTR dwExtraInfo; };
struct MSLLHOOKSTRUCT { POINT pt; DWORD mouseData, flags, time; ULONG_PTR dwExtraInfo; };
struct MONITORINFO { DWORD cbSize; RECT rcMonitor; };
struct KEYBDINPUT { WORD wVk; ULONG_PTR dwExtraInfo; DWORD dwFlags; };
struct INPUT { DWORD type; KEYBDINPUT ki; };

enum { FALSE, TRUE };
enum { HC_ACTION = 0, INPUT_KEYBOARD = 1, KEYEVENTF_KEYUP = 2,
       WH_KEYBOARD_LL = 13, WH_MOUSE_LL = 14, DESKTOP_READOBJECTS = 1, UOI_NAME = 2,
       MONITOR_DEFAULTTONULL = 0, MONITOR_DEFAULTTONEAREST = 2 };
enum { VK_LBUTTON = 1, VK_RBUTTON = 2, VK_MBUTTON = 4, VK_XBUTTON1 = 5, VK_XBUTTON2 = 6,
       VK_SHIFT = 16, VK_CONTROL = 17, VK_MENU = 18, VK_ESCAPE = 27, VK_LWIN = 91, VK_RWIN = 92,
       VK_LCONTROL = 162, VK_RCONTROL = 163, VK_LMENU = 164 };
enum { WM_KEYDOWN = 0x100, WM_KEYUP, WM_SYSKEYDOWN = 0x104, WM_SYSKEYUP,
       LLKHF_UP = 128, LLKHF_EXTENDED = 1, LLKHF_INJECTED = 16, LLMHF_INJECTED = 1,
       WM_MOUSEMOVE = 0x200, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN = 0x204, WM_RBUTTONUP,
       WM_MBUTTONDOWN = 0x207, WM_MBUTTONUP, WM_MOUSEWHEEL = 0x20a, WM_XBUTTONDOWN, WM_XBUTTONUP,
       WM_MOUSEHWHEEL = 0x20e, XBUTTON1 = 1 };
constexpr int HIWORD(DWORD x) { return x >> 16; }
constexpr DWORD MAKELONG(WORD lo, WORD hi) { return (DWORD(hi) << 16) | lo; }
inline int MulDiv(int a, int b, int c) { return int((int64_t(a) * b) / c); }
inline void *GetModuleHandleW(const wchar_t *) { return nullptr; }
HMONITOR MonitorFromPoint(POINT, DWORD);
