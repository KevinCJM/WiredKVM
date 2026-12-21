// Controller and cable-only companion share a tray shell. Only USB1 captures input.
#ifndef _WIN32_WINNT
#define _WIN32_WINNT 0x0A00
#endif
#ifndef WINVER
#define WINVER 0x0A00
#endif
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <shellapi.h>
#include <string>
#include <array>
#include "InputDesktop.hpp"
#include "TargetPaste.hpp"
#ifdef WK_CABLE_TARGET
constexpr bool cableTarget = true;
#else
constexpr bool cableTarget = false;
#endif

extern "C" bool wk_clipboard_ready();

namespace {
constexpr UINT kTrayEvent = WM_APP + 101;
constexpr UINT kTrayId = 61;
constexpr UINT kRaw = 1015;
constexpr UINT kTargetMac = 1002;

constexpr UINT kLeft = 1011;
constexpr UINT kRight = 1012;
constexpr UINT kSpeedFirst = 1020;
constexpr UINT kAutoReturn = 1040;
constexpr UINT kAutoConnect = 1041;
constexpr UINT kQuit = 1051;
constexpr auto kClassName = L"WiredKVMTrayWindowV1";
constexpr std::array<double, 5> kSpeeds{0.75, 1.0, 1.25, 1.5, 2.0};

struct Settings {
    int target = 1;
    bool left = false;
    int speed = 1;
    bool autoReturn = true;
    bool autoConnect = true;
    bool raw = false;
};
Settings config;
std::wstring settingsPath;
NOTIFYICONDATAW icon{};
HWND window = nullptr;
UINT taskbarCreated = 0;

std::wstring configurePath() {
    wchar_t path[MAX_PATH]{};
    DWORD length = GetEnvironmentVariableW(L"APPDATA", path, MAX_PATH);
    if (!length || length >= MAX_PATH)
        return L"";
    std::wstring dir = std::wstring(path) + L"\\WiredKVM";
    CreateDirectoryW(dir.c_str(), nullptr);
    return dir + L"\\settings.ini";
}

int readInt(const wchar_t *key, int fallback) {
    return settingsPath.empty() ? fallback
                                : static_cast<int>(GetPrivateProfileIntW(L"WiredKVM", key, fallback,
                                                                         settingsPath.c_str()));
}

void writeInt(const wchar_t *key, int value) {
    if (settingsPath.empty())
        return;
    const std::wstring number = std::to_wstring(value);
    WritePrivateProfileStringW(L"WiredKVM", key, number.c_str(), settingsPath.c_str());
}

void load() {
    settingsPath = configurePath();
    config.target = 1;
    if (config.target < 0 || config.target > 2)
        config.target = 0;
    config.left = readInt(L"left", 0) != 0;
    config.speed = readInt(L"speed", 1);
    if (config.speed < 0 || config.speed >= static_cast<int>(kSpeeds.size()))
        config.speed = 1;
    config.autoReturn = readInt(L"autoReturn", 1) != 0;
    config.autoConnect = readInt(L"autoConnect", 1) != 0;
    config.raw = readInt(L"raw", 0) != 0;
}

void save() {
    writeInt(L"target", config.target);
    writeInt(L"left", config.left);
    writeInt(L"speed", config.speed);
    writeInt(L"autoReturn", config.autoReturn ? 1 : 0);
    writeInt(L"autoConnect", config.autoConnect ? 1 : 0);
    writeInt(L"raw", config.raw ? 1 : 0);
}

void appendChecked(HMENU menu, UINT id, const wchar_t *text, bool checked) {
    AppendMenuW(menu, MF_STRING | (checked ? MF_CHECKED : 0), id, text);
}

HMENU buildMenu() {
    HMENU top = CreatePopupMenu();
    AppendMenuW(top, MF_STRING | MF_GRAYED, 0,
                wk_clipboard_ready() ? L"有线剪贴板已连接" : L"等待对端剪贴板");
    if (cableTarget) {
        AppendMenuW(top, MF_STRING, kQuit, L"结束 WiredKVM 临时会话");
        return top;
    }
    HMENU position = CreatePopupMenu();
    appendChecked(position, kLeft, L"左侧", config.left);
    appendChecked(position, kRight, L"右侧", !config.left);
    HMENU speed = CreatePopupMenu();
    const wchar_t *names[] = {L"0.75×", L"1.00×", L"1.25×", L"1.50×", L"2.00×"};
    for (size_t i = 0; i < kSpeeds.size(); ++i)
        appendChecked(speed, kSpeedFirst + static_cast<UINT>(i), names[i],
                      config.speed == static_cast<int>(i));

    AppendMenuW(top, MF_STRING | MF_GRAYED, 0,
                wk_online() ? L"Mac 已连接" : L"等待 USB1 主控和 USB2 被控");
    AppendMenuW(top, MF_SEPARATOR, 0, nullptr);
    AppendMenuW(top, MF_STRING | MF_GRAYED, kTargetMac, L"被控系统：Mac");
    AppendMenuW(top, MF_POPUP, reinterpret_cast<UINT_PTR>(position), L"被控机位置");
    AppendMenuW(top, MF_POPUP, reinterpret_cast<UINT_PTR>(speed), L"鼠标灵敏度");
    appendChecked(top, kAutoReturn, L"从屏幕边缘自动返回", config.autoReturn);
    appendChecked(top, kAutoConnect, L"启用插入后键鼠控制", config.autoConnect);
    AppendMenuW(top, MF_SEPARATOR, 0, nullptr);
    appendChecked(top, kRaw, L"按目标原样发送快捷键", config.raw);
    AppendMenuW(top, MF_STRING, kQuit, L"退出");
    return top;
}

void showMenu() {
    if (!window)
        return;
    POINT p{};
    GetCursorPos(&p);
    HMENU menu = buildMenu();
    SetForegroundWindow(window);
    TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN, p.x, p.y, 0, window,
                   nullptr);
    PostMessageW(window, WM_NULL, 0, 0);
    DestroyMenu(menu);
}

LRESULT CALLBACK wndProc(HWND hwnd, UINT msg, WPARAM w, LPARAM l) {
    if (taskbarCreated && msg == taskbarCreated && icon.hWnd) {
        Shell_NotifyIconW(NIM_ADD, &icon);
        return 0;
    }
    if (msg == kTrayEvent) {
        if (l == WM_RBUTTONUP || l == WM_LBUTTONUP || l == WM_CONTEXTMENU)
            showMenu();
        return 0;
    }
    if (msg == WM_COMMAND) {
        const UINT id = LOWORD(w);
        if (id == kQuit) {
            DestroyWindow(hwnd);
            return 0;
        }
        if (cableTarget)
            return 0;
        if (input::remote())
            input::leave(true);
        if (id == kLeft)
            config.left = true;
        else if (id == kRight)
            config.left = false;
        else if (id >= kSpeedFirst && id < kSpeedFirst + kSpeeds.size())
            config.speed = int(id - kSpeedFirst);
        else if (id == kAutoReturn)
            config.autoReturn = !config.autoReturn;
        else if (id == kAutoConnect)
            config.autoConnect = !config.autoConnect;
        else if (id == kRaw)
            config.raw = !config.raw;
        input::left = config.left;
        input::autoReturn = config.autoReturn;
        input::speed = kSpeeds[config.speed];
        input::raw = config.raw;
        input::enabled = config.autoConnect;
        save();
        return 0;
    }
    if (cableTarget && msg == WM_WTSSESSION_CHANGE) {
        if (w == WTS_SESSION_LOCK || w == WTS_SESSION_LOGOFF || w == WTS_CONSOLE_DISCONNECT || w == WTS_REMOTE_DISCONNECT)
            target_focus::availability(false, true);
        if (w == WTS_SESSION_UNLOCK || w == WTS_SESSION_LOGON || w == WTS_CONSOLE_CONNECT || w == WTS_REMOTE_CONNECT)
            target_focus::availability(false, false);
    }
    if (cableTarget && msg == WM_POWERBROADCAST) {
        if (w == PBT_APMSUSPEND) target_focus::availability(true, true);
        if (w == PBT_APMRESUMEAUTOMATIC || w == PBT_APMRESUMESUSPEND || w == PBT_APMRESUMECRITICAL)
            target_focus::availability(true, false);
    }
    if (msg == WM_WTSSESSION_CHANGE && !cableTarget) {
        input::sessionChange(w);
        return 0;
    }
    if (msg == WM_POWERBROADCAST && !cableTarget) {
        if (w == PBT_APMSUSPEND)
            input::powerChange(true);
        if (w == PBT_APMRESUMEAUTOMATIC || w == PBT_APMRESUMESUSPEND || w == PBT_APMRESUMECRITICAL)
            input::powerChange(false);
        return TRUE;
    }
    if (msg == WM_TIMER && !cableTarget) {
        input::tick();
        return 0;
    }
    if (msg == WM_ENDSESSION && w && !cableTarget)
        input::leave(false);
    if (msg == WM_DESTROY) {
        if (cableTarget) { target_focus::stop(); WTSUnRegisterSessionNotification(hwnd); }
        if (!cableTarget) {
            KillTimer(hwnd, 1);
            input::uninstall();
            WTSUnRegisterSessionNotification(hwnd);
        }
        wk_stop();
        Shell_NotifyIconW(NIM_DELETE, &icon);
        PostQuitMessage(0);
        return 0;
    }
    return DefWindowProcW(hwnd, msg, w, l);
}
} // namespace

extern "C" bool wk_controller_attached();
// Per-user login task. Wait for this hardware before starting a tray session.
// The temporary program on USB2 never enters this branch.
static int watchController() {
    HANDLE one = CreateMutexW(nullptr, FALSE, L"Local\\WiredKVM-Controller-Watcher");
    if (!one || GetLastError() == ERROR_ALREADY_EXISTS) {
        if (one)
            CloseHandle(one);
        return 0;
    }
    wchar_t exe[32768];
    DWORD size = GetModuleFileNameW(nullptr, exe, 32768);
    if (!size || size == 32768) {
        CloseHandle(one);
        return 1;
    }
    for (;;) {
        HANDLE live = OpenMutexW(SYNCHRONIZE, FALSE, L"Local\\WiredKVM-Controller");
        if (live) {
            CloseHandle(live);
            Sleep(1000);
            continue;
        }
        if (wk_controller_attached()) {
            STARTUPINFOW startup{};
            startup.cb = sizeof(startup);
            PROCESS_INFORMATION process{};
            if (CreateProcessW(exe, nullptr, nullptr, nullptr, FALSE, 0, nullptr, nullptr, &startup,
                               &process)) {
                CloseHandle(process.hThread);
                WaitForSingleObject(process.hProcess, INFINITE);
                CloseHandle(process.hProcess);
            }
        }
        Sleep(1000);
    }
}
int WINAPI wWinMain(HINSTANCE instance, HINSTANCE, PWSTR args, int) {
    if (!cableTarget && args && std::wstring(args) == L"--watch")
        return watchController();
    const HANDLE unique = CreateMutexW(
        nullptr, TRUE, cableTarget ? L"Local\\WiredKVM-Target" : L"Local\\WiredKVM-Controller");
    if (!unique) return 1;
    if (GetLastError() == ERROR_ALREADY_EXISTS) {
        CloseHandle(unique);
        return 0;
    }
    if (!cableTarget)
        load();
    taskbarCreated = RegisterWindowMessageW(L"TaskbarCreated");
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    WNDCLASSW type{};
    type.lpfnWndProc = wndProc;
    type.hInstance = instance;
    type.lpszClassName = kClassName;
    if (!RegisterClassW(&type))
        return 1;
    window = CreateWindowExW(0, kClassName, L"WiredKVM", WS_OVERLAPPEDWINDOW, 0, 0, 0, 0, nullptr,
                             nullptr, instance, nullptr);
    if (!window)
        return 2;
    if (cableTarget && WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION)) target_focus::start();
    if (!wk_start(cableTarget))
        return 3;
    if (!cableTarget) {
        input::left = config.left;
        input::speed = kSpeeds[config.speed];
        input::autoReturn = config.autoReturn;
        input::raw = config.raw;
        input::enabled = config.autoConnect;
        if (!WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION) || !input::install()) {
            MessageBoxW(window, L"无法启用本次登录的键鼠捕获。", L"WiredKVM", MB_ICONERROR);
            wk_stop();
            return 4;
        }
        SetTimer(window, 1, 30, nullptr);
    }
    icon.cbSize = sizeof(icon);
    icon.hWnd = window;
    icon.uID = kTrayId;
    icon.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    icon.uCallbackMessage = kTrayEvent;
    icon.hIcon = LoadIconW(nullptr, IDI_APPLICATION);
    lstrcpynW(icon.szTip, cableTarget ? L"WiredKVM 临时连接" : L"WiredKVM Windows 主控",
              ARRAYSIZE(icon.szTip));
    Shell_NotifyIconW(NIM_ADD, &icon);
    MSG msg{};
    while (GetMessageW(&msg, nullptr, 0, 0) > 0) {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    if (unique) {
        ReleaseMutex(unique);
        CloseHandle(unique);
    }
    return static_cast<int>(msg.wParam);
}
