import AppKit
import Carbon

// The normal keyboard/clipboard route stays offline throughout this exchange.
// A pending request never hides or disassociates the Book cursor.
final class BookLockPointer {
    var available = false
    private(set) var token: Int?
    private(set) var captured = false
    private var generation = 0
    private var deadline = 0.0
    private(set) var entryY = 0.5

    func request(y: Double, now: Double, notAfter: Double? = nil, write: (Row) -> Void) {
        let expires = min(now + 2, notAfter ?? .infinity)
        guard available, token == nil, now < expires else { return }
        generation = generation == Int(Int32.max) ? 1 : generation + 1
        token = generation
        entryY = y
        deadline = expires
        write(["kind":"lockPointer","op":"enter","token":generation,"y":y])
    }

    func acknowledge(_ value: Int, now: Double, acquire: () -> Bool) -> Bool {
        guard available, token == value, !captured, now < deadline, acquire() else { return false }
        captured = true
        return true
    }

    func expired(at now: Double) -> Bool { token != nil && !captured && now >= deadline }

    func move(dx: Int64, dy: Int64, write: (Row) -> Void) {
        guard captured, let token, dx != 0 || dy != 0 else { return }
        write(["kind":"lockPointer","op":"move","token":token,
               "dx":Int16(clamping: dx),"dy":Int16(clamping: dy)])
    }

    func finish(notify: Bool, write: (Row) -> Void, release: () -> Void) {
        guard let current = token else { return }
        token = nil
        if captured { captured = false; release() }
        if notify { write(["kind":"lockPointer","op":"leave","token":current]) }
    }
}

extension Adapter {
    func finishBookLockPointer(y: Double? = nil, notify: Bool = true) {
        guard book, lockSource.token != nil else { return }
        if lockSource.captured { edgeWakeIntent.cancel() }
        lockSource.finish(notify: notify, write: writer) {
            self.bookCursor.release(at: self.injector.desktop.point(left: false, y: y ?? self.lockSource.entryY))
        }
        edgeArmed = false
    }

    func receiveLockPointer(_ row: Row) {
        guard book else {
            lockReceiver.handle(row, enabled: !online && lockPointerRuntimeAllowed, write: writer)
            return
        }
        guard let token = numeric(row, "token", 1...Int(Int32.max)), lockSource.token == token else { return }
        switch row["op"] as? String {
        case "entered":
            guard !lockSource.captured else { return }
            guard healthy, !online, !remote, foregroundSession(), !IsSecureEventInputEnabled(),
                  acceptsEdgeWakeReply(token: token) else {
                edgeWakeIntent.cancel()
                finishBookLockPointer()
                return
            }
            guard lockSource.acknowledge(token, now: wakeClock(), acquire: {
                self.bookCursor.acquire(on: self.injector.desktop, y: self.lockSource.entryY)
            }) else { finishBookLockPointer(); return }
            edgeWakeIntent.cancel()
        case "return":
            finishBookLockPointer(y: row["y"] as? Double, notify: false)
        default: break
        }
    }

    func captureLockPointer(_ t: CGEventType, _ e: CGEvent, gesture: Bool) -> Bool {
        if !lockSource.captured {
            // Retraction, a key, or a click while the reply is in flight cancels entry.
            if gesture { return false }
            if t != .mouseMoved || e.getIntegerValueField(.mouseEventDeltaX) < 0 ||
                e.location.x < injector.desktop.edge(left: false).maxX - 2 {
                edgeWakeIntent.cancel()
                finishBookLockPointer()
            }
            return false
        }
        if t == .keyDown, e.getIntegerValueField(.keyboardEventKeycode) == 53,
           e.flags.intersection([.maskControl,.maskAlternate,.maskCommand]) == [.maskControl,.maskAlternate] {
            consumedEscape = true
            finishBookLockPointer()
        } else if !gesture, t == .mouseMoved {
            guard bookCursor.hold(at: e.location) else { finishBookLockPointer(); return true }
            let dx = e.getIntegerValueField(.mouseEventDeltaX), dy = e.getIntegerValueField(.mouseEventDeltaY)
            if dx != 0 || dy != 0 {
                wakeOnPointerActivity(e)
                lockSource.move(dx: dx, dy: dy, write: writer)
            }
        }
        return true
    }
}
