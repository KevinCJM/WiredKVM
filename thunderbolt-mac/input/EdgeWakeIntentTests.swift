import AppKit

func runEdgeWakeIntentTests() {
    let book = Adapter("book")
    book.reason = "ok"
    let edge = CGPoint(x: 399, y: 80)
    let screen = Desktop([CGRect(x: 0,y: 0,width: 400,height: 240)])
    book.injector.desktop = screen
    var source: EdgeWakeIntent.Source? = .init(pid: 101, point: edge)
    book.edgeWakeIntent.readSource = { _ in source }
    var now = 15.0, rows = [Row]()
    book.wakeClock = { now }
    book.writer = { rows.append($0) }
    book.bookCursor.associate = { _ in .success }
    book.bookCursor.warp = { _ in .success }
    book.bookCursor.hide = { {} }
    let e = CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: edge, mouseButton: .left)!
    e.flags = []
    func push() {
        e.setIntegerValueField(.mouseEventDeltaX, value: 2)
        _ = book.pushRightEdge(e, pressedButtons: { 0 })
    }
    func count(_ key: String, _ value: String) -> Int {
        rows.filter { ($0[key] as? String) == value }.count
    }
    book.receive(["kind":"wakeCapability","value":true])
    book.continueEdgeWake()
    precondition(rows.isEmpty && !book.remote)
    push()
    precondition(count("kind","wakeDisplay") == 1 && book.lockSource.token == nil)
    now += 1
    // No further mouse movement follows the initial push.
    book.receive(["kind":"lockPointerCapability","value":true])
    let first = book.lockSource.token!
    precondition(count("op","enter") == 1 && book.acceptsEdgeWakeReply(token: first))
    book.receive(["kind":"lockPointer","op":"return","token":first,"y":0.5])
    book.continueEdgeWake()
    precondition(count("op","enter") == 1)
    now += 1.5
    book.continueEdgeWake()
    let second = book.lockSource.token!
    precondition(first != second && count("op","enter") == 2 && count("kind","wakeDisplay") == 2)
    // Inward intent while still on the last pixel cancels both wake and entry.
    e.setIntegerValueField(.mouseEventDeltaX, value: -1)
    book.observeEdgeWakeEvent(.mouseMoved, e, gesture: false)
    precondition(book.lockSource.token == nil && !book.acceptsEdgeWakeReply(token: second))
    // An already available but stale lock capability still triggers display wake.
    now += 10; book.edgeArmed = true; rows.removeAll()
    push()
    precondition(count("op","enter") == 1 && count("kind","wakeDisplay") == 1 && !book.remote)
    // The receiving app may accept the warp after the source app changed.
    let third = book.lockSource.token!
    source = .init(pid: 102, point: edge)
    precondition(!book.acceptsEdgeWakeReply(token: third))
    book.continueEdgeWake()
    precondition(book.edgeWakeIntent.owner == nil && book.lockSource.token == nil)

    // If the mini transitions to a regular, ready desktop, only a live edge
    // request may enter. An unlock after local input or expiration stays local.
    book.receive(["kind":"lockPointerCapability","value":false])
    now += 10; book.edgeArmed = true
    push()
    book.observeEdgeWakeEvent(.keyDown, e, gesture: false)
    book.receive(["kind":"online","value":true])
    precondition(!book.remote)
    book.receive(["kind":"online","value":false])
    now += 10; book.edgeArmed = true
    push(); now += 8
    book.receive(["kind":"online","value":true])
    precondition(!book.remote)
    book.receive(["kind":"online","value":false])
    now += 10; book.edgeArmed = true
    push()
    now += 0.5; book.receive(["kind":"online","value":true])
    precondition(book.remote && book.edgeWakeIntent.owner == nil && count("kind","focus") == 1)
    book.receive(["kind":"return","y":0.5])
    book.continueEdgeWake()
    precondition(!book.remote && !book.edgeArmed)

    book.receive(["kind":"online","value":false])
    rows.removeAll()
    now += 10; push()
    precondition(rows.count == 1 && count("kind","wakeDisplay") == 1 && book.edgeWakeIntent.owner == nil)
    rows.removeAll()
    book.edgeArmed = true; source = nil
    push()
    precondition(rows.isEmpty && book.edgeWakeIntent.owner == nil)
    source = .init(pid: 101, point: CGPoint(x: 250,y: 80))
    now += 10
    push()
    precondition(count("kind","wakeDisplay") == 1 && count("op","enter") == 0)
    book.continueEdgeWake()
    precondition(book.edgeWakeIntent.owner == nil && !book.remote)
}
