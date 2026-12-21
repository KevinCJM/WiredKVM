import AppKit
import OSLog
import ServiceManagement
import Darwin

typealias Message = [String: Any]

final class MenuApp: NSObject, NSApplicationDelegate, NSMenuDelegate {
    let bundle = Bundle.main
    let role: String
    lazy var guardian = SMAppService.agent(plistName: bundle.bundleIdentifier! + ".guardian.plist")
    lazy var recovery = RecoveryState(identifier: bundle.bundleIdentifier!)
    let status = NSMenuItem(title: "正在启动", action: nil, keyEquivalent: "")
    let desktopGestures = NSMenuItem(title: "切换桌面 · 等待连接", action: nil, keyEquivalent: "")
    let login = NSMenuItem(title: "登录时启动", action: #selector(toggleLogin), keyEquivalent: "")
    var item: NSStatusItem!
    var engine: Process?, writePipe: FileHandle?, reader: DispatchSourceRead?
    var buffer = Data(), retryDelay = 1.0, quitting = false
    var pairID: String?, pairPanel: NSPanel?, pairDeadline: DispatchWorkItem?, pairExpires = 0.0
    var installerPanel: NSPanel?, installerURL: String?
    var permissionPanel: NSPanel?, permissionProcess: Process?
    var permissionState: NSTextField?, setupRegistrationError: String?
    var permissionDragView: PermissionDragView?
    var resourceURL: URL { bundle.bundleURL.appendingPathComponent("Contents/Resources", isDirectory: true) }

    init(role: String) { self.role = role }
    func applicationDidFinishLaunching(_ note: Notification) {
        signal(SIGPIPE, SIG_IGN)
        if !CommandLine.arguments.contains("--guardian-reopen") {
            do { try recovery.manuallyOpened() }
            catch { setupRegistrationError = "本次意外退出恢复不可用。\(error.localizedDescription)" }
        }
        item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        item.button?.image = NSImage(systemSymbolName: role == "book" ? "laptopcomputer" : "macmini", accessibilityDescription: "Thunderbolt KVM")
        item.button?.title = " TB"
        item.button?.toolTip = "Thunderbolt KVM · " + (role == "book" ? "Book" : "mini")
        let menu = NSMenu(); menu.delegate = self; menu.autoenablesItems = false
        let heading = NSMenuItem(title: "Thunderbolt KVM · " + (role == "book" ? "Book" : "mini"), action: nil, keyEquivalent: "")
        heading.isEnabled = false; menu.addItem(heading)
        status.isEnabled = false; menu.addItem(status)
        if role == "book" { desktopGestures.isEnabled = false; menu.addItem(desktopGestures) }
        menu.addItem(.separator())
        if role == "book" { add(menu, "显示 mini 安装链接…", #selector(installer)) }
        login.target = self; menu.addItem(login)
        add(menu, "设置输入权限…", #selector(showPermissions))
        add(menu, "初次设置…", #selector(onboarding))
        menu.addItem(.separator()); add(menu, "退出 Thunderbolt KVM", #selector(quit))
        item.menu = menu
        if bundle.object(forInfoDictionaryKey: "KVMDistribution") as? String == "local" { heading.title += "（本地构建）" }
        if !UserDefaults.standard.bool(forKey: "KVMOnboardingOffered") { onboarding() }
        start()
    }

    func add(_ menu: NSMenu, _ text: String, _ action: Selector) {
        let row = NSMenuItem(title: text, action: action, keyEquivalent: ""); row.target = self; menu.addItem(row)
    }
    var loginText: String {
        if guardian.status == .requiresApproval { return "等待系统批准" }
        if guardian.status == .enabled && recovery.read()?.enabled == true { return "已启用，意外退出后恢复" }
        if SMAppService.mainApp.status == .enabled { return "已启用，仅在登录时启动" }
        if SMAppService.mainApp.status == .requiresApproval { return "等待系统批准" }
        return setupRegistrationError ?? "未启用"
    }
    func menuWillOpen(_ menu: NSMenu) {
        let pending = guardian.status == .requiresApproval || SMAppService.mainApp.status == .requiresApproval
        let enabled = guardian.status == .enabled || SMAppService.mainApp.status == .enabled
        login.state = enabled ? .on : .off
        login.title = pending ? "登录启动待系统批准…" : "登录时启动"
    }
    func unregister(_ service: SMAppService) throws {
        if service.status == .enabled || service.status == .requiresApproval { try service.unregister() }
    }
    func enableLoginRecovery() throws {
        setupRegistrationError = nil
        let legacy = SMAppService.mainApp
        if guardian.status == .requiresApproval {
            if legacy.status == .enabled { try unregister(legacy) }
            SMAppService.openSystemSettingsLoginItems(); return
        }
        if legacy.status == .requiresApproval { SMAppService.openSystemSettingsLoginItems(); return }
        if RecoveryState.session() != nil {
            // Never have two login launchers. A failed migration can restore
            // login-only operation of the same GUI under its original identity.
            try unregister(legacy)
            do {
                try recovery.save(enabled: true)
                if guardian.status != .enabled { try guardian.register() }
                if guardian.status == .requiresApproval { SMAppService.openSystemSettingsLoginItems() }
                return
            } catch {
                if guardian.status == .requiresApproval { SMAppService.openSystemSettingsLoginItems(); return }
                if guardian.status == .enabled { throw error }
                try? recovery.save(enabled: false)
                setupRegistrationError = "恢复服务未能注册。\(error.localizedDescription)"
            }
        } else {
            setupRegistrationError = "无法识别当前图形登录会话，仅启用登录启动"
        }
        try unregister(guardian)
        if legacy.status != .enabled { try legacy.register() }
        if legacy.status == .requiresApproval { SMAppService.openSystemSettingsLoginItems() }
    }
    @objc func toggleLogin() {
        do {
            if guardian.status == .requiresApproval || SMAppService.mainApp.status == .requiresApproval {
                SMAppService.openSystemSettingsLoginItems()
            } else if guardian.status == .enabled || SMAppService.mainApp.status == .enabled {
                // Record the user's choice before removing the running job.
                // An unavailable/disabled job also cannot launch on its own.
                if recovery.read() != nil { try? recovery.save(enabled: false) }
                try unregister(guardian); try unregister(.mainApp)
                setupRegistrationError = nil
            } else { try enableLoginRecovery() }
            refreshPermissionsIfVisible()
        } catch { notice("无法更改登录启动设置", error.localizedDescription) }
    }
    func refreshPermissionsIfVisible() { if permissionPanel != nil { refreshPermissions() } }

    @objc func onboarding() {
        let alert = NSAlert()
        alert.messageText = "启用 Thunderbolt KVM"
        alert.informativeText = "登录后自动启动菜单栏应用并等待有线直连。应用意外退出时会自动重开；从菜单退出后，本次登录保持关闭。下一步可设置键鼠权限。"
        alert.addButton(withTitle: "启用登录启动并继续"); alert.addButton(withTitle: "稍后")
        NSApp.activate(ignoringOtherApps: true)
        let confirmed = alert.runModal() == .alertFirstButtonReturn
        UserDefaults.standard.set(true, forKey: "KVMOnboardingOffered")
        guard confirmed else { return }
        do { try enableLoginRecovery() }
        catch { setupRegistrationError = error.localizedDescription }
        showPermissions()
    }

    @objc func showPermissions() {
        if permissionPanel == nil {
            let p = panel("设置键鼠权限", NSSize(width: 500, height: 308))
            // Keep the drag source visible when System Settings takes focus.
            p.hidesOnDeactivate = false
            permissionPanel = p
            _ = line("点「辅助功能…」打开系统授权。若列表中没有本应用，可将下方图标拖入列表，再打开它的开关。", in: p,
                     frame: NSRect(x: 20, y: 248, width: 460, height: 43))
            let drag = PermissionDragView(frame: NSRect(x: 20, y: 178, width: 314, height: 58), bundle: bundle)
            p.contentView?.addSubview(drag)
            permissionDragView = drag
            let reveal = NSButton(title: "在 Finder 中显示", target: self, action: #selector(revealPermissionTarget))
            reveal.frame = NSRect(x: 340, y: 190, width: 143, height: 32)
            p.contentView?.addSubview(reveal)
            let helper = NSButton(checkboxWithTitle: "系统明确提示 tb-input 时，显示该助手", target: self, action: #selector(selectPermissionTarget(_:)))
            helper.frame = NSRect(x: 20, y: 144, width: 460, height: 23)
            p.contentView?.addSubview(helper)
            permissionState = line("正在检查本机权限…", in: p, frame: NSRect(x: 20, y: 54, width: 460, height: 74))
            button("辅助功能…", #selector(accessibility), in: p, x: 10, width: 115)
            button("输入监控…", #selector(inputMonitoring), in: p, x: 124, width: 115)
            button("登录项…", #selector(loginSettings), in: p, x: 240, width: 96)
            button("刷新", #selector(refreshPermissions), in: p, x: 336, width: 69)
            button("关闭", #selector(closePermissions), in: p, x: 405, width: 76)
        }
        permissionPanel?.makeKeyAndOrderFront(nil); NSApp.activate(ignoringOtherApps: true)
        refreshPermissions()
    }

    @objc func loginSettings() { SMAppService.openSystemSettingsLoginItems() }
    @objc func selectPermissionTarget(_ sender: NSButton) {
        permissionDragView?.target = sender.state == .on ? .inputHelper : .application
    }
    @objc func revealPermissionTarget() {
        guard let drag = permissionDragView else { return }
        NSWorkspace.shared.activateFileViewerSelecting([drag.target.url(in: bundle)])
    }
    @objc func closePermissions() {
        permissionPanel?.close(); permissionPanel = nil; permissionState = nil; permissionDragView = nil
    }
    @objc func accessibility() { runPermissions("--request-accessibility") }
    @objc func inputMonitoring() { runPermissions("--request-monitoring") }
    @objc func refreshPermissions() { runPermissions("--permissions") }
    func applicationDidBecomeActive(_ notification: Notification) {
        if permissionPanel != nil { refreshPermissions() }
    }

    func runPermissions(_ mode: String) {
        guard !quitting, permissionProcess == nil, let binaries = bundle.executableURL?.deletingLastPathComponent() else { return }
        let p = Process(), out = Pipe()
        p.executableURL = binaries.appendingPathComponent("tb-input")
        p.arguments = [mode]; p.standardInput = FileHandle.nullDevice; p.standardOutput = out
        p.standardError = FileHandle.standardError
        permissionProcess = p
        p.terminationHandler = { [weak self] process in
            let data = out.fileHandleForReading.readDataToEndOfFile()
            DispatchQueue.main.async {
                guard let self, self.permissionProcess === process else { return }
                self.permissionProcess = nil
                guard !self.quitting, self.permissionPanel != nil else { return }
                guard process.terminationStatus == 0, let values = (try? JSONSerialization.jsonObject(with: data)) as? [String: Bool],
                      let ax = values["accessibility"], let post = values["post"], let listen = values["listen"] else {
                    self.permissionState?.stringValue = "无法读取键鼠助手的权限状态"; return
                }
                self.permissionState?.stringValue = "辅助功能及事件投递  \(ax && post ? "已允许" : "待授权")\n输入监控  \(listen ? "已允许" : "未单独授权")\n登录启动  \(self.loginText)"
                if mode == "--request-accessibility" && !(ax && post) { self.settings("Privacy_Accessibility") }
                if mode == "--request-monitoring" && !listen { self.settings("Privacy_ListenEvent") }
            }
        }
        do { try p.run() }
        catch { permissionProcess = nil; permissionState?.stringValue = "无法启动键鼠助手。\(error.localizedDescription)" }
    }

    func settings(_ pane: String) {
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?" + pane) { NSWorkspace.shared.open(url) }
    }

    func start() {
        guard !quitting, engine == nil, let binaries = bundle.executableURL?.deletingLastPathComponent() else { return }
        let p = Process(), input = Pipe(), output = Pipe()
        p.executableURL = binaries.appendingPathComponent("tb-engine")
        p.arguments = [role, "--resources", resourceURL.path]; p.standardInput = input; p.standardOutput = output
        p.standardError = FileHandle.standardError
        let launchTime = ProcessInfo.processInfo.systemUptime
        p.terminationHandler = { [weak self] proc in
            DispatchQueue.main.async {
                guard let self, self.engine === proc else { return }
                self.reader?.cancel(); self.reader = nil
                try? self.writePipe?.close(); self.writePipe = nil; self.engine = nil
                self.endPair(nil); self.closeInstaller()
                self.desktopGestures.title = "切换桌面 · 等待连接"
                if self.quitting { NSApp.reply(toApplicationShouldTerminate: true); return }
                if ProcessInfo.processInfo.systemUptime - launchTime > 45 { self.retryDelay = 1 }
                self.retry()
            }
        }
        do { try p.run() }
        catch { status.title = "引擎启动失败"; retry(); return }
        engine = p; writePipe = input.fileHandleForWriting; buffer.removeAll()
        let fd = input.fileHandleForWriting.fileDescriptor
        _ = fcntl(fd, F_SETFL, fcntl(fd,F_GETFL) | O_NONBLOCK)
        let out = output.fileHandleForReading
        let src = DispatchSource.makeReadSource(fileDescriptor: out.fileDescriptor, queue: .main)
        reader = src
        src.setEventHandler { [weak self] in
            guard let self, self.engine === p else { return }
            var bytes = [UInt8](repeating: 0, count: 8192)
            let n = Darwin.read(out.fileDescriptor, &bytes, bytes.count)
            if n > 0 {
                self.buffer.append(contentsOf: bytes.prefix(n))
                while let newline = self.buffer.firstIndex(of: 10) {
                    let line = Data(self.buffer[..<newline]); self.buffer.removeSubrange(...newline)
                    guard line.count <= 8192, let row = (try? JSONSerialization.jsonObject(with: line)) as? Message else {
                        self.abortEngine(p); return
                    }
                    self.event(row)
                }
                if self.buffer.count > 8192 { self.abortEngine(p) }
            } else if n == 0 || errno != EINTR {
                self.reader?.cancel()
                if !self.quitting { self.abortEngine(p) }
            }
        }
        src.setCancelHandler { try? out.close() }; src.resume()
        status.title = "等待有线直连"
    }

    func abortEngine(_ p: Process) {
        if p.isRunning { p.terminate() }
        DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in
            if self?.engine === p && p.isRunning { kill(p.processIdentifier, SIGKILL) }
        }
    }
    func retry() {
        guard !quitting else { return }
        let pause = retryDelay; retryDelay = min(15, retryDelay * 2)
        status.title = "引擎未运行，\(Int(pause)) 秒后重试"
        DispatchQueue.main.asyncAfter(deadline: .now() + pause) { [weak self] in self?.start() }
    }
    func send(_ row: Message) {
        guard let p = engine, let pipe = writePipe, var data = try? JSONSerialization.data(withJSONObject: row) else { return }
        data.append(10)
        let n = data.withUnsafeBytes { Darwin.write(pipe.fileDescriptor, $0.baseAddress, $0.count) }
        if n != data.count { abortEngine(p) }
    }
    func event(_ row: Message) {
        guard !quitting else { return }
        switch row["event"] as? String {
        case "connectionPhase":
            if let phase = row["phase"] as? String,
               ["authenticated-v6", "authenticated-v4", "input-ready", "display-wake-sent"].contains(phase) {
                Logger(subsystem: "io.github.wiredkvm.thunderbolt", category: "connection")
                    .notice("\(phase, privacy: .public)")
            }
        case "status":
            if let text = row["text"] as? String { status.title = String(text.replacingOccurrences(of: "\n", with: " ").prefix(140)) }
        case "desktopGestures":
            if role == "book" {
                desktopGestures.title = (row["text"] as? String).map { String($0.prefix(140)) } ?? "切换桌面 · 等待连接"
            }
        case "pair":
            guard let id = row["id"] as? String, !id.isEmpty, id.utf8.count <= 160,
                  let code = row["code"] as? String, code.utf8.count == 6, code.utf8.allSatisfy({ (48...57).contains($0) }) else { return }
            if id != pairID { endPair(false); showPair(id, code) }
        case "installer":
            if role == "book", let text = row["url"] as? String, text.utf8.count <= 2048,
               let url = URL(string: text), url.scheme == "http", url.host != nil { showInstaller(text) }
        case "installerClosed":
            if role == "book" { closeInstaller() }
        default: break
        }
    }
    func panel(_ title: String, _ size: NSSize) -> NSPanel {
        let p = NSPanel(contentRect: NSRect(origin: .zero, size: size), styleMask: [.titled], backing: .buffered, defer: false)
        p.title = title; p.isReleasedWhenClosed = false; p.level = .floating; p.center()
        return p
    }
    func line(_ text: String, in p: NSPanel, frame: NSRect, font: NSFont? = nil) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.frame = frame; label.font = font ?? .systemFont(ofSize: 14); p.contentView?.addSubview(label)
        return label
    }
    func button(_ title: String, _ action: Selector, in p: NSPanel, x: CGFloat, width: CGFloat) {
        let b = NSButton(title: title, target: self, action: action)
        b.frame = NSRect(x: x, y: 14, width: width, height: 32); p.contentView?.addSubview(b)
    }
    func showPair(_ id: String, _ code: String) {
        let p = panel("有线直连配对", NSSize(width: 400, height: 177))
        pairID = id; pairPanel = p; pairExpires = ProcessInfo.processInfo.systemUptime + 90
        _ = line("请核对两台 Mac 显示的配对码。", in: p, frame: NSRect(x: 22,y: 119,width: 355,height: 35))
        _ = line(code, in: p, frame: NSRect(x: 21,y: 58,width: 350,height: 49), font: .monospacedDigitSystemFont(ofSize: 34, weight: .medium))
        button("拒绝", #selector(deny), in: p, x: 196, width: 75)
        button("两端一致", #selector(allow), in: p, x: 273, width: 106)
        p.makeKeyAndOrderFront(nil); NSApp.activate(ignoringOtherApps: true)
        let deadline = DispatchWorkItem { [weak self] in if self?.pairID == id { self?.endPair(false) } }
        pairDeadline = deadline; DispatchQueue.main.asyncAfter(deadline: .now() + 90, execute: deadline)
    }
    @objc func allow() { endPair(true) }
    @objc func deny() { endPair(false) }
    func endPair(_ allow: Bool?) {
        let id = pairID; pairID = nil
        pairDeadline?.cancel(); pairDeadline = nil; pairPanel?.close(); pairPanel = nil
        if let id, let allow {
            send(["action":"confirm","id":id,"allow":allow && ProcessInfo.processInfo.systemUptime < pairExpires])
        }
    }
    @objc func installer() { send(["action":"installer"]) }
    func showInstaller(_ url: String) {
        closeInstaller(); installerURL = url
        let p = panel("mini 安装链接", NSSize(width: 486, height: 165)); installerPanel = p
        _ = line("在已用数据线直连的 mini 上，用浏览器打开此地址。", in: p, frame: NSRect(x: 20,y: 110,width: 447,height: 36))
        let address = line(url, in: p, frame: NSRect(x: 20,y: 49,width: 447,height: 60), font: .monospacedSystemFont(ofSize: 13, weight: .regular))
        address.isSelectable = true
        button("复制地址", #selector(copyInstaller), in: p, x: 274, width: 101)
        button("关闭", #selector(closeInstaller), in: p, x: 380, width: 85)
        p.makeKeyAndOrderFront(nil); NSApp.activate(ignoringOtherApps: true)
    }
    @objc func copyInstaller() {
        guard let url = installerURL else { return }
        let pb = NSPasteboard.general; pb.clearContents(); pb.setString(url, forType: .string)
    }
    @objc func closeInstaller() { installerPanel?.close(); installerPanel = nil; installerURL = nil }
    func notice(_ heading: String, _ detail: String) {
        let alert = NSAlert(); alert.messageText = heading; alert.informativeText = detail; alert.runModal()
    }
    @objc func quit() { NSApp.terminate(nil) }
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        // Persist the normal Quit before the GUI becomes invisible to its
        // supervisor. An unexpected process death never executes this path.
        do { try recovery.pause(RecoveryState.session(), registered: guardian.status == .enabled) }
        catch { try? unregister(guardian) }
        quitting = true; endPair(false); closeInstaller(); closePermissions()
        if let p = permissionProcess, p.isRunning { p.terminate() }
        guard let p = engine, p.isRunning else { return .terminateNow }
        try? writePipe?.close(); writePipe = nil
        // Give the engine an EOF turn to release input, then enforce bounded shutdown.
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in if self?.engine === p { self?.abortEngine(p) } }
        return .terminateLater
    }
}

guard let role = Bundle.main.object(forInfoDictionaryKey: "KVMRole") as? String, ["book","mini"].contains(role) else {
    fputs("Thunderbolt KVM needs its signed app bundle\n", stderr); exit(78)
}
if CommandLine.arguments.contains("--bundle-check") {
    let bundle = Bundle.main, fm = FileManager.default
    guard let dir = bundle.executableURL?.deletingLastPathComponent(), let resources = bundle.resourceURL,
          PermissionTarget.checkBundle(bundle, executableDirectory: dir),
          ["tb-engine","tb-input","tb-pasteboard","tb-file-portal","tb-guardian"].allSatisfy({ fm.isExecutableFile(atPath: dir.appendingPathComponent($0).path) }),
          (role == "book") == fm.fileExists(atPath: resources.appendingPathComponent("mini.pkg").path)
    else { fputs("Missing bundle components\n", stderr); exit(78) }
    print("bundle check passed: \(role)"); exit(0)
}
// A launch request queued before an explicit quit or login-item disable must
// not revive the GUI. Finder launches intentionally reopen the app.
if CommandLine.arguments.contains("--guardian-reopen") {
    guard let id = Bundle.main.bundleIdentifier, RecoveryState(identifier: id).permits(RecoveryState.session()),
          SMAppService.agent(plistName: id + ".guardian.plist").status == .enabled else { exit(0) }
}
let app = NSApplication.shared
let delegate = MenuApp(role: role)
app.setActivationPolicy(.accessory); app.delegate = delegate
withExtendedLifetime(delegate) { app.run() }
