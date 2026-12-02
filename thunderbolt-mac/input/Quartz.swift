import AppKit
import CoreGraphics

typealias Row = [String: Any]
let marker: Int64 = 0x54424b564d
let moves: [CGEventType] = [.mouseMoved, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged]
let buttons: [CGEventType] = [.leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp, .otherMouseDown, .otherMouseUp]
let keys: [CGEventType] = [.keyDown, .keyUp, .flagsChanged]
let gestureTypes = [18, 19, 20, 29, 30, 31].compactMap { CGEventType(rawValue: UInt32($0)) }
let buttonDowns: [CGEventType] = [.leftMouseDown, .rightMouseDown, .otherMouseDown]
let scrollIntegers: [CGEventField] = [.scrollWheelEventDeltaAxis1, .scrollWheelEventDeltaAxis2,
    .scrollWheelEventPointDeltaAxis1, .scrollWheelEventPointDeltaAxis2, .scrollWheelEventScrollPhase,
    .scrollWheelEventMomentumPhase, .scrollWheelEventIsContinuous]
let scrollFractions: [CGEventField] = [.scrollWheelEventFixedPtDeltaAxis1, .scrollWheelEventFixedPtDeltaAxis2]
private let scrollPhaseMask = Int64(CGScrollPhase.began.rawValue | CGScrollPhase.changed.rawValue |
    CGScrollPhase.ended.rawValue | CGScrollPhase.cancelled.rawValue | CGScrollPhase.mayBegin.rawValue)
let modifierBits: [Int: (CGEventFlags, UInt64)] = [
    54: (.maskCommand, 0x10), 55: (.maskCommand, 8), 56: (.maskShift, 2), 60: (.maskShift, 4),
    58: (.maskAlternate, 0x20), 61: (.maskAlternate, 0x40), 59: (.maskControl, 1),
    62: (.maskControl, 0x2000), 63: (.maskSecondaryFn, 0), 57: (.maskAlphaShift, 0)]
// The integer IDs are macOS preference keys, not a public API contract.
// CopySymbolicHotKeys exposes bindings but does not identify their actions.
private let missionControlKeys: [String: (id: String, key: CGKeyCode)] = [
    "spaceLeft": ("79", 123), "spaceRight": ("81", 124),
    "missionControl": ("32", 126), "appWindows": ("33", 125)]
private let shortcutModifierCodes = [59, 58, 56, 55, 63]
// Function and navigation keys can carry the Function event flag without
// pressing the physical Fn/Globe modifier.
private let functionKeys: Set<CGKeyCode> = [
    64, 79, 80, 90, 96, 97, 98, 99, 100, 101, 103, 105, 106, 107,
    109, 111, 113, 114, 115, 116, 117, 118, 119, 120, 121, 122, 123, 124, 125, 126]

func numeric(_ row: Row, _ field: String, _ range: ClosedRange<Int>) -> Int? {
    numeric(row[field], range)
}

private func numeric(_ value: Any?, _ range: ClosedRange<Int>) -> Int? {
    guard let n = value as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID(),
          let i = Int(exactly: n.doubleValue), range.contains(i) else { return nil }
    return i
}

func encodeEvent(_ e: CGEvent) -> Row? {
    let t = e.type
    var row: Row = ["flags": e.flags.rawValue]
    if keys.contains(t) {
        row["type"] = "key"; row["t"] = t.rawValue
        row["code"] = e.getIntegerValueField(.keyboardEventKeycode)
        row["repeat"] = e.getIntegerValueField(.keyboardEventAutorepeat)
        row["keyboard"] = e.getIntegerValueField(.keyboardEventKeyboardType)
    } else if moves.contains(t) {
        row["type"] = "move"; row["dx"] = e.getIntegerValueField(.mouseEventDeltaX); row["dy"] = e.getIntegerValueField(.mouseEventDeltaY)
        row["button"] = e.getIntegerValueField(.mouseEventButtonNumber)
        if t != .mouseMoved { row["pressure"] = e.getDoubleValueField(.mouseEventPressure) }
    } else if buttons.contains(t) {
        row["type"] = "button"; row["button"] = e.getIntegerValueField(.mouseEventButtonNumber)
        row["down"] = buttonDowns.contains(t); row["time"] = Double(e.timestamp) / 1_000_000_000
        row["number"] = e.getIntegerValueField(.mouseEventNumber)
        row["pressure"] = e.getDoubleValueField(.mouseEventPressure)
    } else if t == .scrollWheel {
        row["type"] = "scroll"
        row["axes"] = scrollIntegers.map { e.getIntegerValueField($0) }
        row["fraction"] = scrollFractions.map { e.getDoubleValueField($0) }
    } else { return nil }
    return row
}

struct Desktop {
    let screens: [CGRect]
    init(_ rectangles: [CGRect]? = nil) {
        if let rectangles { screens = rectangles; return }
        var ids = [CGDirectDisplayID](repeating: 0, count: 32), n: UInt32 = 0
        if CGGetActiveDisplayList(32, &ids, &n) == .success, n > 0 {
            screens = ids.prefix(Int(n)).map { CGDisplayBounds($0) }
        } else { screens = [CGDisplayBounds(CGMainDisplayID())] }
    }
    func edge(left: Bool) -> CGRect {
        let sorted = screens.sorted { a, b in
            let x = left ? a.minX : -a.maxX, y = left ? b.minX : -b.maxX
            return x == y ? a.minY < b.minY : x < y
        }
        return sorted[0]
    }
    func isOnLeftEdge(_ p: CGPoint, movingByY dy: CGFloat = 0) -> Bool {
        let left = edge(left: true)
        let span = left.minY..<left.maxY
        return p.x == left.minX && span.contains(p.y) && span.contains(p.y + dy)
    }
    func clamp(_ p: CGPoint) -> CGPoint {
        if screens.contains(where: { $0.contains(p) }) { return p }
        var best = CGPoint.zero, distance = Double.infinity
        for b in screens {
            let q = CGPoint(x: min(max(b.minX, p.x), b.maxX - 1), y: min(max(b.minY, p.y), b.maxY - 1))
            let d = hypot(q.x - p.x, q.y - p.y)
            if d < distance { best = q; distance = d }
        }
        return best
    }
    func point(left: Bool, y: Double) -> CGPoint {
        let b = edge(left: left)
        return CGPoint(x: left ? b.minX + 2 : b.maxX - 4, y: b.minY + min(1, max(0, y)) * (b.height - 1))
    }
    func fraction(_ p: CGPoint, left: Bool) -> Double {
        let b = edge(left: left)
        return min(1, max(0, (p.y - b.minY) / max(1, b.height - 1)))
    }
}

private func mouseScalar(_ value: Any?, _ range: ClosedRange<Double>) -> Double? {
    guard let n = value as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID(),
          range.contains(n.doubleValue) else { return nil }
    return n.doubleValue
}

struct ClickSequence {
    private var last: (button: Int, time: Double, point: CGPoint, count: Int64)?

    mutating func press(_ button: Int, at point: CGPoint, time: Double, interval: Double, chorded: Bool) -> Int64 {
        guard !chorded else { last = nil; return 1 }
        var count: Int64 = 1
        if let last, last.button == button, time >= last.time, time - last.time <= interval,
           hypot(point.x - last.point.x, point.y - last.point.y) <= 4 {
            count = min(255, last.count + 1)
        }
        last = (button, time, point, count)
        return count
    }

    mutating func move(_ point: CGPoint) {
        if let last, hypot(point.x - last.point.x, point.y - last.point.y) > 4 { self.last = nil }
    }
}

final class Injector {
    var position = CGPoint.zero
    var desktop = Desktop() {
        didSet { if desktop.screens != oldValue.screens { clicks = ClickSequence() } }
    }
    private var keyPresses = [Int: KeyTransition]()
    var heldKeys: Set<Int> { Set(keyPresses.keys) }
    private var observedCapsLock: Bool?
    var heldButtons = [Int: (click: Int64, number: Int64, pressure: Double)]()
    private var clicks = ClickSequence()
    private var nextMouseNumber: Int64 = 1
    private var scrollPhase = false, momentum = false
    private lazy var source = CGEventSource(stateID: .privateState)
    var post: (CGEvent) -> Void = { $0.post(tap: .cghidEventTap) }
    var cursorLocation: () -> CGPoint? = { CGEvent(source: nil)?.location }
    var gesturePreferences: () -> Row = {
        CFPreferencesCopyAppValue("AppleSymbolicHotKeys" as CFString,
                                  "com.apple.symbolichotkeys" as CFString) as? Row ?? [:]
    }
    var physicalFlags: () -> CGEventFlags = { CGEventSource.flagsState(.hidSystemState) }
    private(set) var gestureStatus = "shortcuts"

    func emit(_ e: CGEvent?, _ flags: CGEventFlags) {
        guard let e else { return }
        e.flags = flags
        e.setIntegerValueField(.eventSourceUserData, value: marker)
        post(e)
    }

    func shortcut(key: CGKeyCode, flags: CGEventFlags) {
        for down in [true, false] { emit(CGEvent(keyboardEventSource: source, virtualKey: key, keyDown: down), flags) }
    }

    private func keyboardEvent(_ key: CGKeyCode, down: Bool, type: CGEventType,
                               keyboardType: Int64? = nil, autorepeat: Int64 = 0) -> CGEvent? {
        guard let e = CGEvent(keyboardEventSource: source, virtualKey: key, keyDown: down) else { return nil }
        e.type = type
        e.setIntegerValueField(.keyboardEventAutorepeat, value: autorepeat)
        // Physical input carries the source keyboard type. A shortcut generated
        // here uses the controlled Mac's own Quartz keyboard type.
        if let keyboardType { e.setIntegerValueField(.keyboardEventKeyboardType, value: keyboardType) }
        return e
    }

    private struct KeyTransition {
        let code: Int
        let type: CGEventType
        let down: Bool
        let flags: CGEventFlags
        let autorepeat: Int64
        let keyboardType: Int64?
    }

    private func keyTransition(_ row: Row) -> KeyTransition? {
        guard let code = numeric(row, "code", 0...127), let rawType = numeric(row, "t", 10...12),
              let type = CGEventType(rawValue: UInt32(rawType)), keys.contains(type),
              let rawFlags = numeric(row, "flags", 0...0xffffffff) else { return nil }
        let flags = CGEventFlags(rawValue: UInt64(rawFlags))
        let autorepeat = Int64(numeric(row, "repeat", 0...1) ?? 0)
        let held = keyPresses[code] != nil
        let down: Bool
        if type == .flagsChanged {
            guard let (mask, side) = modifierBits[code] else { return nil }
            let sides = modifierBits.values.filter { $0.0 == mask }.reduce(UInt64(0)) { $0 | $1.1 }
            down = flags.contains(mask) && (flags.rawValue & sides == 0 || flags.rawValue & side != 0)
            // Caps Lock is a latch. The first update after a handoff may be off.
            if code == 57 {
                guard observedCapsLock != down else { return nil }
            } else if held == down { return nil }
        } else {
            down = type == .keyDown
            if down && autorepeat == 1 {
                guard held else { return nil }
            } else if held == down { return nil }
        }
        return KeyTransition(code: code, type: type, down: down, flags: flags, autorepeat: autorepeat,
                             keyboardType: numeric(row, "keyboard", 0...65535).map(Int64.init))
    }

    func acceptsKey(_ row: Row) -> Bool { keyTransition(row) != nil }

    private func applyKey(_ row: Row) {
        guard let key = keyTransition(row),
              let event = keyboardEvent(CGKeyCode(key.code), down: key.down, type: key.type,
                                        keyboardType: key.keyboardType, autorepeat: key.autorepeat) else { return }
        observedCapsLock = key.flags.contains(.maskAlphaShift)
        if key.code != 57 || key.type != .flagsChanged {
            if !key.down { keyPresses.removeValue(forKey: key.code) }
            else if key.autorepeat == 0 { keyPresses[key.code] = key }
        }
        emit(event, key.flags)
    }

    private func gestureShortcut(_ action: String) {
        guard let binding = missionControlKeys[action] else { return }
        var key = binding.key
        var flags: CGEventFlags = [.maskControl, .maskSecondaryFn]
        if let entry = gesturePreferences()[binding.id] {
            gestureStatus = "shortcut-unsupported"
            guard let row = entry as? Row, let enabled = row["enabled"] as? Bool else { return }
            guard enabled else { gestureStatus = "shortcut-disabled"; return }
            // macOS can store just the enabled state when the binding is the default.
            if let override = row["value"] {
                guard let value = override as? Row, value["type"] as? String == "standard",
                      let params = value["parameters"] as? [Any], params.count == 3,
                      let code = numeric(params[1], 0...127),
                      let bits = numeric(params[2], 0...0xffffffff),
                      modifierBits[code] == nil else { return }
                key = CGKeyCode(code); flags = CGEventFlags(rawValue: UInt64(bits))
            }
        }
        let physical: CGEventFlags = [.maskControl, .maskAlternate, .maskShift, .maskCommand, .maskSecondaryFn]
        guard flags.subtracting(physical.union(.maskNumericPad)).isEmpty else { return }
        let localFlags = physicalFlags()
        guard keyPresses.isEmpty, heldButtons.isEmpty, localFlags.intersection(physical).isEmpty
        else { gestureStatus = "shortcut-busy"; return }

        // Build the entire chord before dispatching. Allocation failure must
        // never leave a partially pressed modifier on the controlled Mac.
        let modifiers = shortcutModifierCodes.compactMap { code -> (key: CGKeyCode, flags: CGEventFlags)? in
            guard let (flag, side) = modifierBits[code], flags.contains(flag),
                  !(flag == .maskSecondaryFn && functionKeys.contains(key)) else { return nil }
            return (CGKeyCode(code), flag.union(CGEventFlags(rawValue: side)))
        }
        var events: [(CGEvent, CGEventFlags)] = []
        var pressed = localFlags.intersection(.maskAlphaShift)
        gestureStatus = "shortcut-unavailable"
        for modifier in modifiers {
            guard let e = keyboardEvent(modifier.key, down: true, type: .flagsChanged) else { return }
            pressed.formUnion(modifier.flags); events.append((e, pressed))
        }
        for down in [true, false] {
            guard let e = keyboardEvent(key, down: down, type: down ? .keyDown : .keyUp) else { return }
            // A symbolic hotkey stores the requested modifiers. Quartz adds
            // intrinsic flags for the key itself (e.g. NumericPad on arrows).
            var intrinsic = e.flags.intersection(.maskNumericPad)
            if functionKeys.contains(key) { intrinsic.formUnion(e.flags.intersection(.maskSecondaryFn)) }
            events.append((e, flags.union(pressed).union(intrinsic)))
        }
        for modifier in modifiers.reversed() {
            guard let e = keyboardEvent(modifier.key, down: false, type: .flagsChanged) else { return }
            pressed.subtract(modifier.flags); events.append((e, pressed))
        }
        for (event, flags) in events { emit(event, flags) }
        gestureStatus = "shortcut-posted"
    }

    func apply(_ row: Row, mayReturn: (CGPoint) -> Void) {
        guard let kind = row["type"] as? String else { return }
        if kind == "gesture" {
            if let action = row["action"] as? String { gestureShortcut(action) }
            return
        }
        guard let raw = numeric(row, "flags", 0...0xffffffff) else { return }
        let flags = CGEventFlags(rawValue: UInt64(raw))
        switch kind {
        case "key":
            applyKey(row)
        case "move":
            guard let dx = numeric(row, "dx", -32768...32767), let dy = numeric(row, "dy", -32768...32767),
                  let suggested = numeric(row["button"] ?? 0, 0...31) else { return }
            let button = heldButtons[suggested] != nil ? suggested : heldButtons.keys.min()
            let state = button.flatMap { heldButtons[$0] }
            guard let pressure = mouseScalar(row["pressure"] ?? state?.pressure ?? 0, 0...1) else { return }
            let next = CGPoint(x: position.x + Double(dx), y: position.y + Double(dy))
            // Quartz posts asynchronously. A large delta first moves the mini pointer
            // to the edge. Only a later outward push checks where it actually landed.
            if dx < 0, heldButtons.isEmpty, desktop.isOnLeftEdge(position, movingByY: CGFloat(dy)),
               let visible = cursorLocation(), desktop.isOnLeftEdge(visible, movingByY: CGFloat(dy)) {
                clicks = ClickSequence()
                mayReturn(CGPoint(x: visible.x, y: visible.y + CGFloat(dy)))
                return
            }
            let destination = desktop.clamp(next)
            let t: CGEventType = button.map { $0 == 0 ? .leftMouseDragged : $0 == 1 ? .rightMouseDragged : .otherMouseDragged } ?? .mouseMoved
            guard let b = CGMouseButton(rawValue: UInt32(button ?? 0)),
                  let e = CGEvent(mouseEventSource: source, mouseType: t, mouseCursorPosition: destination, mouseButton: b) else { return }
            clicks.move(next)
            position = destination
            clicks.move(position)
            e.setIntegerValueField(.mouseEventDeltaX, value: Int64(dx)); e.setIntegerValueField(.mouseEventDeltaY, value: Int64(dy))
            if let button, let state {
                e.setIntegerValueField(.mouseEventButtonNumber, value: Int64(button))
                e.setIntegerValueField(.mouseEventClickState, value: state.click)
                e.setIntegerValueField(.mouseEventNumber, value: state.number)
                e.setDoubleValueField(.mouseEventPressure, value: pressure)
                heldButtons[button]?.pressure = pressure
            }
            emit(e, flags)
        case "button":
            guard let b = numeric(row, "button", 0...31), let down = row["down"] as? NSNumber,
                  CFGetTypeID(down) == CFBooleanGetTypeID() else { return }
            if !down.boolValue {
                // A release always closes the original down, even if optional
                // source metadata on the up is stale or malformed.
                guard let state = heldButtons[b] else { clicks = ClickSequence(); return }
                if mouse(b, false, state.click, state.number, 0, flags) { heldButtons.removeValue(forKey: b) }
                return
            }
            guard heldButtons[b] == nil else { clicks = ClickSequence(); return }
            guard let time = mouseScalar(row["time"] ?? ProcessInfo.processInfo.systemUptime, 0...Double.greatestFiniteMagnitude),
                  let number = numeric(row["number"] ?? nextMouseNumber, Int(Int32.min)...Int(Int32.max)),
                  let pressure = mouseScalar(row["pressure"] ?? 1, 0...1) else { return }
            // Book pins its cursor while forwarding. Count clicks at mini's
            // actual destination, using the source timestamps and mini's interval.
            var sequence = clicks
            let count = sequence.press(b, at: position, time: time, interval: NSEvent.doubleClickInterval,
                                       chorded: !heldButtons.isEmpty)
            if mouse(b, true, count, Int64(number), pressure, flags) {
                heldButtons[b] = (count, Int64(number), pressure)
                clicks = sequence
                if row["number"] == nil { nextMouseNumber = nextMouseNumber == Int64(Int32.max) ? 1 : nextMouseNumber + 1 }
            }
        case "scroll":
            guard let values = row["axes"] as? [Any], values.count == scrollIntegers.count,
                  let fractions = row["fraction"] as? [Any], fractions.count == scrollFractions.count else { return }
            let axes = values.compactMap { numeric($0, -1_000_000...1_000_000).map(Int64.init) }
            let frac = fractions.compactMap { mouseScalar($0, -1_000_000...1_000_000) }
            guard axes.count == values.count, frac.count == fractions.count,
                  axes[4] & ~scrollPhaseMask == 0, (0...3).contains(axes[5]), (0...1).contains(axes[6]),
                  let e = CGEvent(scrollWheelEvent2Source: source, units: axes[6] == 0 ? .line : .pixel,
                                  wheelCount: 2, wheel1: Int32(axes[0]), wheel2: Int32(axes[1]), wheel3: 0) else { return }
            clicks = ClickSequence()
            for (f, v) in zip(scrollIntegers, axes) { e.setIntegerValueField(f, value: v) }
            for (f, v) in zip(scrollFractions, frac) { e.setDoubleValueField(f, value: v) }
            if axes[4] != 0 { scrollPhase = axes[4] & (4 | 8) == 0 }
            if axes[5] != 0 { momentum = axes[5] != 3 } // CG momentum = begin(1), continue(2), end(3)
            e.location = position; emit(e, flags)
        default: return
        }
    }

    @discardableResult
    private func mouse(_ b: Int, _ down: Bool, _ click: Int64, _ number: Int64, _ pressure: Double, _ flags: CGEventFlags) -> Bool {
        let t: CGEventType = b == 0 ? (down ? .leftMouseDown : .leftMouseUp)
            : b == 1 ? (down ? .rightMouseDown : .rightMouseUp) : (down ? .otherMouseDown : .otherMouseUp)
        guard let button = CGMouseButton(rawValue: UInt32(b)),
              let e = CGEvent(mouseEventSource: source, mouseType: t, mouseCursorPosition: position, mouseButton: button) else { return false }
        e.setIntegerValueField(.mouseEventButtonNumber, value: Int64(b))
        e.setIntegerValueField(.mouseEventClickState, value: click); e.setIntegerValueField(.mouseEventNumber, value: number)
        e.setDoubleValueField(.mouseEventPressure, value: pressure)
        emit(e, flags)
        return true
    }

    func release() {
        // Release ordinary keys with their chord intact. Recompute both the
        // aggregate and side bits as each remaining modifier is lifted.
        let codes = keyPresses.keys.sorted()
        let modifiers = codes.filter { modifierBits[$0] != nil }
        for code in codes.filter({ modifierBits[$0] == nil }) + modifiers {
            guard let press = keyPresses.removeValue(forKey: code) else { continue }
            var flags: CGEventFlags = observedCapsLock == true ? .maskAlphaShift : []
            for held in keyPresses.keys {
                if let (mask, side) = modifierBits[held] { flags.formUnion(mask.union(CGEventFlags(rawValue: side))) }
            }
            flags.formUnion(press.flags.intersection([.maskNumericPad, .maskHelp]))
            if functionKeys.contains(CGKeyCode(code)) { flags.formUnion(press.flags.intersection(.maskSecondaryFn)) }
            let type: CGEventType = press.type == .flagsChanged ? .flagsChanged : .keyUp
            emit(keyboardEvent(CGKeyCode(code), down: false, type: type, keyboardType: press.keyboardType), flags)
        }
        observedCapsLock = nil
        for (button, state) in heldButtons { mouse(button, false, state.click, state.number, 0, []) }
        if scrollPhase || momentum {
            apply(["type":"scroll", "flags":0, "axes":[Int64(0),0,0,0,scrollPhase ? 8 : 0,momentum ? 3 : 0,1],
                   "fraction":[0.0,0.0]]) { _ in }
        }
        scrollPhase = false; momentum = false; heldButtons.removeAll(); clicks = ClickSequence()
    }
}
