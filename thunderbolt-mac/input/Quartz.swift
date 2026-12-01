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
let modifierBits: [Int: (CGEventFlags, UInt64)] = [
    54: (.maskCommand, 0x10), 55: (.maskCommand, 8), 56: (.maskShift, 2), 60: (.maskShift, 4),
    58: (.maskAlternate, 0x20), 61: (.maskAlternate, 0x40), 59: (.maskControl, 1),
    62: (.maskControl, 0x2000), 63: (.maskSecondaryFn, 0), 57: (.maskAlphaShift, 0)]
let shortcuts: [String: CGKeyCode] = ["spaceLeft": 123, "spaceRight": 124, "missionControl": 126, "appWindows": 125]

func numeric(_ row: Row, _ field: String, _ range: ClosedRange<Int>) -> Int? {
    guard let n = row[field] as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID(),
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

struct ClickSequence {
    var history = [Int: (time: Double, point: CGPoint, count: Int64)]()
    mutating func press(_ button: Int, at point: CGPoint, time: Double, interval: Double) -> Int64 {
        var count: Int64 = 1
        if let last = history[button], time >= last.time, time - last.time <= interval,
           hypot(point.x - last.point.x, point.y - last.point.y) <= 4 {
            count = min(255, last.count + 1)
        }
        history[button] = (time, point, count)
        return count
    }
    mutating func move(_ point: CGPoint) {
        history = history.filter { hypot($0.value.point.x - point.x, $0.value.point.y - point.y) <= 4 }
    }
}

final class Injector {
    var position = CGPoint.zero
    var desktop = Desktop()
    var heldKeys = Set<Int>()
    var heldButtons = [Int: (click: Int64, number: Int64)]()
    private var clicks = ClickSequence()
    private var scrollPhase = false, momentum = false
    private lazy var source = CGEventSource(stateID: .privateState)
    var post: (CGEvent) -> Void = { $0.post(tap: .cghidEventTap) }

    func emit(_ e: CGEvent?, _ flags: CGEventFlags) {
        guard let e else { return }
        e.flags = flags
        e.setIntegerValueField(.eventSourceUserData, value: marker)
        post(e)
    }

    func shortcut(key: CGKeyCode, flags: CGEventFlags) {
        for down in [true, false] { emit(CGEvent(keyboardEventSource: source, virtualKey: key, keyDown: down), flags) }
    }

    func apply(_ row: Row, mayReturn: (CGPoint) -> Void) {
        guard let kind = row["type"] as? String else { return }
        if kind == "gesture", let action = row["action"] as? String, let code = shortcuts[action] {
            shortcut(key: code, flags: .maskControl); return
        }
        guard let raw = numeric(row, "flags", 0...0xffffffff) else { return }
        let flags = CGEventFlags(rawValue: UInt64(raw))
        switch kind {
        case "key":
            guard let code = numeric(row, "code", 0...127), let type = numeric(row, "t", 10...12),
                  let t = CGEventType(rawValue: UInt32(type)), keys.contains(t),
                  t != .flagsChanged || modifierBits[code] != nil else { return }
            let e = CGEvent(keyboardEventSource: source, virtualKey: CGKeyCode(code), keyDown: t != .keyUp)
            e?.type = t
            e?.setIntegerValueField(.keyboardEventAutorepeat, value: Int64(numeric(row, "repeat", 0...1) ?? 0))
            e?.setIntegerValueField(.keyboardEventKeyboardType, value: Int64(numeric(row, "keyboard", 0...65535) ?? 0))
            if t == .flagsChanged, let (mask, device) = modifierBits[code] {
                let pair = modifierBits.values.filter { $0.0 == mask }.reduce(UInt64(0)) { $0 | $1.1 }
                let pressed = flags.contains(mask) && (device == 0 || flags.rawValue & pair == 0 || flags.rawValue & device != 0)
                if pressed { heldKeys.insert(code) } else { heldKeys.remove(code) }
            } else if t == .keyDown { heldKeys.insert(code) } else { heldKeys.remove(code) }
            emit(e, flags)
        case "move":
            guard let dx = numeric(row, "dx", -32768...32767), let dy = numeric(row, "dy", -32768...32767) else { return }
            let next = CGPoint(x: position.x + Double(dx), y: position.y + Double(dy))
            let left = desktop.edge(left: true)
            if heldButtons.isEmpty, dx < 0, next.x < left.minX, next.y >= left.minY, next.y < left.maxY {
                mayReturn(desktop.clamp(next)); return
            }
            position = desktop.clamp(next); clicks.move(position)
            let suggested = numeric(row, "button", 0...31) ?? 0
            let button = heldButtons[suggested] != nil ? suggested : heldButtons.keys.sorted().first
            let t: CGEventType = button.map { $0 == 0 ? .leftMouseDragged : $0 == 1 ? .rightMouseDragged : .otherMouseDragged } ?? .mouseMoved
            let b: CGMouseButton = button == 1 ? .right : (button ?? 0) > 1 ? .center : .left
            let e = CGEvent(mouseEventSource: source, mouseType: t, mouseCursorPosition: position, mouseButton: b)
            e?.setIntegerValueField(.mouseEventDeltaX, value: Int64(dx)); e?.setIntegerValueField(.mouseEventDeltaY, value: Int64(dy))
            if let button, let state = heldButtons[button] {
                e?.setIntegerValueField(.mouseEventButtonNumber, value: Int64(button))
                e?.setIntegerValueField(.mouseEventClickState, value: state.click); e?.setIntegerValueField(.mouseEventNumber, value: state.number)
            }
            emit(e, flags)
        case "button":
            guard let b = numeric(row, "button", 0...31), let down = row["down"] as? Bool else { return }
            let state: (click: Int64, number: Int64)
            if down {
                guard heldButtons[b] == nil else { return }
                let time = row["time"] as? Double ?? ProcessInfo.processInfo.systemUptime
                guard time.isFinite && time >= 0 else { return }
                let count = clicks.press(b, at: position, time: time, interval: NSEvent.doubleClickInterval)
                state = (count, Int64(numeric(row, "number", 0...Int(Int32.max)) ?? 0)); heldButtons[b] = state
            } else {
                guard let held = heldButtons.removeValue(forKey: b) else { return }
                state = held
            }
            mouse(b, down, state.click, state.number, row["pressure"] as? Double ?? 0, flags)
        case "scroll":
            guard let axes = row["axes"] as? [Int64], axes.count == scrollIntegers.count,
                  let frac = row["fraction"] as? [Double], frac.count == scrollFractions.count,
                  axes.allSatisfy({ (-1_000_000...1_000_000).contains($0) }), frac.allSatisfy({ $0.isFinite && abs($0) <= 1_000_000 }),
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

    private func mouse(_ b: Int, _ down: Bool, _ click: Int64, _ number: Int64, _ pressure: Double, _ flags: CGEventFlags) {
        let button: CGMouseButton = b == 0 ? .left : b == 1 ? .right : .center
        let t: CGEventType = b == 0 ? (down ? .leftMouseDown : .leftMouseUp)
            : b == 1 ? (down ? .rightMouseDown : .rightMouseUp) : (down ? .otherMouseDown : .otherMouseUp)
        let e = CGEvent(mouseEventSource: source, mouseType: t, mouseCursorPosition: position, mouseButton: button)
        e?.setIntegerValueField(.mouseEventButtonNumber, value: Int64(b))
        e?.setIntegerValueField(.mouseEventClickState, value: click); e?.setIntegerValueField(.mouseEventNumber, value: number)
        e?.setDoubleValueField(.mouseEventPressure, value: min(max(pressure, 0), 1))
        emit(e, flags)
    }

    func release() {
        for code in heldKeys.sorted() {
            let e = CGEvent(keyboardEventSource: source, virtualKey: CGKeyCode(code), keyDown: false)
            if modifierBits[code] != nil { e?.type = .flagsChanged }
            emit(e, [])
        }
        for (button, state) in heldButtons { mouse(button, false, state.click, state.number, 0, []) }
        if scrollPhase || momentum {
            apply(["type":"scroll", "flags":0, "axes":[Int64(0),0,0,0,scrollPhase ? 8 : 0,momentum ? 3 : 0,1],
                   "fraction":[0.0,0.0]]) { _ in }
        }
        scrollPhase = false; momentum = false; heldKeys.removeAll(); heldButtons.removeAll(); clicks = ClickSequence()
    }
}
