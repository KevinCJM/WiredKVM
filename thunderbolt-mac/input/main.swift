import AppKit
import ApplicationServices
import Carbon
import Darwin

private struct PasteTarget {
    let token: UInt64
    let pid: pid_t
    let element: AXUIElement?
    let window: AXUIElement?
    init?() {
        guard let app = NSWorkspace.shared.frontmostApplication else { return nil }
        pid = app.processIdentifier
        let ax = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(ax, 0.08)
        func attr(_ name: String) -> AXUIElement? {
            var v: CFTypeRef?
            guard AXUIElementCopyAttributeValue(ax, name as CFString, &v) == .success, let v,
                  CFGetTypeID(v) == AXUIElementGetTypeID() else { return nil }
            return (v as! AXUIElement)
        }
        element = attr(kAXFocusedUIElementAttribute); window = attr(kAXFocusedWindowAttribute)
        token = UInt64.random(in: 1..<(1 << 53))
    }
    func matches(_ other: PasteTarget) -> Bool {
        func same(_ a: AXUIElement?, _ b: AXUIElement?) -> Bool {
            if let a, let b { return CFEqual(a, b) }
            return a == nil && b == nil
        }
        return pid == other.pid && same(element, other.element) && same(window, other.window)
    }
}

final class Adapter {
    let book: Bool, side: String
    let injector = Injector()
    var online = false, remote = false
    var route = "none", reason = "starting", edgeArmed = true
    var tap: CFMachPort?, gestureTap: CFMachPort?
    var stoppedByUser = false, gestureStoppedByUser = false
    var nextTapAttempt = 0.0
    var gestureAvailable: Bool {
        guard let gestureTap, !gestureStoppedByUser, CFMachPortIsValid(gestureTap) else { return false }
        return CGEvent.tapIsEnabled(tap: gestureTap)
    }
    var sleeping = false, inactive = false, locked = false
    var cursorDetached = false, cursorHidden = false, yAtEntry = 0.5
    var localKeys = Set<Int>(), withheldV = false
    var consumedEscape = false
    private var pending: PasteTarget?
    private var selection: (revision: Int, time: Double)?
    var sources = [DispatchSourceSignal]()
    var tokenObservers = [NSObjectProtocol]()
    var lastReady = "", stopping = false
    var writer: (Row) -> Void = { _ in }
    var pasteboardRevision: () -> Int = { NSPasteboard.general.changeCount }
    var healthy: Bool { reason == "ok" }
    var touch: TouchStream { TouchStream.shared }
    init(_ side: String) { self.side = side; book = side == "book" }

    func ready() {
        let gesture = book ? (gestureAvailable ? touch.status : "gesture-tap-unavailable") : "shortcuts"
        let snapshot = reason + "/" + gesture
        if lastReady != snapshot {
            lastReady = snapshot; writer(["kind":"ready", "role":side, "ready":healthy, "reason":reason, "gesture":gesture])
        }
    }

    func foregroundSession() -> Bool {
        guard let session = CGSessionCopyCurrentDictionary() as? [String: Any] else { return false }
        return session["kCGSSessionOnConsoleKey"] as? Bool == true &&
            session["kCGSessionLoginDoneKey"] as? Bool == true &&
            (session["CGSSessionScreenIsLocked"] as? Bool ?? false) == false
    }

    func refresh() {
        if !AXIsProcessTrusted() { reason = "accessibility-permission" }
        else if !CGPreflightPostEventAccess() { reason = "event-post-permission" }
        else if stoppedByUser { reason = "tap-user-disabled" }
        else if sleeping || inactive || locked { reason = "session-inactive" }
        else if IsSecureEventInputEnabled() { reason = "secure-input" }
        else if foregroundSession() {
            if let port = tap, !CFMachPortIsValid(port) { tap = nil }
            if let port = gestureTap, !CFMachPortIsValid(port) { gestureTap = nil }
            let mainOk = tap.map { CGEvent.tapIsEnabled(tap: $0) } ?? false
            let needGesture = book && !gestureStoppedByUser && !gestureAvailable
            if !mainOk || needGesture {
                if remote && (!mainOk || (needGesture && touch.status != "idle")) { relinquish(y: yAtEntry) }
                let now = ProcessInfo.processInfo.systemUptime
                if now >= nextTapAttempt {
                    nextTapAttempt = now + 2
                    if let tap, !mainOk { CGEvent.tapEnable(tap: tap, enable: true) }
                    if let gestureTap, needGesture { CGEvent.tapEnable(tap: gestureTap, enable: true) }
                    if tap == nil || (needGesture && gestureTap == nil) { installTap() }
                }
            }
            if let tap, CFMachPortIsValid(tap), CGEvent.tapIsEnabled(tap: tap) { reason = "ok" }
            else { reason = "event-tap-unavailable" }
        } else { reason = "session-inactive" }
        if !healthy {
            relinquish(y: yAtEntry); cancelPending(); localKeys.removeAll(); edgeArmed = false
        }
        ready()
    }

    func postInput(_ row: Row) { writer(["kind":"input", "event":row]) }

    func armBook(_ p: CGPoint) -> Bool {
        guard book, online, healthy, !remote, edgeArmed else { return false }
        injector.desktop = Desktop(); yAtEntry = injector.desktop.fraction(p, left: false)
        guard CGAssociateMouseAndMouseCursorPosition(0) == .success else { return false }
        cursorDetached = true
        cursorHidden = CGDisplayHideCursor(kCGNullDirectDisplay) == .success
        if !cursorHidden { NSCursor.hide() }
        cancelPending(); remote = true; edgeArmed = false
        writer(["kind":"focus", "remote":true, "y":yAtEntry])
        if gestureAvailable {
            DispatchQueue.main.async { [weak self] in
                if let self, self.remote, self.healthy, !IsSecureEventInputEnabled() { self.touch.enable() }
            }
        }
        return true
    }

    func dropFocus(y: Double) {
        guard remote else { return }
        remote = false; cancelPending(); withheldV = false; edgeArmed = false
        injector.release()
        if book {
            if cursorDetached { _ = CGAssociateMouseAndMouseCursorPosition(1); cursorDetached = false }
            if cursorHidden { _ = CGDisplayShowCursor(kCGNullDirectDisplay); cursorHidden = false }
            else { NSCursor.unhide() }
            _ = CGWarpMouseCursorPosition(injector.desktop.point(left: false, y: y))
            // Restore the user's cursor before asking the hardware observer to stop.
            touch.disable()
        }
    }

    func relinquish(y: Double) {
        guard remote else { return }
        dropFocus(y: y)
        if book { writer(["kind":"focus","remote":false,"y":y]) }
        else { writer(["kind":"return","y":y]) }
    }

    func cancelPending() {
        if let pending {
            self.pending = nil
            writer(["kind":"cancel", "side":side, "token":pending.token])
        }
    }

    // Called on the target Mac for both a physical and a forwarded keyboard.
    func intercept(_ t: CGEventType, _ code: Int, _ flags: CGEventFlags, _ repeated: Bool) -> Bool {
        if code == 9 && withheldV {
            if t == .keyUp { withheldV = false }
            return true
        }
        guard t == .keyDown else { return false }
        let mods: CGEventFlags = [.maskShift, .maskCommand, .maskControl, .maskAlternate]
        if !repeated { cancelPending() }
        guard !repeated, flags.intersection(mods) == .maskCommand, code == 9, online,
              route != "none", route != side else { return false }
        if let selection, ProcessInfo.processInfo.systemUptime - selection.time < 1,
           pasteboardRevision() != selection.revision { return false }
        guard let target = PasteTarget() else { return false }
        pending = target; withheldV = true
        writer(["kind":"paste","side":side,"token":target.token]); return true
    }

    func select(_ t: CGEventType, _ code: Int, _ flags: CGEventFlags, _ repeated: Bool, target: String) {
        guard online, t == .keyDown, !repeated, code == 8 || code == 7,
              flags.intersection([.maskShift,.maskCommand,.maskControl,.maskAlternate]) == .maskCommand else { return }
        let baseline = pasteboardRevision()
        selection = (baseline, ProcessInfo.processInfo.systemUptime)
        writer(["kind":"select","side":target,"op":code == 8 ? "copy":"cut","baseline":baseline])
    }

    func capture(_ t: CGEventType, _ e: CGEvent, gesture: Bool) -> Bool {
        if t == .tapDisabledByTimeout || t == .tapDisabledByUserInput {
            relinquish(y: yAtEntry)
            if t == .tapDisabledByUserInput {
                if gesture { gestureStoppedByUser = true } else { stoppedByUser = true }
            } else if let port = gesture ? gestureTap : tap { CGEvent.tapEnable(tap: port, enable: true) }
            refresh(); return false
        }
        guard e.getIntegerValueField(.eventSourceUserData) != marker else { return false }
        guard healthy, online else { return false }
        if IsSecureEventInputEnabled() || (keys.contains(t) && !foregroundSession()) { refresh(); return false }
        if gesture { return book && remote }
        let code = Int(e.getIntegerValueField(.keyboardEventKeycode)), repeated = e.getIntegerValueField(.keyboardEventAutorepeat) != 0
        if t == .keyUp && code == 53 && consumedEscape { consumedEscape = false; return true }
        if remote, t == .keyDown, code == 53, e.flags.intersection([.maskControl,.maskAlternate,.maskCommand]) == [.maskControl,.maskAlternate] {
            consumedEscape = true; relinquish(y: yAtEntry); return true
        }
        if book && remote {
            if let row = encodeEvent(e) {
                postInput(row)
            }
            return true
        }
        if keys.contains(t) {
            if t == .keyDown { localKeys.insert(code) } else if t == .keyUp { localKeys.remove(code) }
            if intercept(t, code, e.flags, repeated) { return true }
            select(t, code, e.flags, repeated, target: side)
        }
        if buttonDowns.contains(t) { cancelPending() }
        if moves.contains(t) {
            let dx = e.getIntegerValueField(.mouseEventDeltaX), p = e.location
            if book {
                let edge = injector.desktop.edge(left: false)
                if p.x <= edge.maxX - 24 { edgeArmed = true }
                if t == .mouseMoved, edgeArmed, dx > 0, p.x >= edge.maxX - 2, p.y >= edge.minY, p.y < edge.maxY,
                   localKeys.isEmpty, NSEvent.pressedMouseButtons == 0,
                   e.flags.intersection([.maskShift,.maskCommand,.maskControl,.maskAlternate]).isEmpty { return armBook(p) }
            } else if remote {
                injector.position = p
                let left = injector.desktop.edge(left: true)
                if t == .mouseMoved, dx < 0, p.x <= left.minX + 1, left.minY <= p.y, p.y < left.maxY, injector.heldButtons.isEmpty {
                    relinquish(y: injector.desktop.fraction(p, left: true))
                }
            }
        }
        return false
    }

    func receive(_ r: Row) {
        guard let kind = r["kind"] as? String else { return }
        let y = min(1, max(0, r["y"] as? Double ?? yAtEntry))
        switch kind {
        case "online":
            online = r["value"] as? Bool == true
            // This helper belongs to one authenticated connection. A temporary
            // secure-input/lock gate suspends use of the worker's last route.
            // A fresh connection starts a new helper with route = "none".
            if !online { dropFocus(y: y); cancelPending(); selection = nil; localKeys.removeAll(); withheldV = false }
        case "route":
            if let value = r["source"] as? String, ["book","mini","none"].contains(value) { route = value; selection = nil }
        case "focus":
            guard !book else { return }
            if r["remote"] as? Bool == true {
                refresh()
                guard healthy, online else { writer(["kind":"return","y":y]); return }
                cancelPending(); injector.release(); injector.desktop = Desktop()
                injector.position = injector.desktop.point(left: true, y: y)
                guard CGWarpMouseCursorPosition(injector.position) == .success else { writer(["kind":"return","y":y]); return }
                yAtEntry = y; remote = true
            } else { dropFocus(y: y) }
        case "return": if book { dropFocus(y: y) }
        case "cancel":
            if let token = r["token"] as? UInt64, pending?.token == token { pending = nil }
        case "replay":
            guard r["side"] as? String == side, let token = r["token"] as? UInt64,
                  let saved = pending, token == saved.token else { return }
            pending = nil; refresh()
            guard healthy, online, !(book && remote), let current = PasteTarget(), saved.matches(current) else { return }
            injector.shortcut(key: 9, flags: .maskCommand)
        case "input":
            guard !book, remote, healthy, online, let event = r["event"] as? Row else { return }
            if IsSecureEventInputEnabled() || (event["type"] as? String == "key" && !foregroundSession()) { refresh(); return }
            if event["type"] as? String == "key", let type = numeric(event,"t",10...12), let t = CGEventType(rawValue: UInt32(type)),
               let code = numeric(event,"code",0...127), let flags = numeric(event, "flags",0...0xffffffff) {
                let f = CGEventFlags(rawValue: UInt64(flags)), repeated = numeric(event,"repeat",0...1) == 1
                if intercept(t, code, f, repeated) { return }
                select(t, code, f, repeated, target: side)
            } else if (event["type"] as? String == "button" && event["down"] as? Bool == true) || event["type"] as? String == "gesture" { cancelPending() }
            injector.apply(event) { [weak self] p in
                if let self { self.relinquish(y: self.injector.desktop.fraction(p, left: true)) }
            }
        default: break
        }
    }

    func installTap() {
        func create(_ events: [CGEventType], _ fn: CGEventTapCallBack, _ point: CGEventTapLocation) -> CFMachPort? {
            let mask = events.reduce(CGEventMask(0)) { $0 | 1 << $1.rawValue }
            guard let port = CGEvent.tapCreate(tap: point, place: .headInsertEventTap, options: .defaultTap,
                                               eventsOfInterest: mask, callback: fn, userInfo: Unmanaged.passUnretained(self).toOpaque()),
                  let src = CFMachPortCreateRunLoopSource(nil, port, 0) else { return nil }
            CFRunLoopAddSource(CFRunLoopGetMain(), src, .commonModes)
            CGEvent.tapEnable(tap: port, enable: true)
            return port
        }
        if tap == nil { tap = create(moves + buttons + keys + [.scrollWheel], mainTap, .cghidEventTap) }
        if book && !gestureStoppedByUser && gestureTap == nil { gestureTap = create(gestureTypes, privateTap, .cgSessionEventTap) }
    }

    func start() {
        touch.onStatus = { [weak self] in self?.ready() }
        touch.onSwipe = { [weak self] action in
            guard let self, self.book, self.healthy, self.online, self.remote else { return }
            if IsSecureEventInputEnabled() { self.refresh(); return }
            self.postInput(["type":"gesture","action":action])
        }
        refresh()
        let ws = NSWorkspace.shared.notificationCenter, distributed = DistributedNotificationCenter.default()
        func observe(_ center: NotificationCenter, _ name: Notification.Name, _ f: @escaping () -> Void) {
            tokenObservers.append(center.addObserver(forName: name, object: nil, queue: .main) { _ in f() })
        }
        observe(ws, NSWorkspace.willSleepNotification) { self.sleeping = true; self.refresh() }
        observe(ws, NSWorkspace.didWakeNotification) { self.sleeping = false; self.refresh() }
        observe(ws, NSWorkspace.sessionDidResignActiveNotification) { self.inactive = true; self.refresh() }
        observe(ws, NSWorkspace.sessionDidBecomeActiveNotification) { self.inactive = false; self.refresh() }
        observe(ws, NSWorkspace.didActivateApplicationNotification) { self.cancelPending() }
        observe(distributed, Notification.Name("com.apple.screenIsLocked")) { self.locked = true; self.refresh() }
        observe(distributed, Notification.Name("com.apple.screenIsUnlocked")) { self.locked = false; self.refresh() }
        observe(NotificationCenter.default, NSApplication.didChangeScreenParametersNotification) { self.injector.desktop = Desktop() }
        Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { _ in self.refresh() }.tolerance = 0.04
        for sig in [SIGTERM, SIGINT, SIGHUP] {
            signal(sig, SIG_IGN)
            let src = DispatchSource.makeSignalSource(signal: sig, queue: .main)
            src.setEventHandler { self.shutdown() }; src.resume(); sources.append(src)
        }
    }

    func shutdown() {
        guard !stopping else { return }
        stopping = true; relinquish(y: yAtEntry); cancelPending(); injector.release()
        if let tap { CFMachPortInvalidate(tap) }; if let gestureTap { CFMachPortInvalidate(gestureTap) }
        CFRunLoopStop(CFRunLoopGetMain())
    }
}

private let mainTap: CGEventTapCallBack = { _, t, e, ptr in
    guard let ptr else { return Unmanaged.passUnretained(e) }
    return Unmanaged<Adapter>.fromOpaque(ptr).takeUnretainedValue().capture(t, e, gesture: false) ? nil : Unmanaged.passUnretained(e)
}
private let privateTap: CGEventTapCallBack = { _, t, e, ptr in
    guard let ptr else { return Unmanaged.passUnretained(e) }
    return Unmanaged<Adapter>.fromOpaque(ptr).takeUnretainedValue().capture(t, e, gesture: true) ? nil : Unmanaged.passUnretained(e)
}

// The menu app invokes these modes only for setup. The exact signed helper
// that creates the runtime event tap asks TCC, then exits without capturing.
if CommandLine.arguments.count == 2,
   ["--permissions","--request-accessibility","--request-monitoring"].contains(CommandLine.arguments[1]) {
    switch CommandLine.arguments[1] {
    case "--request-accessibility":
        if !AXIsProcessTrusted() {
            let options = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
            _ = AXIsProcessTrustedWithOptions(options)
        } else if !CGPreflightPostEventAccess() {
            _ = CGRequestPostEventAccess()
        }
    case "--request-monitoring":
        if !CGPreflightListenEventAccess() { _ = CGRequestListenEventAccess() }
    default: break
    }
    let permissions = ["accessibility":AXIsProcessTrusted(), "post":CGPreflightPostEventAccess(), "listen":CGPreflightListenEventAccess()]
    if var output = try? JSONSerialization.data(withJSONObject: permissions) {
        output.append(10); FileHandle.standardOutput.write(output)
    }
    exit(0)
}
if CommandLine.arguments.dropFirst().elementsEqual(["--self-test"]) { selfTest(); exit(0) }
guard CommandLine.arguments.count == 2, ["book","mini"].contains(CommandLine.arguments[1]) else {
    fputs("usage: tb-input book|mini|--self-test\n", stderr); exit(64)
}
let adapter = Adapter(CommandLine.arguments[1])
signal(SIGPIPE, SIG_IGN)
// Never let a blocked parent stall the HID callback. A full pipe relinquishes
// ownership and closes the session; the peer releases any keys it received.
_ = fcntl(STDOUT_FILENO, F_SETFL, fcntl(STDOUT_FILENO, F_GETFL) | O_NONBLOCK)
var brokenOutput = false
adapter.writer = { row in
    guard !brokenOutput, var bytes = try? JSONSerialization.data(withJSONObject: row) else { return }
    bytes.append(10)
    let n = bytes.withUnsafeBytes { Darwin.write(STDOUT_FILENO, $0.baseAddress, $0.count) }
    if n != bytes.count {
        brokenOutput = true
        DispatchQueue.main.async { adapter.shutdown() }
    }
}
let stdinSource = DispatchSource.makeReadSource(fileDescriptor: STDIN_FILENO, queue: .main)
var incoming = Data()
stdinSource.setEventHandler {
    var buf = [UInt8](repeating: 0, count: 16384)
    let n = Darwin.read(STDIN_FILENO, &buf, buf.count)
    if n <= 0 {
        if n == 0 || errno != EINTR { adapter.shutdown() }
        return
    }
    incoming.append(contentsOf: buf.prefix(n))
    while let i = incoming.firstIndex(of: 10) {
        let line = Data(incoming[..<i]); incoming.removeSubrange(...i)
        guard line.count <= 4096, let row = (try? JSONSerialization.jsonObject(with: line)) as? Row else { adapter.shutdown(); return }
        adapter.receive(row)
    }
    if incoming.count > 4096 { adapter.shutdown() }
}
stdinSource.resume()
adapter.start()
CFRunLoopRun()
