import AppKit
import CoreGraphics

// An already logged-in user's lock screen can accept or decline public cursor
// positioning. This path has no event source or API for keys, clicks or wheel.
final class LockPointerReceiver {
    private final class Verification {
        let destination: CGPoint
        let deadline: TimeInterval
        init(_ destination: CGPoint, deadline: TimeInterval) {
            self.destination = destination
            self.deadline = deadline
        }
    }
    private var token: Int?
    private var desktop: Desktop?
    private var returnY = 0.5
    private var entered = false
    private var checking: Verification?
    private var queuedDX = 0, queuedDY = 0
    var authorized = { AXIsProcessTrusted() && CGPreflightPostEventAccess() }
    var lockedConsole = {
        LockPointerReceiver.matchesLock(CGSessionCopyCurrentDictionary() as? Row, uid: geteuid())
    }
    var displays = { Desktop() }
    var location: () -> CGPoint? = { CGEvent(source: nil)?.location }
    var warp: (CGPoint) -> CGError = { CGWarpMouseCursorPosition($0) }
    var now = { ProcessInfo.processInfo.systemUptime }
    var scheduleRead: (@escaping () -> Void) -> Void = { read in
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(12), execute: read)
    }
    var isEligible: Bool { lockedConsole() && authorized() }

    static func matchesLock(_ session: Row?, uid: uid_t) -> Bool {
        guard uid != 0, let session,
              numeric(session, "kCGSSessionUserIDKey", 0...Int(UInt32.max)) == Int(uid)
        else { return false }
        return session["kCGSSessionOnConsoleKey"] as? Bool == true &&
            session["kCGSessionLoginDoneKey"] as? Bool == true &&
            session["CGSSessionScreenIsLocked"] as? Bool == true
    }

    func revoke(write: (Row) -> Void) {
        guard let token else { return }
        self.token = nil
        desktop = nil
        checking = nil
        entered = false
        queuedDX = 0; queuedDY = 0
        write(["kind":"lockPointer", "op":"return", "token":token, "y":returnY])
    }

    private func currentPosition() -> CGPoint? {
        guard let p = location(), p.x.isFinite, p.y.isFinite else { return nil }
        return p
    }

    private func matches(_ a: CGPoint, _ b: CGPoint) -> Bool {
        abs(a.x - b.x) <= 0.51 && abs(a.y - b.y) <= 0.51
    }

    private func position(_ point: CGPoint, write: @escaping (Row) -> Void) {
        guard warp(point) == .success else { revoke(write: write); return }
        let probe = Verification(point, deadline: now() + 0.15)
        checking = probe
        verify(probe, write: write)
    }

    private func verify(_ probe: Verification, write: @escaping (Row) -> Void) {
        // Identity also prevents an old timer acting after a token was reused.
        guard checking === probe, let token else { return }
        guard now() < probe.deadline, isEligible else { revoke(write: write); return }
        guard let point = currentPosition(), matches(probe.destination, point) else {
            scheduleRead { [weak self] in self?.verify(probe, write: write) }
            return
        }
        checking = nil
        if !entered {
            entered = true
            write(["kind":"lockPointer", "op":"entered", "token":token])
        }
        if queuedDX != 0 || queuedDY != 0 {
            let dx = queuedDX, dy = queuedDY
            queuedDX = 0; queuedDY = 0
            move(dx: dx, dy: dy, write: write)
        }
    }

    func handle(_ r: Row, enabled: Bool, write: @escaping (Row) -> Void) {
        guard r["kind"] as? String == "lockPointer",
              let id = numeric(r, "token", 1...Int(Int32.max)), let op = r["op"] as? String else { return }
        if op == "leave" {
            if token == id { revoke(write: write) }
            return
        }
        guard op == "enter" || (op == "move" && token == id) else { return }
        if op == "enter" {
            guard let n = r["y"] as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID(),
                  (0...1).contains(n.doubleValue) else { return }
            // A delayed attempt cannot displace a live token, even if the sender
            // lost its acknowledgment. A new connection has a new receiver.
            if let token, token != id {
                write(["kind":"lockPointer", "op":"return", "token":id, "y":n.doubleValue])
                return
            }
            let duplicate = token == id
            token = id
            if !duplicate { returnY = n.doubleValue }
            guard enabled, isEligible, let before = currentPosition() else { revoke(write: write); return }
            if duplicate {
                if entered { write(["kind":"lockPointer", "op":"entered", "token":id]) }
                return
            }
            let screen = displays()
            guard !screen.screens.isEmpty, screen.screens.allSatisfy({ !$0.isEmpty && !$0.isInfinite })
            else { revoke(write: write); return }
            desktop = screen
            var target = screen.point(left: true, y: returnY)
            // Require an observed displacement even if the cursor is already
            // at the entry point. A successful but ignored warp proves nothing.
            if matches(before, target) { target = screen.clamp(CGPoint(x: target.x + 4, y: target.y)) }
            guard !matches(before, target) else { revoke(write: write); return }
            position(target, write: write)
            return
        }
        guard let dx = numeric(r, "dx", -32768...32767), let dy = numeric(r, "dy", -32768...32767) else { return }
        guard enabled, isEligible else { revoke(write: write); return }
        guard entered else { return }
        // Keep at most one system warp outstanding. On delayed readback, use
        // accumulated physical deltas instead of scheduling one timer per packet.
        if checking != nil {
            queuedDX = Int(Int32(clamping: queuedDX + dx))
            queuedDY = Int(Int32(clamping: queuedDY + dy))
            return
        }
        move(dx: dx, dy: dy, write: write)
    }

    private func move(dx: Int, dy: Int, write: @escaping (Row) -> Void) {
        guard let desktop, let actual = currentPosition(),
              desktop.screens.contains(where: { $0.contains(actual) }) else { revoke(write: write); return }
        if dx < 0 && desktop.isOnLeftEdge(actual, movingByY: CGFloat(dy)) {
            returnY = desktop.fraction(CGPoint(x: actual.x, y: actual.y + CGFloat(dy)), left: true)
            revoke(write: write)
            return
        }
        let target = desktop.clamp(CGPoint(x: actual.x + CGFloat(dx), y: actual.y + CGFloat(dy)))
        if !matches(target, actual) { position(target, write: write) }
    }
}
