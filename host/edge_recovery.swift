// Book-side help for a blocked handoff. No event tap or keyboard permission.
import AppKit
import Carbon.HIToolbox
import IOKit

private let chromeID = "com.google.Chrome"

private func unlockedDesktop() -> Bool {
    guard let session = CGSessionCopyCurrentDictionary() as? [String: Any],
          session[kCGSessionOnConsoleKey as String] as? Bool == true,
          session[kCGSessionLoginDoneKey as String] as? Bool == true,
          session[kCGSessionUserIDKey as String] as? UInt32 == getuid()
    else { return false }
    return session["CGSSessionScreenIsLocked"] as? Bool != true
}

private func boardConnected() -> Bool {
    guard let match = IOServiceMatching("IOUSBHostDevice") as NSMutableDictionary? else { return false }
    match[kIOPropertyMatchKey] = ["idVendor": 0x1a86, "idProduct": 0x4070,
                                  "USB Product Name": "WiredKVM Petros V467 Host"]
    let device = IOServiceGetMatchingService(kIOMainPortDefault, match)
    guard device != 0 else { return false }
    IOObjectRelease(device)
    return true
}

// Attribution may be unavailable. Only an exact current-console Chrome owner
// enables the optional browser action. Neither its PID nor any input is logged.
private func ownerPID(in sessions: [[String: Any]], uid: UInt32) -> pid_t? {
    let current = sessions.filter {
        $0["kCGSSessionOnConsoleKey"] as? Bool == true && $0["kCGSSessionUserIDKey"] as? UInt32 == uid
    }
    guard current.count == 1, let pid = current[0]["kCGSSessionSecureInputPID"] as? Int32,
          pid > 0 else { return nil }
    return pid
}

private func chromeOwner() -> NSRunningApplication? {
    let root = IORegistryGetRootEntry(kIOMainPortDefault)
    guard root != 0 else { return nil }
    defer { IOObjectRelease(root) }
    guard let users = IORegistryEntryCreateCFProperty(root, "IOConsoleUsers" as CFString, nil, 0)?
            .takeRetainedValue() as? [[String: Any]],
          let pid = ownerPID(in: users, uid: getuid()),
          let app = NSRunningApplication(processIdentifier: pid), app.bundleIdentifier == chromeID,
          !app.isTerminated else { return nil }
    return app
}

private struct EdgeAttempt {
    private var armed = false
    private var reachedAt: TimeInterval?
    mutating func observe(distance: CGFloat?, now: TimeInterval) -> Bool {
        guard let distance, distance >= 0 else { self = Self(); return false }
        if distance >= 32 { armed = true }
        guard armed, distance <= 4 else { reachedAt = nil; return false }
        guard let since = reachedAt else { reachedAt = now; return false }
        guard now - since >= 0.20 else { return false }
        self = Self()
        return true
    }
}

private final class PromptPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

private final class EdgeRecovery: NSObject {
    private var attempt = EdgeAttempt()
    private let onLeft = ProcessInfo.processInfo.environment["WK_TARGET_POSITION"] == "left"
    private var timer: Timer?
    private let panel = PromptPanel(contentRect: .zero, styleMask: [.titled, .nonactivatingPanel],
                                    backing: .buffered, defer: true)
    private let message = NSTextField(wrappingLabelWithString: "")
    private let openTab = NSButton(title: "打开 Chrome 空白页", target: nil, action: nil)
    private var expiresAt = 0.0
    private var retryAt = 0.0
    private var activeOwner: NSRunningApplication?

    func start() {
        panel.title = "WiredKVM · 跨屏已暂停"
        panel.level = .floating
        panel.hidesOnDeactivate = false
        panel.collectionBehavior = [.moveToActiveSpace, .fullScreenAuxiliary]
        panel.isReleasedWhenClosed = false
        panel.isMovable = false
        panel.setContentSize(NSSize(width: 344, height: 110))
        message.frame = NSRect(x: 16, y: 54, width: 312, height: 44)
        let dismiss = NSButton(title: "关闭", target: self, action: #selector(hidePrompt))
        dismiss.frame = NSRect(x: 260, y: 10, width: 70, height: 32)
        openTab.frame = NSRect(x: 12, y: 10, width: 175, height: 32)
        openTab.target = self
        openTab.action = #selector(recoverChrome)
        for view in [message, openTab, dismiss] as [NSView] { panel.contentView?.addSubview(view) }
        timer = Timer.scheduledTimer(withTimeInterval: 0.20, repeats: true) { [weak self] _ in self?.tick() }
        timer?.tolerance = 0.05
    }

    @objc private func hidePrompt() {
        panel.orderOut(nil)
        activeOwner = nil
        attempt = EdgeAttempt()
    }

    private func tick() {
        // Secure input alone is insufficient to show a panel. Require an unlocked
        // login, a newly approached main-display edge and the paired USB product.
        guard IsSecureEventInputEnabled(), unlockedDesktop(),
              let screen = NSScreen.screens.first else {
            if panel.isVisible { hidePrompt() }
            attempt = EdgeAttempt()
            return
        }
        let now = ProcessInfo.processInfo.systemUptime
        if panel.isVisible {
            if now >= expiresAt || !boardConnected() { hidePrompt(); return }
            let owner = chromeOwner()
            if owner != activeOwner { configure(for: owner) }
            return
        }
        let point = NSEvent.mouseLocation
        let frame = screen.frame
        let distance = onLeft ? point.x - frame.minX : frame.maxX - point.x
        guard attempt.observe(distance: frame.contains(point) ? distance : nil, now: now),
              now >= retryAt, NSEvent.pressedMouseButtons == 0, boardConnected() else { return }
        configure(for: chromeOwner())
        let area = screen.visibleFrame, size = panel.frame.size
        let x = onLeft ? area.minX + 44 : area.maxX - size.width - 44
        panel.setFrameOrigin(NSPoint(x: x, y: min(max(point.y - size.height / 2, area.minY),
                                                  area.maxY - size.height)))
        expiresAt = now + 14
        retryAt = now + 5
        panel.orderFrontRegardless()
    }

    private func configure(for owner: NSRunningApplication?) {
        activeOwner = owner
        openTab.isHidden = owner == nil
        message.stringValue = owner == nil
            ? "请先结束 Book 上的密码或安全输入，再从屏幕边缘进入 mini。"
            : "Chrome 正在保护键盘输入。打开空白页并返回访达后，可再次移入 mini。"
    }

    @objc private func recoverChrome() {
        guard panel.isVisible, unlockedDesktop(), IsSecureEventInputEnabled(), boardConnected(),
              let owner = activeOwner, !owner.isTerminated, chromeOwner() == owner,
              let appURL = owner.bundleURL else { hidePrompt(); return }
        hidePrompt()
        let options = NSWorkspace.OpenConfiguration()
        options.activates = true
        NSWorkspace.shared.open([URL(string: "about:blank")!], withApplicationAt: appURL,
                                configuration: options) { opened, error in
            // A failed launch leaves the normal edge hint available on retry.
            guard error == nil, opened == owner else { return }
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
                guard unlockedDesktop(), NSWorkspace.shared.frontmostApplication == owner,
                      let finder = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.finder").first
                else { return }
                _ = finder.activate(options: [])
            }
        }
    }
}

private func selfTest() {
    var gate = EdgeAttempt()
    precondition(!gate.observe(distance: 1, now: 0)) // already parked at the edge
    precondition(!gate.observe(distance: 40, now: 1))
    precondition(!gate.observe(distance: 1, now: 2))
    precondition(!gate.observe(distance: 7, now: 2.1)) // brief brush
    precondition(!gate.observe(distance: 1, now: 3))
    precondition(gate.observe(distance: 1, now: 3.5))
    precondition(!gate.observe(distance: 1, now: 4)) // no repeated prompt
    precondition(!gate.observe(distance: 40, now: 5))
    precondition(!gate.observe(distance: nil, now: 6)) // lock, release or other display
    precondition(!gate.observe(distance: 1, now: 7))
    precondition(!gate.observe(distance: 1, now: 8))
    var row: [String: Any] = ["kCGSSessionOnConsoleKey": true, "kCGSSessionUserIDKey": UInt32(501),
                              "kCGSSessionSecureInputPID": Int32(42)]
    precondition(ownerPID(in: [row], uid: 501) == 42)
    precondition(ownerPID(in: [row,row], uid: 501) == nil)
    precondition(ownerPID(in: [row], uid: 502) == nil)
    row["kCGSSessionOnConsoleKey"] = false
    precondition(ownerPID(in: [row], uid: 501) == nil)
    print("EDGE_RECOVERY_SELF_TEST_OK")
}

if CommandLine.arguments.contains("--self-test") {
    selfTest()
} else if CommandLine.arguments.contains("--check") {
    print("board=\(boardConnected()) unlocked=\(unlockedDesktop()) secure=\(IsSecureEventInputEnabled()) chromeOwner=\(chromeOwner() != nil)")
} else {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let help = EdgeRecovery()
    help.start()
    withExtendedLifetime(help) { app.run() }
}
