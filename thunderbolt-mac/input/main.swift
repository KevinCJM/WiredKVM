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

enum PasteKeyboard { case local, forwarded }

// The helper runs behind the user's foreground app. Disassociating alone
// does not guarantee WindowServer will keep the Book pointer stationary.
final class BookCursor {
    private(set) var anchor: CGPoint?
    var associate: (boolean_t) -> CGError = CGAssociateMouseAndMouseCursorPosition
    var warp: (CGPoint) -> CGError = CGWarpMouseCursorPosition
    var hide: () -> (() -> Void) = {
        let displayHidden = CGDisplayHideCursor(kCGNullDirectDisplay) == .success
        NSCursor.hide()
        return {
            NSCursor.unhide()
            if displayHidden { _ = CGDisplayShowCursor(kCGNullDirectDisplay) }
        }
    }
    private var show: (() -> Void)?

    func pin(on desktop: Desktop, y: Double) -> Bool {
        var target = desktop.point(left: false, y: y)
        let edge = desktop.edge(left: false)
        target.x = max(edge.minX, edge.maxX - 16)
        target.y = target.y.rounded()
        if target == anchor { return true }
        guard warp(target) == .success else { return false }
        anchor = target
        return true
    }

    func acquire(on desktop: Desktop, y: Double) -> Bool {
        guard anchor == nil, associate(0) == .success else { return false }
        guard pin(on: desktop, y: y) else { _ = associate(1); return false }
        show = hide()
        return true
    }

    func hold(at location: CGPoint) -> Bool {
        guard let anchor else { return false }
        if abs(location.x - anchor.x) <= 0.5 && abs(location.y - anchor.y) <= 0.5 { return true }
        return warp(anchor) == .success
    }

    func release(at point: CGPoint) {
        guard anchor != nil else { return }
        anchor = nil
        _ = associate(1)
        _ = warp(point)
        show?(); show = nil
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
    var wakeCapable = false
    let lockSource = BookLockPointer()
    let lockReceiver = LockPointerReceiver()
    let edgeWakeIntent = EdgeWakeIntent()
    private var nextPointerWakeCheck = 0.0
    private let pointerWakeInterval = 2.5
    private var nextEdgeWake = 0.0
    private let displayWake = DisplayWake()
    var readDisplaySleep: () -> Bool? = DisplayWake.screensSleeping
    var wakeScreen: (() -> Void)?
    var wakeClock: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    private var screensAsleep: Bool?
    private var wakeRequestedAt: TimeInterval?
    private var awakeSamples = 0
    private var needsEntryWarp = false
    let bookCursor = BookCursor()
    var yAtEntry = 0.5
    var localKeys = Set<Int>()
    var withheldPaste = Set<PasteKeyboard>()
    var consumedEscape = false
    private var pending: PasteTarget?
    private var selection: (revision: Int, time: Double)?
    var sources = [DispatchSourceSignal]()
    var tokenObservers = [NSObjectProtocol]()
    var lastReady = "", stopping = false
    private var leftDesktopActions: UInt64 = 0, rightDesktopActions: UInt64 = 0
    private var desktopGesture: Row?
    var writer: (Row) -> Void = { _ in }
    var pasteboardRevision: () -> Int = { NSPasteboard.general.changeCount }
    var healthy: Bool { reason == "ok" }
    var lockPointerRuntimeAllowed: Bool {
        !book && !sleeping && screensAsleep != true && !stopping && !stoppedByUser &&
            (reason == "session-inactive" || reason == "secure-input")
    }
    var touch: TouchStream { TouchStream.shared }
    init(_ side: String) { self.side = side; book = side == "book" }

    func ready(force: Bool = false) {
        let gesture = book ? (gestureAvailable ? touch.status : "gesture-tap-unavailable") : injector.gestureStatus
        let canWake = !book && !sleeping
        let consoleLocked = !book && !sleeping && !stopping &&
            (reason == "session-inactive" || reason == "secure-input") && lockReceiver.lockedConsole()
        let canMoveLocked = consoleLocked && lockPointerRuntimeAllowed && lockReceiver.authorized()
        if !book && !canMoveLocked { lockReceiver.revoke(write: writer) }
        let snapshot = "\(reason)/\(gesture)/\(canWake)/\(canMoveLocked)/\(consoleLocked)"
        if force || lastReady != snapshot {
            var report: Row = ["kind":"ready", "role":side, "ready":healthy, "reason":reason, "gesture":gesture, "wakeDisplay":canWake]
            if consoleLocked { report["consoleLocked"] = true }
            if canMoveLocked { report["lockPointer"] = true }
            if let desktopGesture { report["desktopGesture"] = desktopGesture }
            lastReady = snapshot; writer(report)
        }
    }

    private func reportDesktopGesture(_ action: String, result: String) {
        switch action {
        case "spaceLeft": leftDesktopActions += 1
        case "spaceRight": rightDesktopActions += 1
        default: return
        }
        desktopGesture = ["action":action, "result":result, "left":leftDesktopActions, "right":rightDesktopActions]
        ready(force: true)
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
                    if !mainOk { tap = reenableTap(tap) }
                    if needGesture { gestureTap = reenableTap(gestureTap) }
                    if tap == nil || (needGesture && gestureTap == nil) { installTap() }
                }
            }
            if let tap, CFMachPortIsValid(tap), CGEvent.tapIsEnabled(tap: tap) { reason = "ok" }
            else { reason = "event-tap-unavailable" }
        } else { reason = "session-inactive" }
        if !healthy {
            edgeWakeIntent.cancel()
            finishBookLockPointer()
            relinquish(y: yAtEntry); cancelPending(); localKeys.removeAll(); edgeArmed = false
        }
        if lockSource.expired(at: wakeClock()) { finishBookLockPointer() }
        if book { continueEdgeWake() }
        if book && remote && online && healthy && gestureAvailable && touch.status == "idle" {
            touch.enable()
        }
        ready()
    }

    func postInput(_ row: Row) { writer(["kind":"input", "event":row]) }

    func armBook(_ p: CGPoint, on desktop: Desktop = Desktop()) -> Bool {
        guard book, online, healthy, !remote, edgeArmed else { return false }
        injector.desktop = desktop; yAtEntry = desktop.fraction(p, left: false)
        guard bookCursor.acquire(on: desktop, y: yAtEntry) else { return false }
        cancelPending(); remote = true; edgeArmed = false
        // The focus message itself requests display wake on the mini.
        nextPointerWakeCheck = wakeClock() + pointerWakeInterval
        writer(["kind":"focus", "remote":true, "y":yAtEntry])
        if gestureAvailable {
            DispatchQueue.main.async { [weak self] in
                if let self, self.remote, self.healthy, !IsSecureEventInputEnabled() { self.touch.enable() }
            }
        }
        return true
    }

    func dropFocus(y: Double) {
        needsEntryWarp = false
        wakeRequestedAt = nil
        awakeSamples = 0
        guard remote else { return }
        remote = false; cancelPending(); withheldPaste.remove(.forwarded); edgeArmed = false
        injector.release()
        if book {
            bookCursor.release(at: injector.desktop.point(left: false, y: y))
            // Restore the user's cursor before asking the hardware observer to stop.
            touch.disable()
        }
    }

    func updateDesktop(_ desktop: Desktop) {
        edgeWakeIntent.cancel()
        finishBookLockPointer()
        if !book { lockReceiver.revoke(write: writer) }
        injector.desktop = desktop
        if book && remote && !bookCursor.pin(on: desktop, y: yAtEntry) { relinquish(y: yAtEntry) }
    }

    func forwardBook(_ e: CGEvent) {
        guard let row = encodeEvent(e) else { return }
        // Preserve the hardware deltas before correcting the local cursor.
        if moves.contains(e.type), !bookCursor.hold(at: e.location) {
            relinquish(y: yAtEntry)
            return
        }
        if e.type == .mouseMoved { wakeOnPointerActivity(e) }
        postInput(row)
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
    func intercept(_ t: CGEventType, _ code: Int, _ flags: CGEventFlags, _ repeated: Bool,
                   keyboard: PasteKeyboard = .local) -> Bool {
        if code == 9 && withheldPaste.contains(keyboard) {
            if t == .keyUp { withheldPaste.remove(keyboard) }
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
        pending = target; withheldPaste.insert(keyboard)
        writer(["kind":"paste","side":side,"token":target.token]); return true
    }

    func select(_ t: CGEventType, _ code: Int, _ flags: CGEventFlags, _ repeated: Bool, target: String) {
        guard online, t == .keyDown, !repeated, code == 8 || code == 7,
              flags.intersection([.maskShift,.maskCommand,.maskControl,.maskAlternate]) == .maskCommand else { return }
        let baseline = pasteboardRevision()
        selection = (baseline, ProcessInfo.processInfo.systemUptime)
        writer(["kind":"select","side":target,"op":code == 8 ? "copy":"cut","baseline":baseline])
    }

    func pushRightEdge(_ e: CGEvent, pressedButtons: () -> Int = { NSEvent.pressedMouseButtons }) -> Bool {
        let p = e.location, edge = injector.desktop.edge(left: false)
        if p.x <= edge.maxX - 24 { edgeArmed = true }
        guard e.type == .mouseMoved, e.getIntegerValueField(.mouseEventDeltaX) > 0,
              p.x >= edge.maxX - 2, p.y >= edge.minY, p.y < edge.maxY,
              localKeys.isEmpty, pressedButtons() == 0,
              e.flags.intersection([.maskShift,.maskCommand,.maskControl,.maskAlternate]).isEmpty else { return false }
        if online { return armBook(p, on: injector.desktop) }
        if wakeCapable {
            // Even a recently returned cursor is allowed to wake a dark display.
            // Only an armed edge can start a fresh handoff.
            if !edgeArmed && edgeWakeIntent.owner == nil && lockSource.token == nil {
                requestEdgeWake(now: wakeClock(), inForeground: {
                    self.edgeWakeIntent.readSource(self.foregroundSession) != nil
                })
                return false
            }
            beginEdgeWake(at: p)
            return false
        }
        if lockSource.available {
            guard edgeArmed, lockSource.token == nil else { return false }
            edgeArmed = false
            lockSource.request(y: injector.desktop.fraction(p, left: false), now: wakeClock(), write: writer)
            return false
        }
        return false
    }

    func requestEdgeWake(now: Double, inForeground: () -> Bool) {
        guard book, !online, !remote, wakeCapable, healthy, now >= nextEdgeWake, inForeground() else { return }
        nextEdgeWake = now + 2
        writer(["kind":"wakeDisplay"])
    }

    // The mini may still report an awake display after the monitor went dark.
    // Rate-limit requests, not motion. Continuous movement can span display-off.
    func wakeOnPointerActivity(_ e: CGEvent) {
        guard book, wakeCapable, healthy, !sleeping, !stopping,
              remote || lockSource.captured, e.type == .mouseMoved,
              e.getIntegerValueField(.mouseEventDeltaX) != 0 ||
                e.getIntegerValueField(.mouseEventDeltaY) != 0 else { return }
        let now = wakeClock()
        guard now >= nextPointerWakeCheck, now >= nextEdgeWake else { return }
        guard edgeWakeIntent.readSource(foregroundSession) != nil else {
            nextPointerWakeCheck = now + 0.25
            return
        }
        nextPointerWakeCheck = now + pointerWakeInterval
        nextEdgeWake = now + 2
        writer(["kind":"wakeDisplay"])
    }

    func updateScreenSleep(_ asleep: Bool?) {
        guard let asleep else { return }
        if !book && asleep { lockReceiver.revoke(write: writer) }
        if asleep == true && screensAsleep != true && remote {
            injector.release()
            cancelPending()
        }
        let wasAsleep = screensAsleep == true
        screensAsleep = asleep
        awakeSamples = 0
        if !asleep {
            wakeRequestedAt = nil
            if needsEntryWarp { finishMiniEntry() }
            else if wasAsleep && remote && !foregroundSession() { relinquish(y: yAtEntry) }
        }
    }

    func requestDisplayWake() {
        guard !book, !sleeping, !stopping else { return }
        if let wakeScreen { wakeScreen() }
        else { displayWake.request(authenticated: true) }
    }

    // A missed screensDidWake notification must not strand Book's cursor.
    // Only poll after real user activity. Allow powerd time to settle before
    // accepting two successive awake samples from the existing 250 ms timer.
    func checkDisplayWake() {
        guard let started = wakeRequestedAt else { return }
        let elapsed = wakeClock() - started
        if elapsed >= 8 {
            wakeRequestedAt = nil
            if remote { relinquish(y: yAtEntry) }
            return
        }
        guard elapsed >= 1 else { return }
        awakeSamples = readDisplaySleep() == false ? awakeSamples + 1 : 0
        if awakeSamples >= 2 { updateScreenSleep(false) }
    }

    func positionOnMini(y: Double) -> Bool {
        injector.desktop = Desktop()
        injector.position = injector.desktop.point(left: true, y: y)
        return CGWarpMouseCursorPosition(injector.position) == .success
    }

    private func finishMiniEntry() {
        refresh()
        guard healthy, remote, online, positionOnMini(y: yAtEntry) else {
            relinquish(y: yAtEntry)
            return
        }
        needsEntryWarp = false
    }

    func capture(_ t: CGEventType, _ e: CGEvent, gesture: Bool) -> Bool {
        if t == .tapDisabledByTimeout || t == .tapDisabledByUserInput {
            edgeWakeIntent.cancel()
            finishBookLockPointer()
            relinquish(y: yAtEntry)
            if t == .tapDisabledByUserInput {
                if gesture { gestureStoppedByUser = true } else { stoppedByUser = true }
            }
            refresh(); return false
        }
        guard e.getIntegerValueField(.eventSourceUserData) != marker else { return false }
        if book { observeEdgeWakeEvent(t, e, gesture: gesture) }
        guard healthy, online || (book && (wakeCapable || lockSource.available)) else { return false }
        if IsSecureEventInputEnabled() || (keys.contains(t) && !foregroundSession()) { refresh(); return false }
        if book, consumedEscape, t == .keyUp, e.getIntegerValueField(.keyboardEventKeycode) == 53 {
            consumedEscape = false; return true
        }
        if book && lockSource.token != nil {
            if captureLockPointer(t, e, gesture: gesture) { return true }
        }
        if !online {
            if keys.contains(t) {
                let code = Int(e.getIntegerValueField(.keyboardEventKeycode))
                if t == .keyDown { localKeys.insert(code) } else if t == .keyUp { localKeys.remove(code) }
            } else if !gesture && t == .mouseMoved { return pushRightEdge(e) }
            return false
        }
        if gesture { return book && remote }
        let code = Int(e.getIntegerValueField(.keyboardEventKeycode)), repeated = e.getIntegerValueField(.keyboardEventAutorepeat) != 0
        if t == .keyUp && code == 53 && consumedEscape { consumedEscape = false; return true }
        if remote, t == .keyDown, code == 53, e.flags.intersection([.maskControl,.maskAlternate,.maskCommand]) == [.maskControl,.maskAlternate] {
            consumedEscape = true; relinquish(y: yAtEntry); return true
        }
        if book && remote {
            forwardBook(e)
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
                return pushRightEdge(e)
            } else if remote {
                let previous = injector.position
                injector.position = p
                if t == .mouseMoved, dx < 0, injector.heldButtons.isEmpty,
                   injector.desktop.isOnLeftEdge(previous), injector.desktop.isOnLeftEdge(p) {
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
        case "lockPointerCapability":
            guard book else { return }
            let enabled = r["value"] as? Bool == true
            if enabled && !lockSource.available { edgeArmed = true }
            if !enabled {
                let wasHeld = lockSource.captured
                finishBookLockPointer()
                if wasHeld { edgeArmed = true }
            }
            lockSource.available = enabled
            continueEdgeWake()
        case "lockPointer":
            receiveLockPointer(r)
        case "wakeCapability":
            if book {
                wakeCapable = r["value"] as? Bool == true
                if !wakeCapable { edgeWakeIntent.cancel() }
                else { continueEdgeWake() }
            }
        case "wakeDisplay":
            // The engine delivers this command only on the paired control lane.
            requestDisplayWake()
            if !book && !sleeping && screensAsleep == true && wakeRequestedAt == nil {
                wakeRequestedAt = wakeClock()
            }
        case "online":
            let available = r["value"] as? Bool == true
            let returningFromRemote = book && online && remote && !available
            if available {
                finishBookLockPointer()
                if !book { lockReceiver.revoke(write: writer) }
            }
            // Restore eligibility on reconnect. Only a subsequent physical push
            // can capture the cursor. A normal return still needs an inward move.
            if book && available && !online { edgeArmed = true }
            online = available
            // This helper belongs to one authenticated connection. A temporary
            // secure-input/lock gate suspends use of the worker's last route;
            // an edge wake already in flight keeps its short expiry.
            // A fresh connection starts a new helper with route = "none".
            if !online { dropFocus(y: y); cancelPending(); selection = nil; localKeys.removeAll(); withheldPaste.removeAll() }
            if returningFromRemote { edgeArmed = true }
            if book { continueEdgeWake() }
        case "route":
            if let value = r["source"] as? String, ["book","mini","none"].contains(value) { route = value; selection = nil }
        case "focus":
            guard !book else { return }
            if r["remote"] as? Bool == true {
                // Book 0.1.6 sends focus on an online edge entry and a separate
                // wakeDisplay on a locked peer. Both express physical user intent.
                let observedSleep = readDisplaySleep()
                requestDisplayWake()
                refresh()
                guard healthy, online else { writer(["kind":"return","y":y]); return }
                cancelPending(); injector.release()
                // Preserve a sleep notification across a stale/unknown CG query.
                if screensAsleep != true { updateScreenSleep(observedSleep ?? screensAsleep ?? true) }
                needsEntryWarp = screensAsleep == true
                if needsEntryWarp { wakeRequestedAt = wakeClock() }
                else if !positionOnMini(y: y) { writer(["kind":"return","y":y]); return }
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
            guard !book, let event = r["event"] as? Row else { return }
            let action = event["type"] as? String == "gesture" ? event["action"] as? String : nil
            var gestureResult = "input-blocked"
            defer { if let action { reportDesktopGesture(action, result: gestureResult) } }
            guard remote, healthy, online else { return }
            if IsSecureEventInputEnabled() || (event["type"] as? String == "key" && !foregroundSession()) { refresh(); return }
            if screensAsleep == true {
                if ["move","scroll"].contains(event["type"] as? String ?? "") ||
                   (event["type"] as? String == "button" && event["down"] as? Bool == true) {
                    if wakeRequestedAt == nil { wakeRequestedAt = wakeClock() }
                    requestDisplayWake()
                }
                return
            }
            if needsEntryWarp { finishMiniEntry(); guard remote else { return } }
            if event["type"] as? String == "key" {
                guard acceptForwardedKey(event) else { return }
            } else if (event["type"] as? String == "button" && event["down"] as? Bool == true) || event["type"] as? String == "gesture" { cancelPending() }
            injector.apply(event) { [weak self] p in
                if let self { self.relinquish(y: self.injector.desktop.fraction(p, left: true)) }
            }
            if action != nil { gestureResult = injector.gestureStatus }
        default: break
        }
    }

    func acceptForwardedKey(_ event: Row) -> Bool {
        guard let type = numeric(event, "t", 10...12), let t = CGEventType(rawValue: UInt32(type)),
              let code = numeric(event, "code", 0...127), let rawFlags = numeric(event, "flags", 0...0xffffffff) else { return false }
        let flags = CGEventFlags(rawValue: UInt64(rawFlags)), repeated = numeric(event, "repeat", 0...1) == 1
        // A consumed paste never reached the virtual keyboard. Its matching
        // release still belongs to this keyboard, even if mini also has a local V held.
        if code == 9 && withheldPaste.contains(.forwarded) && (t == .keyDown || t == .keyUp) {
            _ = intercept(t, code, flags, repeated, keyboard: .forwarded)
            return false
        }
        guard injector.acceptsKey(event), !intercept(t, code, flags, repeated, keyboard: .forwarded) else { return false }
        select(t, code, flags, repeated, target: side)
        return true
    }

    private func reenableTap(_ port: CFMachPort?) -> CFMachPort? {
        guard let port else { return nil }
        CGEvent.tapEnable(tap: port, enable: true)
        if CGEvent.tapIsEnabled(tap: port) { return port }
        // The Mach port can outlive the underlying WindowServer event tap.
        CFMachPortInvalidate(port)
        return nil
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
        if !book { updateScreenSleep(readDisplaySleep()) }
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
        observe(ws, NSWorkspace.willSleepNotification) { self.sleeping = true; self.displayWake.stop(); self.refresh() }
        observe(ws, NSWorkspace.didWakeNotification) {
            self.sleeping = false
            if !self.book { self.updateScreenSleep(self.readDisplaySleep()) }
            self.refresh()
        }
        if !book {
            observe(ws, NSWorkspace.screensDidSleepNotification) { self.updateScreenSleep(true) }
            observe(ws, NSWorkspace.screensDidWakeNotification) { self.updateScreenSleep(false) }
        }
        observe(ws, NSWorkspace.sessionDidResignActiveNotification) { self.inactive = true; self.refresh() }
        observe(ws, NSWorkspace.sessionDidBecomeActiveNotification) { self.inactive = false; self.refresh() }
        observe(ws, NSWorkspace.didActivateApplicationNotification) {
            self.cancelPending()
            if self.edgeWakeIntent.owner != nil { self.continueEdgeWake() }
        }
        observe(distributed, Notification.Name("com.apple.screenIsLocked")) { self.locked = true; self.refresh() }
        observe(distributed, Notification.Name("com.apple.screenIsUnlocked")) { self.locked = false; self.refresh() }
        observe(NotificationCenter.default, NSApplication.didChangeScreenParametersNotification) { self.updateDesktop(Desktop()) }
        Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { _ in
            self.refresh()
            self.checkDisplayWake()
        }.tolerance = 0.04
        for sig in [SIGTERM, SIGINT, SIGHUP] {
            signal(sig, SIG_IGN)
            let src = DispatchSource.makeSignalSource(signal: sig, queue: .main)
            src.setEventHandler { self.shutdown() }; src.resume(); sources.append(src)
        }
    }

    func shutdown() {
        guard !stopping else { return }
        edgeWakeIntent.cancel()
        finishBookLockPointer(notify: false)
        if !book { lockReceiver.revoke(write: { _ in }) }
        displayWake.stop()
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
if CommandLine.arguments.count == 3, CommandLine.arguments[1] == "--verify-input-parent" {
    let role = CommandLine.arguments[2]
    guard ["book","mini"].contains(role) else { exit(64) }
    exit(InputParent.permits(role: role) ? 0 : 77)
}
guard CommandLine.arguments.count == 2, ["book","mini"].contains(CommandLine.arguments[1]) else {
    fputs("usage: tb-input book|mini | --verify-input-parent book|mini | --self-test\n", stderr); exit(64)
}
guard InputParent.permits(role: CommandLine.arguments[1]) else { exit(77) }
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
