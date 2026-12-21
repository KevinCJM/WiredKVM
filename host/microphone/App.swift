import AVFoundation
import AppKit

@main enum WiredKVMMicrophone {
    static func main() {
        let app = NSApplication.shared
        let delegate = MicrophoneMenu()
        app.setActivationPolicy(.accessory)
        app.delegate = delegate
        withExtendedLifetime(delegate) { app.run() }
    }
}
final class MicrophoneMenu: NSObject, NSApplicationDelegate {
    private var tray: NSStatusItem!
    private let state = NSMenuItem(title: "共享已关闭", action: nil, keyEquivalent: "")
    private let stats = NSMenuItem(title: "尚无音频会话", action: nil, keyEquivalent: "")
    private var toggle: NSMenuItem!
    private var listeners: [(NotificationCenter, NSObjectProtocol)] = []
    private let key = "MicrophoneSharingEnabledV1"
    private var enabled = false, requesting = false
    private lazy var session = MicrophoneSession(
        changed: { [weak self] value in
            self?.state.title = value
            self?.tray.button?.title = value.hasPrefix("正在向 mini 共享") ? "麦克风 ●" : "麦克风"
            self?.tray.button?.toolTip = "WiredKVM · " + value
        }, stats: { [weak self] value in self?.stats.title = value })

    func applicationDidFinishLaunching(_ notification: Notification) {
        enabled = UserDefaults.standard.bool(forKey: key)
        tray = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        tray.button?.title = "麦克风"
        let menu = NSMenu()
        menu.addItem(state)
        menu.addItem(stats)
        menu.addItem(.separator())
        toggle = menu.addItem(withTitle: "", action: #selector(toggleSharing), keyEquivalent: "")
        toggle.target = self
        menu.addItem(.separator())
        let quit = menu.addItem(withTitle: "退出麦克风共享", action: #selector(closeApp), keyEquivalent: "")
        quit.target = self
        tray.menu = menu
        updateButton()
        let ws = NSWorkspace.shared.notificationCenter
        observe(ws, NSWorkspace.willSleepNotification) { [weak self] in self?.session.sleep(true) }
        observe(ws, NSWorkspace.didWakeNotification) { [weak self] in self?.session.sleep(false) }
        let distributed = DistributedNotificationCenter.default()
        observe(distributed, Notification.Name("com.apple.screenIsLocked")) { [weak self] in
            self?.session.lock(true)
        }
        observe(distributed, Notification.Name("com.apple.screenIsUnlocked")) { [weak self] in
            self?.session.lock(false)
        }
        session.start(enabled: enabled)
    }
    private func observe(_ center: NotificationCenter, _ name: Notification.Name, _ body: @escaping () -> Void) {
        listeners.append((center, center.addObserver(forName: name, object: nil, queue: .main) { _ in body() }))
    }
    private func updateButton() {
        toggle.title = enabled ? "暂停共享" : "启用麦克风共享…"
    }
    private func setSharing(_ value: Bool) {
        enabled = value
        UserDefaults.standard.set(value, forKey: key)
        updateButton()
        session.share(value)
    }
    @objc private func toggleSharing() {
        guard !requesting else { return }
        if enabled {
            setSharing(false)
            return
        }
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: setSharing(true)
        case .notDetermined:
            requesting = true
            AVCaptureDevice.requestAccess(for: .audio) { [weak self] granted in
                DispatchQueue.main.async {
                    guard let self else { return }
                    self.requesting = false
                    if granted { self.setSharing(true) } else { self.permissionHelp() }
                }
            }
        default: permissionHelp()
        }
    }
    private func permissionHelp() {
        let a = NSAlert()
        a.messageText = "需要麦克风权限"
        a.informativeText = "请在「系统设置 → 隐私与安全性 → 麦克风」允许 WiredKVM 麦克风，然后再次启用共享。"
        a.runModal()
    }
    @objc private func closeApp() {
        setSharing(false)
        NSApplication.shared.terminate(nil)
    }
    func applicationWillTerminate(_ note: Notification) {
        for (center, observer) in listeners { center.removeObserver(observer) }
        session.close()
    }
}
