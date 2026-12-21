import AppKit
import Foundation
import Darwin
import CryptoKit
import Security

private struct WKInputProcessStamp: Equatable {
    let pid, parent: Int32
    let seconds, microseconds: UInt64
    let path: String
    static func read(_ pid: Int32) -> Self? {
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        var path = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
        guard pid > 1, proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size,
              info.pbi_pid == UInt32(pid), info.pbi_uid == getuid(), info.pbi_status != UInt32(SZOMB),
              proc_pidpath(pid, &path, UInt32(path.count)) > 0 else { return nil }
        return Self(pid: pid, parent: Int32(info.pbi_ppid), seconds: info.pbi_start_tvsec,
            microseconds: info.pbi_start_tvusec, path: String(cString: path))
    }
}

private struct WKInputStateAuthorizer {
    private(set) var previous: WKInputCaptureState?
    mutating func accept(_ value: WKInputCaptureState, host: WKInputProcessStamp,
        native: WKInputProcessStamp, capture: WKInputProcessStamp,
        nativePath: String, capturePath: String) -> Bool {
        guard native.parent == host.pid, capture.parent == native.pid,
              native.path == nativePath, capture.path == capturePath,
              value.pid == capture.pid, value.birthSeconds == capture.seconds,
              value.birthMicroseconds == capture.microseconds else { return false }
        if let old = previous, old.pid == value.pid, old.birthSeconds == value.birthSeconds,
           old.birthMicroseconds == value.birthMicroseconds, value.sequence <= old.sequence { return false }
        previous = value
        return true
    }
}

// Only the latest pending snapshot is retained. Input callbacks never wait for
// filesystem I/O, and readers see either a whole old snapshot or a whole new one.
private final class WKInputStatusWriter: @unchecked Sendable {
    private let queue = DispatchQueue(label: "WiredKVM.input.status")
    private let lock = NSLock()
    private var pending: Data?
    private var scheduled = false
    private let directory: Int32
    private let testSink: ((Data) -> Void)?
    init?(directory path: String) {
        guard path.hasPrefix("/"), !path.contains("\n"), !path.contains("\r") else { return nil }
        let fd = path.withCString { Darwin.open($0, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK) }
        guard fd >= 0 else { return nil }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_uid == getuid(), info.st_mode & S_IFMT == S_IFDIR,
              info.st_mode & 0o077 == 0 else { Darwin.close(fd); return nil }
        directory = fd; testSink = nil
    }
    private init(sink: @escaping (Data) -> Void) { directory = -1; testSink = sink }
    deinit { if directory >= 0 { Darwin.close(directory) } }
    static func snapshot(host: WKInputProcessStamp, capture: WKInputCaptureState) -> Data {
        Data("1\t\(host.pid)\t\(host.seconds)\t\(host.microseconds)\t\(capture.pid)\t\(capture.birthSeconds)\t\(capture.birthMicroseconds)\t\(capture.sequence)\t\(capture.main)\t\(capture.gesture)\n".utf8)
    }
    func submit(_ bytes: Data) {
        guard bytes.count <= 512 else { return }
        lock.lock(); pending = bytes
        let start = !scheduled; scheduled = true; lock.unlock()
        if start { queue.async { [self] in drain() } }
    }
    private func drain() {
        while true {
            lock.lock()
            guard let bytes = pending else { scheduled = false; lock.unlock(); return }
            pending = nil; lock.unlock()
            if let testSink { testSink(bytes) } else { write(bytes) }
        }
    }
    private func write(_ bytes: Data) {
        let destination = "input-status.tsv"
        var old = stat()
        let exists = destination.withCString { fstatat(directory, $0, &old, AT_SYMLINK_NOFOLLOW) }
        guard (exists != 0 && errno == ENOENT) || (exists == 0 && old.st_uid == getuid()
            && old.st_mode & S_IFMT == S_IFREG && old.st_mode & 0o077 == 0 && old.st_nlink == 1) else { return }
        let temporary = ".input-status-" + UUID().uuidString
        let fd = temporary.withCString { openat(directory, $0, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK, 0o600) }
        guard fd >= 0 else { return }
        defer { Darwin.close(fd); _ = temporary.withCString { unlinkat(directory, $0, 0) } }
        let complete = bytes.withUnsafeBytes { raw -> Bool in
            var offset = 0
            while offset < raw.count {
                let n = Darwin.write(fd, raw.baseAddress!.advanced(by: offset), raw.count - offset)
                if n < 0 && errno == EINTR { continue }
                guard n > 0 else { return false }; offset += n
            }
            return true
        }
        guard complete else { return }
        _ = temporary.withCString { src in destination.withCString { dst in renameat(directory, src, directory, dst) } }
    }
    private func flushForTest() { queue.sync {} }
    static func selfTest() throws {
        WKInputCaptureState.selfTest()
        let host = WKInputProcessStamp(pid: 10, parent: 1, seconds: 50, microseconds: 1, path: "/host")
        let native = WKInputProcessStamp(pid: 20, parent: 10, seconds: 51, microseconds: 2, path: "/native")
        let capture = WKInputProcessStamp(pid: 30, parent: 20, seconds: 52, microseconds: 3, path: "/capture")
        let first = WKInputCaptureState.parse("WK_INPUT_STATE_V1 30 52 3 1 ready degraded")!
        var authority = WKInputStateAuthorizer()
        func accept(_ value: WKInputCaptureState, native peer: WKInputProcessStamp = native,
            capture child: WKInputProcessStamp = capture) -> Bool {
            authority.accept(value, host: host, native: peer, capture: child,
                nativePath: "/native", capturePath: "/capture")
        }
        precondition(accept(first) && !accept(first))
        let next = WKInputCaptureState.parse("WK_INPUT_STATE_V1 30 52 3 2 secureInput degraded")!
        let foreign = WKInputProcessStamp(pid: 30, parent: 99, seconds: 52, microseconds: 3, path: "/capture")
        precondition(!accept(next, capture: foreign) && accept(next))
        precondition(!accept(WKInputCaptureState.parse("WK_INPUT_STATE_V1 30 51 3 3 ready ready")!))
        let third = WKInputCaptureState.parse("WK_INPUT_STATE_V1 30 52 3 3 ready ready")!
        let wrongNative = WKInputProcessStamp(pid: 20, parent: 99, seconds: 51, microseconds: 2, path: "/native")
        let wrongPath = WKInputProcessStamp(pid: 30, parent: 20, seconds: 52, microseconds: 3, path: "/foreign")
        precondition(!accept(third, native: wrongNative) && !accept(third, capture: wrongPath))
        let data = snapshot(host: host, capture: next)
        precondition(String(decoding: data, as: UTF8.self) == "1\t10\t50\t1\t30\t52\t3\t2\tsecureInput\tdegraded\n")
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("wk-input-status-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: root) }
        guard let writer = WKInputStatusWriter(directory: root.path) else { preconditionFailure("private directory rejected") }
        writer.submit(data); writer.flushForTest()
        let file = root.appendingPathComponent("input-status.tsv")
        let written = try Data(contentsOf: file)
        precondition(written == data)
        let permissions = try FileManager.default.attributesOfItem(atPath: file.path)[.posixPermissions] as! NSNumber
        precondition(permissions.intValue & 0o777 == 0o600)
        try FileManager.default.removeItem(at: file)
        let witness = root.appendingPathComponent("witness")
        try Data("untouched".utf8).write(to: witness)
        try FileManager.default.createSymbolicLink(at: file, withDestinationURL: witness)
        writer.submit(data); writer.flushForTest()
        let untouched = try String(contentsOf: witness, encoding: .utf8)
        precondition(untouched == "untouched")
        try FileManager.default.removeItem(at: file)
        let linked = root.appendingPathComponent("linked-directory")
        try FileManager.default.createSymbolicLink(at: linked, withDestinationURL: root)
        precondition(WKInputStatusWriter(directory: linked.path) == nil)
        let publicDirectory = root.appendingPathComponent("public-directory")
        try FileManager.default.createDirectory(at: publicDirectory, withIntermediateDirectories: false)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: publicDirectory.path)
        precondition(WKInputStatusWriter(directory: publicDirectory.path) == nil)
        let entered = DispatchSemaphore(value: 0), release = DispatchSemaphore(value: 0)
        let sinkLock = NSLock(); var stored: [Data] = []
        let slow = WKInputStatusWriter { value in
            sinkLock.lock(); let first = stored.isEmpty; sinkLock.unlock()
            if first { entered.signal(); _ = release.wait(timeout: .now() + 5) }
            sinkLock.lock(); stored.append(value); sinkLock.unlock()
        }
        slow.submit(Data("first".utf8)); precondition(entered.wait(timeout: .now() + 5) == .success)
        for i in 0..<10_000 { slow.submit(Data("\(i)".utf8)) }
        sinkLock.lock(); let remainedBlocked = stored.isEmpty; sinkLock.unlock()
        precondition(remainedBlocked) // All submissions returned while the writer was blocked.
        release.signal(); slow.flushForTest()
        precondition(stored == [Data("first".utf8), Data("9999".utf8)])
        precondition(WKInputProcessStamp.read(getpid())?.pid == getpid())
        wkLog("INPUT_STATUS_PASS strict_metadata=true identity_bound=true private_atomic=true coalesced=true no_usb_access=true")
    }
}

struct CH32PortableRuntime: Decodable {
    let native, capture, companion, touch, loader, asset: String
    let hashes: [String: String]
    var diagnosticOnly: Bool? = nil
    var windowsAsset: String? = nil
    var microphoneApp: String? = nil
    var microphoneExecutableSHA256: String? = nil
    static func load(from url: URL) throws -> Self {
        let r = try JSONDecoder().decode(Self.self, from: Data(contentsOf: url))
        // Installed manifests pin absolute paths. Distribution ZIPs pin flat
        // sibling names, which must resolve relative to their own manifest.
        func resolve(_ path: String) throws -> String {
            if path.hasPrefix("/") { return path }
            guard !path.isEmpty, path != ".", path != "..", !path.contains("/") else { throw WKStreamError.invalid }
            return url.deletingLastPathComponent().appendingPathComponent(path).standardizedFileURL.path
        }
        var pins: [String:String] = [:]
        for (name, hash) in r.hashes {
            let path = try resolve(name)
            guard pins.updateValue(hash, forKey: path) == nil else { throw WKStreamError.invalid }
        }
        return try Self(native: resolve(r.native), capture: resolve(r.capture), companion: resolve(r.companion),
                        touch: resolve(r.touch), loader: resolve(r.loader), asset: resolve(r.asset),
                        hashes: pins, diagnosticOnly: r.diagnosticOnly, windowsAsset: r.windowsAsset.map(resolve),
                        microphoneApp: r.microphoneApp.flatMap { try? resolve($0) },
                        microphoneExecutableSHA256: r.microphoneExecutableSHA256)
    }
    func media(forWindows windows: Bool) throws -> String {
        if !windows { return asset }
        guard let windowsAsset else { throw WKStreamError.invalid }
        return windowsAsset
    }
    private func verify(_ paths: [String]) throws {
        for path in paths {
            guard path.hasPrefix("/"), let expected=hashes[path] else { throw WKStreamError.invalid }
            let hash=SHA256.hash(data:try Data(contentsOf:URL(fileURLWithPath:path))).map{String(format:"%02x",$0)}.joined()
            guard hash==expected else { throw WKStreamError.invalid }
        }
    }
    func verifyInput() throws { try verify([native,capture,touch]) }
    func verifyProgram(forWindows windows: Bool = false) throws { try verify([companion,loader,try media(forWindows: windows)]) }
    func verifiedMicrophoneApp() throws -> URL? {
        if microphoneApp == nil && microphoneExecutableSHA256 == nil { return nil }
        guard let path = microphoneApp, let pin = microphoneExecutableSHA256 else { throw WKStreamError.invalid }
        let app = URL(fileURLWithPath: path, isDirectory: true)
        let executable = app.appendingPathComponent("Contents/MacOS/WiredKVMMicrophone")
        guard let bundle = Bundle(url: app), bundle.bundleIdentifier == "com.wiredkvm.microphone",
              bundle.executableURL?.standardizedFileURL == executable.standardizedFileURL,
              SHA256.hash(data: try Data(contentsOf: executable)).map({ String(format: "%02x", $0) }).joined() == pin
        else { throw WKStreamError.invalid }
        var code: SecStaticCode?
        guard SecStaticCodeCreateWithPath(app as CFURL, [], &code) == errSecSuccess,
              let code, SecStaticCodeCheckValidity(code, SecCSFlags(rawValue: kSecCSStrictValidate), nil) == errSecSuccess
        else { throw WKStreamError.invalid }
        return app
    }
    static func selfTest() throws {
        let root=FileManager.default.temporaryDirectory.appendingPathComponent("wk-portable-preflight-"+UUID().uuidString)
        try FileManager.default.createDirectory(at:root,withIntermediateDirectories:false)
        let input=root.appendingPathComponent("input");let body=Data("input-fixture".utf8);try body.write(to:input)
        defer {try? FileManager.default.removeItem(at:input);try? FileManager.default.removeItem(at:root)}
        let digest=SHA256.hash(data:body).map{String(format:"%02x",$0)}.joined()
        let r=CH32PortableRuntime(native:input.path,capture:input.path,companion:root.appendingPathComponent("missing-component").path,
            touch:input.path,loader:root.appendingPathComponent("missing-loader").path,asset:root.appendingPathComponent("missing-image").path,hashes:[input.path:digest])
        try r.verifyInput();var rejected=false;do{try r.verifyProgram()}catch{rejected=true};precondition(rejected)
        wkLog("PORTABLE_PREFLIGHT_PASS unavailable_program_keeps_input_valid=true")
    }
}

// Development launcher. Uses the same capture, absolute pointer, edge return,
// token validation and clipboard coordinator as the installed ESP32 product.
// It is built separately and never installs or starts itself during a build.
@MainActor
final class CH32Host {
    let clipboard = WKClipboardProcess()
    let diagnostics = WKClipboardDiagnostics()
    let pasteHUD = WKPasteProgressHUD()
    let native = Process(), input = Pipe(), output = Pipe()
    var buffer = "", stopping = false
    var signals: [DispatchSourceSignal] = []
    private var portable: CH32PortableRuntime?
    private var filePort = ""
    private var windowsTarget = false
    private var statusItem: NSStatusItem?
    private let prefs = UserDefaults(suiteName: "com.wiredkvm.controller.cross-os")!
    private func chooseTarget() -> String {
        if let id = prefs.string(forKey: "target"), ["mac", "windows"].contains(id) { return id }
        let alert = NSAlert()
        alert.messageText = "USB2 接的是哪种电脑？"
        alert.informativeText = "WiredKVM 会记住此选择，并为被控机提供对应的程序盘。以后可以在 KVM 菜单更改。"
        alert.addButton(withTitle: "Mac")
        alert.addButton(withTitle: "Windows")
        NSApp.activate(ignoringOtherApps: true)
        let id = alert.runModal() == .alertSecondButtonReturn ? "windows" : "mac"
        prefs.set(id, forKey: "target")
        return id
    }
    private func targetMenu() {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        item.button?.title = "KVM"
        let menu = NSMenu()
        menu.addItem(withTitle: "下次连接的目标系统", action: nil, keyEquivalent: "")
        for (name, id) in [("Mac", "mac"), ("Windows", "windows")] {
            let row = menu.addItem(withTitle: name, action: #selector(selectTarget(_:)), keyEquivalent: "")
            row.representedObject = id; row.target = self
            row.state = (prefs.string(forKey: "target") ?? "mac") == id ? .on : .off
        }
        let raw = menu.addItem(withTitle: "Windows 原样发送快捷键（下次连接）", action: #selector(toggleRaw(_:)), keyEquivalent: "")
        raw.target = self; raw.state = prefs.bool(forKey: "rawShortcuts") ? .on : .off
        item.menu = menu; statusItem = item
    }
    @objc private func selectTarget(_ item: NSMenuItem) {
        guard let id = item.representedObject as? String else { return }
        prefs.set(id, forKey: "target")
        for row in item.menu?.items ?? [] where row.representedObject != nil { row.state = row === item ? .on : .off }
    }
    @objc private func toggleRaw(_ item: NSMenuItem) {
        let raw = !prefs.bool(forKey: "rawShortcuts"); prefs.set(raw, forKey: "rawShortcuts"); item.state = raw ? .on : .off
    }
    private var programLoader: Process?
    private var loaderRetry: Timer?
    private var clipboardStarted = false
    private var socketURL: URL?
    private var helperHealth: Timer?
    private var microphoneProcess: NSRunningApplication?
    private var microphoneOpening = false
    private var microphoneRetryAt = 0.0
    private var captureStarted = false
    private var inputStatus: WKInputStatusWriter?
    private var inputAuthority = WKInputStateAuthorizer()
    func start(control: String, files: String, position: String, portable: CH32PortableRuntime? = nil,
               watched: Bool = false) throws {
        guard WKCH32Device.matches(path: control, role: "host", files: false),
              WKCH32Device.matches(path: files, role: "host") else { throw WKStreamError.invalid }
        let runtime = URL(fileURLWithPath: CommandLine.arguments[0]).deletingLastPathComponent()
        try portable?.verifyInput(); self.portable=portable;filePort=files
        if let path = ProcessInfo.processInfo.environment["WK_INPUT_STATUS_DIR"] {
            inputStatus = WKInputStatusWriter(directory: path)
        }
        let socket = try clipboard.prepare()
        socketURL=socket
        native.executableURL = portable.map{URL(fileURLWithPath:$0.native)} ?? runtime.appendingPathComponent("wiredkvm-native")
        native.arguments = ["--transport", "cdc:" + control, "--source", "macos", "--target", "desktop",
            "--absolute-mouse", "--position", position, "--capture", portable?.capture ?? runtime.appendingPathComponent("macos-capture").path]
        if portable?.diagnosticOnly != true { native.arguments! += ["--clipboard-socket", socket.path] }
        if let portable {
            var env = ProcessInfo.processInfo.environment
            env.removeValue(forKey: "WK_CH32_TARGET_PROFILE")
            env.removeValue(forKey: "WK_RAW_TOUCH_HELPER")
            if portable.windowsAsset != nil && portable.diagnosticOnly != true {
                windowsTarget = chooseTarget() == "windows"
                env["WK_CH32_TARGET_PROFILE"] = windowsTarget ? "windows" : "mac"
                env["WK_CROSS_RAW_SHORTCUTS"] = prefs.bool(forKey: "rawShortcuts") ? "1" : "0"
                targetMenu()
            }
            #if WK_BOOK_MICROPHONE
            if portable.windowsAsset == nil, portable.microphoneApp != nil, WKUSBDiscovery.hasHostMicrophone(controlPath: control) {
                env["WK_CH32_TARGET_PROFILE"] = "mac"
            }
            #endif
            if !windowsTarget {
                native.arguments! += ["--invert-scroll","--raw-touch",portable.touch]
                env["WK_RAW_TOUCH_PROTOCOL"]="2"; env["WK_RAW_TOUCH_HELPER"]=portable.touch
            }
            native.environment = env
        }
        native.standardInput = input; native.standardOutput = output; native.standardError = output
        WKClipboardProcess.prepareWriter(input)
        clipboard.onControl = { [weak self] line in
            guard let self, self.native.isRunning else { return }; _ = WKClipboardProcess.writeLine(line, to: self.input)
        }
        clipboard.onStatus = { wkLog($0) }
        clipboard.onDiagnostic = { [weak self] line in self?.diagnostics.record(line) }
        clipboard.onPasteProgress = { [weak self] in self?.pasteHUD.update($0) }
        output.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let data = handle.availableData
            if data.isEmpty { handle.readabilityHandler = nil; return }
            let text = String(decoding: data, as: UTF8.self)
            DispatchQueue.main.async { self?.consume(text) }
        }
        if !watched {
            native.terminationHandler = { [weak self] _ in DispatchQueue.main.async { self?.stop() } }
        }
        try native.run()
        if portable == nil { try clipboard.start(executable: runtime.appendingPathComponent("wiredkvm-companion"), socket: socket, ch32Files: files) }
        if portable != nil {
            helperHealth=Timer.scheduledTimer(withTimeInterval:2,repeats:true){[weak self] _ in
                Task {@MainActor [weak self] in
                    guard let self, !self.stopping, self.portable?.diagnosticOnly != true else {return}
                    if self.captureStarted, self.portable?.microphoneApp != nil, !self.windowsTarget,
                       self.microphoneProcess?.isTerminated != false,
                       ProcessInfo.processInfo.systemUptime >= self.microphoneRetryAt,
                       CFPreferencesGetAppBooleanValue("MicrophoneSharingEnabledV1" as CFString,
                                                       "com.wiredkvm.microphone" as CFString, nil) {
                        self.startMicrophoneMenu()
                    }
                    guard self.clipboardStarted,!self.clipboard.isRunning else{return}
                    self.clipboardStarted=false;self.startProgramLoader()
                }
            }
        }
        for number in watched ? [] : [SIGTERM, SIGINT] {
            signal(number, SIG_IGN); let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
            source.setEventHandler { [weak self] in self?.stop() }; source.resume(); signals.append(source)
        }
        wkLog("CH32 control started. Control + Option + Esc returns to this Mac.")
    }
    private func startProgramLoader() {
        guard let portable, !stopping, native.isRunning, !clipboardStarted, programLoader == nil else { return }
        let image: String
        do { try portable.verifyProgram(forWindows: windowsTarget); image = try portable.media(forWindows: windowsTarget) }
        catch { retryProgramLoader(); return }
        let process=Process();process.executableURL=URL(fileURLWithPath:portable.loader)
        process.arguments=["--load",image,"--port",filePort]
        process.standardInput=FileHandle.nullDevice;process.standardOutput=FileHandle.standardError;process.standardError=FileHandle.standardError
        process.terminationHandler = { [weak self] child in DispatchQueue.main.async {
            guard let self, !self.stopping else { return };self.programLoader=nil
            if child.terminationStatus==0, let socket=self.socketURL {
                if portable.diagnosticOnly == true { self.clipboardStarted=true;wkLog("CH32_PROBE_READY file_channel_released=true input_retained=true");return }
                do {
                    try self.clipboard.start(executable:URL(fileURLWithPath:portable.companion),socket:socket,ch32Files:self.filePort)
                    self.clipboardStarted=true;wkLog("CH32 portable clipboard started; native input retained")
                } catch { self.retryProgramLoader() }
            } else { self.retryProgramLoader() }
        } }
        do {try process.run();programLoader=process}
        catch {retryProgramLoader()}
    }
    private func startMicrophoneMenu() {
        guard !microphoneOpening, !windowsTarget, let runtime = portable, runtime.diagnosticOnly != true,
              runtime.microphoneApp != nil else { return }
        microphoneOpening = true
        microphoneRetryAt = ProcessInfo.processInfo.systemUptime + 15
        Task { @MainActor [weak self] in
            defer { self?.microphoneOpening = false }
            do {
                let url = try await Task.detached(priority: .utility) { try runtime.verifiedMicrophoneApp() }.value
                guard let self, !self.stopping, let url else { return }
                let configuration = NSWorkspace.OpenConfiguration()
                configuration.activates = false
                configuration.addsToRecentItems = false
                let app = try await NSWorkspace.shared.openApplication(at: url, configuration: configuration)
                guard app.bundleURL?.standardizedFileURL == url.standardizedFileURL else {
                    wkLog("CH32 microphone menu running from another bundle")
                    return
                }
                self.microphoneProcess = app
            } catch { wkLog("CH32 microphone menu unavailable") }
        }
    }
    private func retryProgramLoader() {
        guard !stopping else {return}
        wkLog("CH32 program channel waiting; native input remains active")
        loaderRetry=Timer.scheduledTimer(withTimeInterval:5,repeats:false){[weak self] _ in
            Task {@MainActor [weak self] in self?.startProgramLoader()}
        }
    }
    private func consume(_ text: String) {
        buffer += text
        while let end = buffer.firstIndex(of: "\n") {
            let line = String(buffer[..<end]); buffer.removeSubrange(...end)
            let prefix = "CPP_CLIPBOARD_INTENT "
            if let state = WKInputCaptureState.parse(line) {
                guard !stopping, native.isRunning,
                      let host = WKInputProcessStamp.read(getpid()),
                      let parent = WKInputProcessStamp.read(native.processIdentifier),
                      let capture = WKInputProcessStamp.read(state.pid),
                      let nativePath = native.executableURL?.path else { continue }
                let capturePath = portable?.capture ?? URL(fileURLWithPath: CommandLine.arguments[0])
                    .deletingLastPathComponent().appendingPathComponent("macos-capture").path
                let previous = inputAuthority.previous
                guard inputAuthority.accept(state, host: host, native: parent, capture: capture,
                    nativePath: nativePath, capturePath: capturePath) else { continue }
                if previous?.main != state.main || previous?.gesture != state.gesture { diagnostics.record(line) }
                inputStatus?.submit(WKInputStatusWriter.snapshot(host: host, capture: state))
            } else if line == "WK_INPUT_CAPTURE_STARTED" {
                diagnostics.record(line)
                if !captureStarted {
                    captureStarted = true
                    wkLog("CH32_CAPTURE_STARTED")
                    startProgramLoader()
                    startMicrophoneMenu()
                }
            }
            else if line.hasPrefix(prefix) { clipboard.sendIntent(String(line.dropFirst(prefix.count))) }
            else if line.hasPrefix("CPP_WIREDKVM_FAILURE") || line.hasPrefix("CPP_USB_HID") { diagnostics.record(line); wkLog(line) }
            else { diagnostics.record(line) }
        }
        if buffer.utf8.count > 16384 { buffer = "" }
    }
    func closeSession() {
        guard !stopping else { return }; stopping = true
        loaderRetry?.invalidate();loaderRetry=nil
        helperHealth?.invalidate();helperHealth=nil
        if let programLoader,programLoader.isRunning{programLoader.terminate()}
        clipboard.stop(); output.fileHandleForReading.readabilityHandler = nil
        if native.isRunning { native.terminate() }
        if let statusItem { NSStatusBar.system.removeStatusItem(statusItem); self.statusItem = nil }
    }
    func stop() {
        closeSession()
        NSApplication.shared.terminate(nil)
    }
}

// The portable launcher has no login service. Re-discover both interfaces as
// a pair; wait for the previous input process to exit before handing off.
@MainActor private final class CH32Standalone: NSObject, NSApplicationDelegate {
    struct Ports: Equatable {
        let control, files: String
        static func discover() -> Ports? {
            let ports = WKUSBDiscovery.ports()
            guard let c = WKUSBDiscovery.unique(role: "host", files: false, inventory: ports),
                  let f = WKUSBDiscovery.unique(role: "host", files: true, inventory: ports) else { return nil }
            return Ports(control: c, files: f)
        }
    }
    struct Session {
        let running: () -> Bool
        let close: () -> Void
    }
    private let discover: () -> Ports?
    private let connect: (Ports) throws -> Session
    private var session: Session?, connectedPorts: Ports?
    private var nextAttempt: Double = 0
    private var opening = false, stopping = false
    init(discover: @escaping () -> Ports?, connect: @escaping (Ports) throws -> Session) {
        self.discover = discover; self.connect = connect
    }
    func poll(_ now: Double) {
        guard !stopping, !opening else { return }
        let found = discover()
        if let session {
            if !session.running() {
                session.close(); self.session = nil; connectedPorts = nil
                nextAttempt = now + 1
            } else if connectedPorts != nil && found != connectedPorts {
                connectedPorts = nil; session.close()
            }
            return
        }
        guard now >= nextAttempt, let found else { return }
        opening = true
        defer { opening = false }
        do {
            let live = try connect(found)
            if stopping { live.close(); return }
            session = live; connectedPorts = found
        } catch {
            nextAttempt = now + 2
            wkLog("CH32 standalone waiting to reconnect")
        }
    }
    func finish() {
        stopping = true
        session?.close()
    }
    private static func acquireLock(in directory: URL) -> Int32? {
        let path = directory.appendingPathComponent("wiredkvm-standalone.lock").path
        let fd = Darwin.open(path, O_RDWR | O_CREAT | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC, 0o600)
        guard fd >= 0 else { return nil }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_uid == getuid(), info.st_mode & S_IFMT == S_IFREG,
              info.st_mode & 0o077 == 0, info.st_nlink == 1, flock(fd, LOCK_EX | LOCK_NB) == 0
        else { Darwin.close(fd); return nil }
        return fd
    }
    func applicationWillTerminate(_ notification: Notification) { finish() }
    func run() {
        guard let lock = Self.acquireLock(in: FileManager.default.temporaryDirectory) else {
            wkLog("CH32 standalone watcher lock unavailable"); return
        }
        defer { Darwin.close(lock) }
        let app = NSApplication.shared
        app.delegate = self
        let signals = [SIGINT, SIGTERM, SIGHUP].map { number -> DispatchSourceSignal in
            signal(number, SIG_IGN)
            let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
            source.setEventHandler { app.terminate(nil) }
            source.resume()
            return source
        }
        let timer = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.poll(ProcessInfo.processInfo.systemUptime) }
        }
        wkLog("CH32 standalone waiting for USB1")
        withExtendedLifetime(signals) { app.run() }
        timer.invalidate()
        finish()
    }
    static func selfTest() {
        let lockDir = FileManager.default.temporaryDirectory.appendingPathComponent("wk-standalone-" + UUID().uuidString)
        try! FileManager.default.createDirectory(at: lockDir, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: lockDir) }
        let firstLock = acquireLock(in: lockDir)!
        precondition(acquireLock(in: lockDir) == nil); Darwin.close(firstLock)
        Darwin.close(acquireLock(in: lockDir)!)
        let first = Ports(control: "/fake/A", files: "/fake/B")
        let second = Ports(control: "/fake/C", files: "/fake/D")
        var found: Ports?, starts: [Ports] = [], closes = 0
        var childRunning = false, initiallyBusy = true
        let watch = CH32Standalone(discover: {found}, connect: { ports in
            starts.append(ports)
            if initiallyBusy { initiallyBusy = false; throw WKStreamError.invalid }
            precondition(!childRunning); childRunning = true
            var closed = false
            return Session(running: { childRunning }, close: {
                if !closed { closes += 1; closed = true }
            })
        })
        watch.poll(0); watch.poll(20); precondition(starts.isEmpty)
        found = first
        watch.poll(21); watch.poll(21.5); precondition(starts == [first])
        watch.poll(23); watch.poll(24); precondition(starts == [first, first])
        found = nil; watch.poll(25); found = second; watch.poll(26)
        precondition(closes == 1 && starts.count == 2)
        childRunning = false; watch.poll(27); watch.poll(28)
        precondition(starts == [first, first, second])
        // A failed child on the same device also starts a fresh session.
        childRunning = false; watch.poll(29); watch.poll(30); precondition(starts.count == 4)
        watch.finish(); childRunning = false; watch.poll(40)
        precondition(starts.count == 4 && closes == 3)
        wkLog("STANDALONE_WATCH_PASS absent hotplug child-exit backoff stop")
    }
}

@main struct CH32HostMain {
    @MainActor static func main() {
        let args = Array(CommandLine.arguments.dropFirst())
        if args.count == 2, args[0] == "--set-target", ["mac","windows"].contains(args[1]) {
            UserDefaults(suiteName: "com.wiredkvm.controller.cross-os")!.set(args[1], forKey: "target"); return
        }
        if args == ["--self-test"] {
            CH32Standalone.selfTest()
            do { try WKInputStatusWriter.selfTest();try CH32PortableRuntime.selfTest();try WKClipboardProcess.selfTest() } catch { wkLog("CH32 GUI test failed: \(error)"); exit(1) }
            return
        }
        if args == ["--self-test-input-status"] {
            do { try WKInputStatusWriter.selfTest() } catch { wkLog("Input status test failed"); exit(1) }
            return
        }
        if args.count == 2 && args[0] == "--check-runtime" {
            do {
                let r = try CH32PortableRuntime.load(from: URL(fileURLWithPath: args[1]))
                try r.verifyInput(); try r.verifyProgram()
                if r.windowsAsset != nil { try r.verifyProgram(forWindows: true) }
                _ = try r.verifiedMicrophoneApp()
                print("RUNTIME_HASHES_OK")
            } catch { wkLog("Invalid runtime or image hash"); exit(1) }
            return
        }
        if args == ["--self-test-standalone"] { CH32Standalone.selfTest(); return }
        if args.count==2 && ["--runtime-config","--watch-runtime"].contains(args[0]) {
            let app=NSApplication.shared;app.setActivationPolicy(.accessory);let host=CH32Host()
            do {
                let runtime=try CH32PortableRuntime.load(from:URL(fileURLWithPath:args[1]))
                try runtime.verifyInput()
                if args[0] == "--watch-runtime" || (runtime.windowsAsset != nil && ProcessInfo.processInfo.environment["WK_INPUT_STATUS_DIR"] == nil) {
                    let watch = CH32Standalone(discover: CH32Standalone.Ports.discover) { ports in
                        let live = CH32Host()
                        do {
                            try live.start(control:ports.control,files:ports.files,position:"right",portable:runtime,watched:true)
                            return .init(running: { live.native.isRunning }, close: { live.closeSession() })
                        } catch { live.closeSession(); throw error }
                    }
                    watch.run(); return
                }
                guard let control=WKUSBDiscovery.unique(role:"host",files:false),let files=WKUSBDiscovery.unique(role:"host",files:true) else {throw WKStreamError.invalid}
                try host.start(control:control,files:files,position:"right",portable:runtime)
            } catch {wkLog("CH32 portable runtime failed preflight");host.stop();exit(1)}
            withExtendedLifetime(host){app.run()};return
        }
        guard args.count == 2 || args.count == 3, args.count < 3 || ["left", "right"].contains(args[2]) else {
            wkLog("usage: wiredkvm-ch32-host CONTROL_CDC_PATH FILE_CDC_PATH [left|right]"); exit(2)
        }
        let app = NSApplication.shared; app.setActivationPolicy(.accessory)
        let host = CH32Host()
        do { try host.start(control: args[0], files: args[1], position: args.count == 3 ? args[2] : "right") }
        catch { wkLog("CH32 host start failed: \(error)"); host.stop(); exit(1) }
        withExtendedLifetime(host) { app.run() }
    }
}
