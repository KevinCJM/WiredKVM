import AppKit

func runBookLockPointerTests() {
    // A retry near the original wake deadline cannot extend that physical push.
    let retry = BookLockPointer()
    retry.available = true
    var requests = [Row]()
    retry.request(y: 0.45, now: 7.9, notAfter: 8, write: { requests.append($0) })
    let token = retry.token!
    precondition(!retry.expired(at: 7.99) && retry.expired(at: 8))
    precondition(!retry.acknowledge(token, now: 8) { preconditionFailure("expired edge wake acquired Book") })
    retry.finish(notify: true, write: { requests.append($0) }, release: { preconditionFailure("not captured") })
    retry.request(y: 0.45, now: 8, notAfter: 8, write: { requests.append($0) })
    precondition(retry.token == nil && requests.compactMap { $0["op"] as? String } == ["enter","leave"])
    let book = Adapter("book")
    book.reason = "ok"
    var rows = [Row](), releases = 0, pins = 0
    book.writer = { rows.append($0) }
    book.bookCursor.associate = { _ in .success }
    book.bookCursor.warp = { _ in pins += 1; return .success }
    book.bookCursor.hide = { { releases += 1 } }
    book.injector.desktop = Desktop([CGRect(x: 0, y: 0, width: 400, height: 300)])
    var now = 0.0
    book.wakeClock = { now }
    let edge = CGEvent(mouseEventSource: nil, mouseType: .mouseMoved,
                       mouseCursorPosition: CGPoint(x: 399, y: 50), mouseButton: .left)!
    edge.flags = []
    edge.setIntegerValueField(.mouseEventDeltaX, value: 1)
    func push() -> Int {
        book.edgeArmed = true
        precondition(!book.pushRightEdge(edge, pressedButtons: { 0 }))
        precondition(rows.last?["op"] as? String == "enter" && !book.lockSource.captured)
        return book.lockSource.token!
    }
    book.receive(["kind":"lockPointerCapability","value":true])
    let first = push()
    precondition(pins == 0 && !book.online && !book.remote)
    precondition(!book.captureLockPointer(gestureTypes[0], edge, gesture: true))
    precondition(book.lockSource.token == first)
    now += 3
    precondition(book.lockSource.expired(at: now))
    precondition(!book.lockSource.acknowledge(first, now: now) { preconditionFailure("late capture") })
    book.finishBookLockPointer()
    let second = push()
    book.receive(["kind":"lockPointer","op":"return","token":first,"y":0.5])
    precondition(book.lockSource.token == second)
    precondition(book.lockSource.acknowledge(second, now: now) {
        book.bookCursor.acquire(on: book.injector.desktop, y: book.lockSource.entryY)
    })
    precondition(pins == 1 && !book.online && !book.remote)
    rows.removeAll()
    precondition(book.captureLockPointer(.keyDown, edge, gesture: false))
    precondition(book.captureLockPointer(.leftMouseDown, edge, gesture: false))
    precondition(book.captureLockPointer(.scrollWheel, edge, gesture: false))
    precondition(rows.isEmpty)
    let noise = edge.copy()!
    noise.location = book.bookCursor.anchor!
    noise.setIntegerValueField(.mouseEventDeltaX, value: 0)
    noise.setIntegerValueField(.mouseEventDeltaY, value: 0)
    precondition(book.captureLockPointer(.mouseMoved, noise, gesture: false))
    precondition(book.captureLockPointer(.mouseMoved, edge, gesture: true))
    precondition(rows.isEmpty)
    precondition(book.captureLockPointer(.mouseMoved, edge, gesture: false))
    precondition(rows.count == 1 && rows[0]["op"] as? String == "move")
    precondition(Set(rows[0].keys) == ["kind","op","token","dx","dy"])
    // Use the captured cursor, fake clock and observed wire frames. Helpers
    // only simulate pointer motion in this test, including the foreground check.
    book.wakeCapable = true
    var eligibleSource = true, sourceChecks = 0
    book.edgeWakeIntent.readSource = { _ in
        sourceChecks += 1
        return eligibleSource ? .init(pid: 123, point: noise.location) : nil
    }
    let physicalMove = noise.copy()!
    physicalMove.setIntegerValueField(.mouseEventDeltaY, value: 2)
    func capture(_ event: CGEvent, after interval: Double) {
        now += interval
        precondition(book.captureLockPointer(.mouseMoved, event, gesture: false))
    }
    func wakes() -> Int { rows.filter { $0["kind"] as? String == "wakeDisplay" }.count }
    rows.removeAll()
    capture(noise, after: 10)
    precondition(rows.isEmpty)
    capture(physicalMove, after: 0.5)
    precondition(rows.compactMap { $0["kind"] as? String } == ["wakeDisplay","lockPointer"])
    // 21 seconds of movement spanning a display-off transition must not
    // postpone requests. Also check the first sample at each rate limit.
    for step in 1...84 {
        capture(physicalMove, after: 0.25)
        precondition(wakes() == 1 + step / 10)
    }
    precondition(sourceChecks == wakes())
    capture(noise, after: 15)
    precondition(wakes() == 9 && sourceChecks == 9)
    eligibleSource = false
    capture(physicalMove, after: 0)
    capture(physicalMove, after: 0.125)
    precondition(wakes() == 9 && sourceChecks == 10)
    eligibleSource = true
    capture(physicalMove, after: 0.125)
    precondition(wakes() == 10 && sourceChecks == 11)
    book.wakeCapable = false
    book.receive(["kind":"lockPointer","op":"return","token":second,"y":0.25])
    precondition(book.lockSource.token == nil && releases == 1 && !book.edgeArmed)
    _ = push()
    book.receive(["kind":"online","value":true])
    precondition(book.lockSource.token == nil && book.edgeArmed && book.online)
    precondition(pins == 3 && releases == 1)
}
