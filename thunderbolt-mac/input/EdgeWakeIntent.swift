import AppKit
import Carbon

// One physical edge push may outlive the display-wake and peer-ready replies.
// Keep ownership local until the normal focus path or a verified lock reply wins.
final class EdgeWakeIntent {
    struct Source {
        let pid: pid_t
        let point: CGPoint
    }
    var readSource: (() -> Bool) -> Source? = { foreground in
        let held: CGEventFlags = [.maskControl, .maskAlternate, .maskCommand, .maskShift, .maskSecondaryFn]
        guard foreground(), !IsSecureEventInputEnabled(), NSEvent.pressedMouseButtons == 0,
              CGEventSource.flagsState(.combinedSessionState).intersection(held).isEmpty,
              let pid = NSWorkspace.shared.frontmostApplication?.processIdentifier,
              let location = CGEvent(source: nil)?.location else { return nil }
        return Source(pid: pid, point: location)
    }
    private(set) var owner: pid_t?
    private(set) var deadline = 0.0
    private(set) var y = 0.5
    private var nextAttempt = 0.0, attempts = 0
    private(set) var lastLockToken: Int?

    func start(source: Source, y: Double, now: Double) {
        guard owner == nil else { return }
        owner = source.pid
        self.y = y
        deadline = now + 8
        nextAttempt = now
        attempts = 0
    }

    func cancel() { owner = nil }

    func accepts(_ source: Source, now: Double) -> Bool {
        owner == source.pid && now < deadline
    }

    func canAttempt(at now: Double) -> Bool {
        owner != nil && now < deadline && now >= nextAttempt && attempts < 4
    }

    func attempted(token: Int, now: Double) {
        lastLockToken = token
        attempts += 1
        nextAttempt = now + Double(attempts)
    }
}

extension Adapter {
    private func atWakeEdge(_ p: CGPoint) -> Bool {
        let edge = injector.desktop.edge(left: false)
        return p.x >= edge.maxX - 2 && p.x <= edge.maxX &&
            p.y >= edge.minY && p.y < edge.maxY
    }

    private func currentWakeSource() -> EdgeWakeIntent.Source? {
        guard book, healthy, !stopping, !remote, !lockSource.captured, localKeys.isEmpty,
              let source = edgeWakeIntent.readSource(foregroundSession),
              atWakeEdge(source.point) else { return nil }
        return source
    }

    func beginEdgeWake(at point: CGPoint) {
        guard book, !online, wakeCapable, atWakeEdge(point), edgeWakeIntent.owner == nil,
              edgeArmed, lockSource.token == nil, healthy, !stopping, !remote, localKeys.isEmpty,
              let source = edgeWakeIntent.readSource(foregroundSession) else { return }
        let now = wakeClock()
        edgeWakeIntent.start(source: source, y: injector.desktop.fraction(point, left: false), now: now)
        edgeArmed = false
        // An event tap can observe the physical edge before WindowServer
        // publishes that cursor position. Wake now; verify position before entry.
        if atWakeEdge(source.point) { advanceEdgeWake(source: source, now: now) }
        else { requestEdgeWake(now: now, inForeground: { true }) }
    }

    func continueEdgeWake() {
        guard edgeWakeIntent.owner != nil else { return }
        let now = wakeClock()
        guard (wakeCapable || online), let source = currentWakeSource(),
              edgeWakeIntent.accepts(source, now: now) else {
            edgeWakeIntent.cancel()
            finishBookLockPointer()
            return
        }
        advanceEdgeWake(source: source, now: now)
    }

    private func advanceEdgeWake(source: EdgeWakeIntent.Source, now: Double) {
        if online {
            guard lockSource.token == nil else { return }
            edgeWakeIntent.cancel()
            edgeArmed = true
            if !armBook(source.point, on: injector.desktop) { edgeArmed = false }
            return
        }
        // Wake even when the mini's previous report still says the locked
        // pointer is available. A display-sleep notification can arrive late.
        requestEdgeWake(now: now, inForeground: { true })
        edgeArmed = false
        guard lockSource.available, lockSource.token == nil, edgeWakeIntent.canAttempt(at: now) else { return }
        lockSource.request(y: edgeWakeIntent.y, now: now, notAfter: edgeWakeIntent.deadline, write: writer)
        if let token = lockSource.token { edgeWakeIntent.attempted(token: token, now: now) }
    }

    func acceptsEdgeWakeReply(token: Int) -> Bool {
        guard edgeWakeIntent.lastLockToken == token else { return true }
        guard let source = currentWakeSource() else { return false }
        return edgeWakeIntent.accepts(source, now: wakeClock())
    }

    func observeEdgeWakeEvent(_ t: CGEventType, _ e: CGEvent, gesture: Bool) {
        guard edgeWakeIntent.owner != nil, !gesture else { return }
        if t != .mouseMoved || e.getIntegerValueField(.mouseEventDeltaX) < 0 || !atWakeEdge(e.location) {
            edgeWakeIntent.cancel()
            finishBookLockPointer()
        }
    }
}
