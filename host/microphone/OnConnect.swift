// Launch separately from capture so reconnect also works after quitting the menu app.
import AppKit
import CryptoKit
import IOKit
import Security
import notify

private let bundleID = "com.wiredkvm.microphone"
private let sharingKey = "MicrophoneSharingEnabledV1" as CFString

private func sharingEnabled() -> Bool {
    CFPreferencesAppSynchronize(bundleID as CFString)
    return CFPreferencesGetAppBooleanValue(sharingKey, bundleID as CFString, nil)
}

private func connectedInterface() -> UInt64? {
    guard let match = IOServiceMatching("IOUSBHostInterface") as NSMutableDictionary? else { return nil }
    match[kIOPropertyMatchKey] = [
        "idVendor": 0x1a86, "idProduct": 0x4070, "bcdDevice": 0x0200,
        "USB Product Name": "WiredKVM Petros V467 Host", "USB Serial Number": "CH32V407-DoNotShip",
        "bInterfaceNumber": 5, "bInterfaceClass": 255, "bInterfaceSubClass": 0x57, "bInterfaceProtocol": 1,
    ] as [String: Any]
    var iter: io_iterator_t = 0
    guard IOServiceGetMatchingServices(kIOMainPortDefault, match, &iter) == KERN_SUCCESS else { return nil }
    defer { IOObjectRelease(iter) }
    let first = IOIteratorNext(iter)
    guard first != 0 else { return nil }
    defer { IOObjectRelease(first) }
    let second = IOIteratorNext(iter)
    if second != 0 { IOObjectRelease(second); return nil }
    var id: UInt64 = 0
    guard IORegistryEntryGetRegistryEntryID(first, &id) == KERN_SUCCESS else { return nil }
    return id
}

private func unlocked() -> Bool {
    guard let session = CGSessionCopyCurrentDictionary() as? [String: Any],
          session[kCGSessionOnConsoleKey as String] as? Bool == true,
          session[kCGSessionLoginDoneKey as String] as? Bool == true,
          session[kCGSessionUserIDKey as String] as? UInt32 == getuid() else { return false }
    return session["CGSSessionScreenIsLocked"] as? Bool != true
}

private struct Attachment {
    enum Action { case wait, launch, ask }
    var handled: UInt64?
    mutating func action(id: UInt64?, unlocked: Bool, enabled: Bool, running: Bool) -> Action {
        guard let id, unlocked else { return .wait }
        if enabled {
            handled = id
            return running ? .wait : .launch
        }
        guard handled != id else { return .wait }
        handled = id
        return .ask
    }
}

private func readPulse(_ pid: pid_t) -> UInt64? {
    var token: Int32 = 0, value: UInt64 = 0
    let name = "user.uid.\(getuid()).com.wiredkvm.microphone.pulse.\(pid)"
    guard notify_register_check(name, &token) == 0 else { return nil }
    defer { notify_cancel(token) }
    return notify_get_state(token, &value) == 0 ? value : nil
}

private struct Watchdog {
    enum Action { case wait, terminate, force }
    private var lastPulse: UInt64?
    private var changedAt = 0.0, checkedAt = 0.0
    private var pending = false

    mutating func check(_ pulse: UInt64?, now: Double) -> Action {
        defer { checkedAt = now }
        // Do not count sleep, missed checks or an IPC error as a hung application.
        guard let pulse, pulse == lastPulse, now - checkedAt < 1.5 else {
            lastPulse = pulse
            changedAt = now
            pending = false
            return .wait
        }
        // The sender ticks once a second. Allow two missed beats and a slower cold start.
        if !pending && now - changedAt >= (pulse == 0 ? 12 : 2.5) {
            pending = true
            changedAt = now
            return .terminate
        }
        if pending && now - changedAt >= 0.4 { return .force }
        return .wait
    }
}

private final class ConnectionMonitor {
    private let app: URL
    private let pin: String
    private let supportsPulse: Bool
    private var attachment = Attachment()
    private var prompt: NSAlert?
    private var retryAt = 0.0
    private var starting = false
    private var observed: NSRunningApplication?
    private var watchdog = Watchdog()
    private var nextScan = 0.0
    private var lastForce = -Double.infinity
    private var nextRecovery = 0.0

    init(path: String, pin: String) {
        self.app = URL(fileURLWithPath: path, isDirectory: true).standardizedFileURL
        self.pin = pin
        supportsPulse = Bundle(path: path)?.object(forInfoDictionaryKey: "WKMicrophonePulse") as? Bool == true
    }

    func verified() -> Bool {
        let exe = app.appendingPathComponent("Contents/MacOS/WiredKVMMicrophone")
        guard let bundle = Bundle(url: app), bundle.bundleIdentifier == bundleID,
              bundle.executableURL?.standardizedFileURL == exe,
              let data = try? Data(contentsOf: exe),
              SHA256.hash(data: data).map({ String(format: "%02x", $0) }).joined() == pin else { return false }
        var code: SecStaticCode?
        return SecStaticCodeCreateWithPath(app as CFURL, [], &code) == errSecSuccess &&
            code.map { SecStaticCodeCheckValidity($0, SecCSFlags(rawValue: kSecCSStrictValidate), nil) == errSecSuccess } == true
    }

    private func launch() {
        let now = ProcessInfo.processInfo.systemUptime
        guard !starting, now >= retryAt else { return }
        retryAt = now + 10
        guard verified() else { return }
        starting = true
        let options = NSWorkspace.OpenConfiguration()
        options.activates = false
        options.addsToRecentItems = false
        NSWorkspace.shared.openApplication(at: app, configuration: options) { opened, error in
            DispatchQueue.main.async {
                self.starting = false
                if error != nil || opened?.bundleURL?.standardizedFileURL != self.app {
                    NSLog("WiredKVM microphone launch failed")
                }
            }
        }
    }

    private func supervise(_ process: NSRunningApplication, on id: UInt64) {
        let now = ProcessInfo.processInfo.systemUptime
        if observed != process {
            watchdog = Watchdog()
            observed = process
        }
        guard now >= nextRecovery else { return }
        let pid = process.processIdentifier
        let beat = readPulse(pid)
        let action = watchdog.check(beat, now: now)
        guard action != .wait, pid > 0, let born = process.launchDate,
              verified(), unlocked(), connectedInterface() == id, sharingEnabled(),
              let live = NSRunningApplication(processIdentifier: pid),
              live == process, live.launchDate == born, live.bundleIdentifier == bundleID,
              live.bundleURL?.standardizedFileURL == app,
              live.executableURL?.standardizedFileURL == app.appendingPathComponent("Contents/MacOS/WiredKVMMicrophone"),
              !live.isTerminated, readPulse(pid) == beat else { return }
        if action == .terminate {
            _ = live.terminate()
        } else {
            _ = live.forceTerminate()
            // Back off only after repeated failures, not after one recovered hang.
            nextRecovery = now + (now - lastForce < 30 ? 60 : 1)
            lastForce = now
        }
        nextScan = 0
        retryAt = 0
    }

    func check() {
        // Fast checks only read the heartbeat. Keep USB discovery at the original cadence.
        let now = ProcessInfo.processInfo.systemUptime
        if now < nextScan {
            guard let process = observed, let id = attachment.handled else { return }
            if !process.isTerminated {
                supervise(process, on: id)
                return
            }
        }
        nextScan = now + 1.5
        let id = connectedInterface()
        let ready = id != nil && unlocked()
        if prompt != nil {
            if !ready || attachment.handled != id || sharingEnabled() {
                NSApp.abortModal()
            }
            return
        }
        guard let id, ready else { observed = nil; return }
        let apps = NSRunningApplication.runningApplications(withBundleIdentifier: bundleID)
        guard apps.count <= 1, apps.first?.bundleURL?.standardizedFileURL == app || apps.isEmpty else {
            observed = nil
            return
        }
        let enabled = sharingEnabled()
        if attachment.handled != id || !enabled || apps.isEmpty { observed = nil }
        if let process = apps.first, enabled, supportsPulse { supervise(process, on: id) }
        if attachment.handled != id { retryAt = 0 }
        switch attachment.action(id: id, unlocked: ready, enabled: enabled, running: !apps.isEmpty) {
        case .wait: return
        case .launch: launch()
        case .ask:
            let alert = NSAlert()
            alert.messageText = "要向 mini 共享麦克风吗？"
            alert.informativeText = "mini 使用 USB 麦克风时会收到 Book 的麦克风声音。虚拟或不可用的输入会自动切回可用的实体麦克风，包括内置麦克风。以后连接时自动恢复，可在菜单栏暂停。"
            alert.addButton(withTitle: "开启共享")
            alert.addButton(withTitle: "稍后").keyEquivalent = "\u{1b}"
            alert.buttons[0].keyEquivalent = ""
            alert.window.level = .floating
            alert.window.collectionBehavior = [.moveToActiveSpace, .fullScreenAuxiliary]
            prompt = alert
            // Let the attachment timer keep running while the alert is open.
            DispatchQueue.main.async { [self] in
                defer { alert.window.orderOut(nil); prompt = nil }
                guard connectedInterface() == id, unlocked(), !sharingEnabled(),
                      alert.runModal() == .alertFirstButtonReturn else { return }
                enable(on: id)
            }
        }
    }

    private func enable(on id: UInt64) {
        guard connectedInterface() == id, unlocked(), !sharingEnabled(), verified() else { return }
        let apps = NSRunningApplication.runningApplications(withBundleIdentifier: bundleID)
        guard apps.count <= 1 else { return }
        // The original signed app reads the opt-in only at startup.
        if let paused = apps.first, !paused.isTerminated {
            guard paused.bundleURL?.standardizedFileURL == app, paused.terminate() else { return }
            for _ in 0..<20 {
                if paused.isTerminated { break }
                RunLoop.current.run(until: Date().addingTimeInterval(0.05))
            }
            guard paused.isTerminated else { return }
        }
        guard connectedInterface() == id, unlocked() else { return }
        CFPreferencesSetAppValue(sharingKey, kCFBooleanTrue, bundleID as CFString)
        guard CFPreferencesAppSynchronize(bundleID as CFString), sharingEnabled() else { return }
        retryAt = 0
        launch()
    }
}

if CommandLine.arguments.dropFirst().first == "--self-test" {
    var state = Attachment()
    precondition(state.action(id: nil, unlocked: true, enabled: true, running: false) == .wait)
    precondition(state.action(id: 1, unlocked: false, enabled: false, running: false) == .wait)
    precondition(state.action(id: 1, unlocked: true, enabled: false, running: false) == .ask)
    precondition(state.action(id: 1, unlocked: true, enabled: false, running: false) == .wait)
    precondition(state.action(id: 2, unlocked: true, enabled: true, running: false) == .launch)
    precondition(state.action(id: 2, unlocked: true, enabled: true, running: true) == .wait)
    precondition(state.action(id: 2, unlocked: true, enabled: false, running: true) == .wait)
    precondition(state.action(id: 2, unlocked: true, enabled: false, running: false) == .wait)
    precondition(state.action(id: 3, unlocked: true, enabled: false, running: true) == .ask)
    var watch = Watchdog()
    for t in 0...10 { precondition(watch.check(0, now: Double(t)) == .wait) }
    for t in 0..<10 { precondition(watch.check(1, now: 11 + Double(t)/4) == .wait) }
    precondition(watch.check(1, now: 13.5) == .terminate)
    precondition(watch.check(1, now: 13.75) == .wait)
    precondition(watch.check(1, now: 14) == .force)
    precondition(watch.check(2, now: 14.25) == .wait)
    precondition(watch.check(2, now: 77) == .wait)
    for t in 78...79 { precondition(watch.check(2, now: Double(t)) == .wait) }
    precondition(watch.check(nil, now: 79.5) == .wait)
    for t in 80...82 { precondition(watch.check(2, now: Double(t)) == .wait) }
    precondition(watch.check(2, now: 82.5) == .terminate)
    precondition(watch.check(3, now: 83) == .wait)
    for t in 84...160 { precondition(watch.check(UInt64(t), now: Double(t)) == .wait) }
    print("MIC_CONNECTION_POLICY_OK")
} else {
    let args = CommandLine.arguments
    guard args.count == 3 || (args.count == 4 && args[3] == "--check") else { exit(64) }
    let monitor = ConnectionMonitor(path: args[1], pin: args[2])
    guard monitor.verified() else { exit(65) }
    if args.count == 4 {
        print("board=\(connectedInterface() != nil) unlocked=\(unlocked()) enabled=\(sharingEnabled())")
        if let process = NSRunningApplication.runningApplications(withBundleIdentifier: bundleID)
            .first(where: { $0.bundleURL?.standardizedFileURL == URL(fileURLWithPath: args[1], isDirectory: true).standardizedFileURL }) {
            print("pid=\(process.processIdentifier) pulse=\(readPulse(process.processIdentifier) ?? 0)")
        }
        exit(0)
    }
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let poll = Timer(timeInterval: 0.25, repeats: true) { _ in monitor.check() }
    poll.tolerance = 0.025
    RunLoop.main.add(poll, forMode: .common)
    RunLoop.main.add(poll, forMode: .modalPanel)
    DispatchQueue.main.async { monitor.check() }
    app.run()
}
