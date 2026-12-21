import AppKit

// Constructs and inspects Quartz events in memory. Never creates an event tap,
// changes cursor association, opens the trackpad or posts to the window server.
func selfTest() {
    testKeyboardReconciliation()
    runMouseReportTests()
    testForwardedPasteKeys()
    testTouchFrames()
    testGestureShortcuts()
    testDesktopGestureReceipts()
    runDisplayWakeTests()
    runBookLockPointerTests()
    runEdgeWakeIntentTests()
    runLockPointerReceiverTests()
    testWakeRouting()
    let d = Desktop([CGRect(x: -500, y: 0, width: 500, height: 800),
                     CGRect(x: 0, y: 0, width: 1000, height: 600)])
    precondition(d.point(left: true, y: 0.5) == CGPoint(x: -498, y: 399.5))
    precondition(d.point(left: false, y: 1) == CGPoint(x: 996, y: 599))
    precondition(d.fraction(CGPoint(x: 0,y: 599), left: false) == 1)
    precondition(d.clamp(CGPoint(x: 2000, y: 30)) == CGPoint(x: 999, y: 30))
    var swipe = FourFingerSwipe()
    func fingers(_ n: Int, _ x: Double, _ y: Double) -> [Int32: CGPoint] {
        Dictionary(uniqueKeysWithValues: (0..<n).map { (Int32($0), CGPoint(x: x + Double($0) * 0.02, y: y)) })
    }
    for (dx,dy,action) in [(0.12,0.0,"spaceLeft"),(-0.12,0,"spaceRight"),(0,0.12,"missionControl"),(0,-0.12,"appWindows")] {
        precondition(swipe.update(fingers(2, 0.5, 0.5)) == nil)
        precondition(swipe.update(fingers(4, 0.5, 0.5)) == nil)
        precondition(swipe.update(fingers(4, 0.5 + dx, 0.5 + dy)) == action)
        precondition(swipe.update(fingers(4, 0.5 + dx * 2, 0.5 + dy * 2)) == nil)
    }
    precondition(swipe.update(fingers(3, 0.8, 0.2)) == nil)
    let i = Injector(); i.desktop = d; i.position = CGPoint(x: 200, y: 20)
    var events = [CGEvent](), returned: CGPoint?
    i.post = { events.append($0) }
    func send(_ row: Row) {
        var e = row; e["flags"] = e["flags"] ?? 0
        // Exercise real JSON number representation.
        let wire = try! JSONSerialization.jsonObject(with: JSONSerialization.data(withJSONObject: e)) as! Row
        i.apply(wire) { returned = $0 }
    }
    func click(_ down: Bool, _ time: Double) { send(["type":"button","down":down,"time":time,"button":0,"number":77]) }
    click(true, 1); click(false, 1); click(true, 1); click(false, 1)
    precondition(events.map { $0.getIntegerValueField(.mouseEventClickState) } == [1,1,2,2])
    click(true, 9)
    send(["type":"move","dx":23,"dy":-4,"button":0])
    precondition(events.last!.type == .leftMouseDragged && events.last!.location == CGPoint(x: 223,y: 16))
    precondition(events.last!.getIntegerValueField(.mouseEventNumber) == 77)
    click(false, 9); click(true, 9.001)
    precondition(events.last!.getIntegerValueField(.mouseEventClickState) == 1)
    var visible: CGPoint? = nil
    var cursorReads = 0
    i.cursorLocation = { cursorReads += 1; return visible }
    send(["type":"move","dx":-1000,"dy":0])
    send(["type":"move","dx":-1,"dy":0])
    precondition(returned == nil && cursorReads == 0 && events.last!.type == .leftMouseDragged)
    visible = CGPoint(x: -500, y: 16)
    click(false, 10); send(["type":"move","dx":-1,"dy":0])
    precondition(returned == visible && cursorReads == 1)

    // A single fast motion from inside the mini first delivers a move at the edge.
    returned = nil; cursorReads = 0
    i.position = CGPoint(x: 200, y: 20)
    send(["type":"move","dx":-1000,"dy":0])
    precondition(returned == nil && cursorReads == 0)
    precondition(events.last!.type == .mouseMoved && events.last!.location == CGPoint(x: -500, y: 20))
    for unconfirmed in [CGPoint(x: -499.5, y: 20), nil] {
        visible = unconfirmed
        send(["type":"move","dx":-1,"dy":0])
        precondition(returned == nil)
    }
    visible = CGPoint(x: -500, y: 24)
    send(["type":"move","dx":-1,"dy":2])
    precondition(returned == CGPoint(x: -500, y: 26) && cursorReads == 3)

    returned = nil; cursorReads = 0
    i.desktop = Desktop([CGRect(x: -500, y: -200, width: 500, height: 400),
                         CGRect(x: 0, y: 0, width: 1000, height: 600)])
    for (y, dy) in [(-200, -1), (199, 1)] {
        i.position = CGPoint(x: -500, y: y)
        visible = i.position
        send(["type":"move","dx":-1,"dy":dy])
        precondition(returned == nil && cursorReads == 0)
    }
    i.position = CGPoint(x: -500, y: -200)
    visible = i.position
    send(["type":"move","dx":0,"dy":1])
    send(["type":"move","dx":2,"dy":0])
    precondition(returned == nil && cursorReads == 0)
    i.desktop = d
    let key = CGEvent(keyboardEventSource: nil, virtualKey: 8, keyDown: true)!
    key.flags = .maskCommand
    send(encodeEvent(key)!)
    precondition(i.heldKeys.contains(8) && events.last!.flags.contains(.maskCommand))
    send(["type":"key","code":58,"t":12,"flags":CGEventFlags.maskAlternate.rawValue | 0x20])
    send(["type":"key","code":61,"t":12,"flags":CGEventFlags.maskAlternate.rawValue | 0x60])
    send(["type":"key","code":58,"t":12,"flags":CGEventFlags.maskAlternate.rawValue | 0x40])
    precondition(i.heldKeys.contains(61) && !i.heldKeys.contains(58))
    let axes: [Int64] = [0,2,-9,11,2,2,1]
    send(["type":"scroll", "axes":axes, "fraction":[-0.75,1.25]])
    precondition(events.last!.type == .scrollWheel)
    precondition(scrollIntegers.map { events.last!.getIntegerValueField($0) } == axes)
    precondition(scrollFractions.map { events.last!.getDoubleValueField($0) } == [-0.75,1.25])
    click(true, 15)
    i.release()
    precondition(i.heldKeys.isEmpty && i.heldButtons.isEmpty)
    precondition(events.last!.getIntegerValueField(.scrollWheelEventMomentumPhase) == 3)
    precondition(events.last!.getIntegerValueField(.scrollWheelEventScrollPhase) == 8)
    let n = events.count; i.release(); precondition(events.count == n)
    send(["type":"key","t":12,"code":20])
    send(["type":"move","dx":2e20,"dy":0]); send(["type":"gesture","action":"bogus"])
    precondition(events.count == n)
    precondition(events.allSatisfy { $0.getIntegerValueField(.eventSourceUserData) == marker })
    let a = Adapter("mini")
    var releases = [CGEventType](), output = [Row]()
    a.injector.post = { releases.append($0.type) }; a.writer = { output.append($0) }
    a.reason = "ok"; a.remote = true; a.online = true
    a.injector.apply(["type":"key","t":10,"code":2,"flags":0]) { _ in }
    a.receive(["kind":"route","source":"book"])
    a.receive(["kind":"online","value":false])
    precondition(releases == [.keyDown,.keyUp] && !a.remote && !a.online && a.route == "book")
    a.receive(["kind":"input","event":["type":"key","t":10,"code":2,"flags":0]])
    precondition(releases.count == 2)
    a.online = true
    var clipboardChangeCount = 42
    a.pasteboardRevision = { clipboardChangeCount }
    a.select(.keyDown, 8, .maskCommand, false, target: "mini")
    a.select(.keyDown, 7, .maskCommand, false, target: "mini")
    precondition(output.compactMap { $0["op"] as? String } == ["copy","cut"])
    precondition(output.compactMap { $0["baseline"] as? Int } == [42,42])
    a.route = "book"; clipboardChangeCount = 43
    // A local copy completed before the worker's route update.
    precondition(!a.intercept(.keyDown, 9, .maskCommand, false))
    precondition(!output.contains { $0["kind"] as? String == "paste" })
    testBookCursor()
    print("tb-input self-test passed; no OS input posted")
}

private func testForwardedPasteKeys() {
    let target = Adapter("mini")
    target.online = true
    target.route = "mini"
    target.injector.post = { _ in }
    target.pasteboardRevision = { 12 }
    var sent: [Row] = []
    target.writer = { sent.append($0) }
    func edge(_ code: Int, _ down: Bool, repeatKey: Bool = false) -> Row {
        ["type": "key", "code": code, "t": down ? 10 : 11, "flags": CGEventFlags.maskCommand.rawValue, "repeat": repeatKey ? 1 : 0]
    }
    for code in [8, 7] { // Command-C and Command-X
        let down = edge(code, true), up = edge(code, false)
        precondition(target.acceptForwardedKey(down))
        target.injector.apply(down) { _ in }
        precondition(!target.acceptForwardedKey(down))
        precondition(target.acceptForwardedKey(edge(code, true, repeatKey: true)))
        precondition(target.acceptForwardedKey(up))
        target.injector.apply(up) { _ in }
        precondition(!target.acceptForwardedKey(up))
    }
    precondition(sent.compactMap { $0["op"] as? String } == ["copy", "cut"])
    target.withheldPaste = [.local, .forwarded]
    precondition(!target.acceptForwardedKey(edge(9, false)) && target.withheldPaste == [.local])
    precondition(target.intercept(.keyUp, 9, [], false) && target.withheldPaste.isEmpty)
    precondition(target.acceptForwardedKey(edge(9, true))) // Local clipboard, pass straight through.
}

private func testWakeRouting() {
    let book = Adapter("book"), mini = Adapter("mini")
    var commands = [Row](), wakes = 0
    book.writer = { commands.append($0) }
    book.reason = "ok"
    book.requestEdgeWake(now: 1, inForeground: { true })
    book.receive(["kind":"wakeCapability", "value":true])
    book.requestEdgeWake(now: 2, inForeground: { false })
    book.requestEdgeWake(now: 3, inForeground: { true })
    book.requestEdgeWake(now: 4, inForeground: { true })
    precondition(commands.compactMap { $0["kind"] as? String } == ["wakeDisplay"] && !book.remote)
    book.wakeScreen = { preconditionFailure("Book must never wake its own display") }
    book.receive(["kind":"wakeDisplay"])
    var time: TimeInterval = 0, samples = 0
    mini.wakeClock = { time }
    mini.readDisplaySleep = { samples += 1; return false }
    mini.wakeScreen = { wakes += 1 }
    mini.injector.post = { _ in preconditionFailure("sleeping or locked mini received input") }
    mini.locked = true
    mini.updateScreenSleep(true)
    mini.receive(commands[0])
    let press: Row = ["kind":"input", "event":["type":"button","flags":0,"down":true,"button":0]]
    let release: Row = ["kind":"input", "event":["type":"button","flags":0,"down":false,"button":0]]
    mini.receive(press)
    precondition(wakes == 1 && !mini.remote && !mini.online)
    // A focus sent before the lock raced with the inactivity report. It may
    // still light the display, even when CG claims awake. It must never acquire.
    mini.receive(["kind":"focus", "remote":true])
    precondition(wakes == 2 && !mini.remote && !mini.online)
    mini.sleeping = true
    mini.receive(commands[0])
    precondition(wakes == 2)
    mini.sleeping = false; mini.locked = false
    mini.reason = "ok"; mini.remote = true; mini.online = true
    samples = 0
    mini.checkDisplayWake()
    precondition(samples == 0)
    mini.receive(press)
    mini.checkDisplayWake()
    precondition(samples == 0 && wakes == 3 && mini.injector.heldButtons.isEmpty)
    time = 1; mini.checkDisplayWake()
    time += 0.25; mini.checkDisplayWake()
    mini.receive(release)
    time += 1; mini.checkDisplayWake()
    precondition(samples == 2 && wakes == 3 && mini.injector.heldButtons.isEmpty)

    // If CG never reports an awake display, return control to Book. Polling
    // and synthetic input both stop even if there was no wake notification.
    mini.readDisplaySleep = { samples += 1; return nil }
    mini.remote = true; mini.updateScreenSleep(true)
    mini.receive(press)
    time += 8; mini.checkDisplayWake()
    time += 1; mini.checkDisplayWake()
    precondition(!mini.remote && samples == 2 && wakes == 4)
}

private func testDesktopGestureReceipts() {
    let mini = Adapter("mini")
    var reports = [Row]()
    mini.writer = { if let receipt = $0["desktopGesture"] as? Row { reports.append(receipt) } }
    mini.injector.post = { _ in preconditionFailure("inactive mini posted input") }
    for action in ["missionControl","spaceRight","spaceRight","spaceLeft"] {
        mini.receive(["kind":"input","event":["type":"gesture","action":action]])
    }
    precondition(reports.compactMap { $0["action"] as? String } == ["spaceRight","spaceRight","spaceLeft"])
    precondition(reports.allSatisfy { $0["result"] as? String == "input-blocked" })
    precondition(reports.last?["left"] as? UInt64 == 1 && reports.last?["right"] as? UInt64 == 2)
}

private func testBookCursor() {
    let book = Adapter("book")
    let first = Desktop([CGRect(x: -800, y: 100, width: 800, height: 500),
                         CGRect(x: 0, y: -100, width: 1000, height: 601)])
    let resized = Desktop([CGRect(x: -1200, y: -500, width: 1200, height: 801)])
    var associations = [boolean_t](), warps = [CGPoint](), visibility = [Bool](), rows = [Row]()
    var canWarp = true
    book.bookCursor.associate = { associations.append($0); return .success }
    book.bookCursor.warp = { warps.append($0); return canWarp ? .success : .failure }
    book.bookCursor.hide = { visibility.append(false); return { visibility.append(true) } }
    book.writer = { rows.append($0) }
    book.online = true; book.reason = "ok"
    let entry = CGPoint(x: 999, y: 200)
    let anchor = CGPoint(x: 984, y: 200)
    precondition(book.armBook(entry, on: first))
    precondition(book.remote && associations == [0] && warps == [anchor] && visibility == [false])

    for (index, type) in moves.enumerated() {
        let p = index == 0 ? anchor : CGPoint(x: anchor.x - 50, y: anchor.y)
        let event = CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: p, mouseButton: .left)!
        event.setIntegerValueField(.mouseEventDeltaX, value: -12)
        event.setIntegerValueField(.mouseEventDeltaY, value: 3)
        book.forwardBook(event)
        let row = rows.last?["event"] as? Row
        precondition(row?["dx"] as? Int64 == -12 && row?["dy"] as? Int64 == 3)
        precondition(book.remote && warps.count == 1 + index && warps.last == anchor)
    }
    book.updateDesktop(first)
    precondition(warps.count == moves.count)
    book.updateDesktop(resized)
    precondition(book.remote && warps.last == CGPoint(x: -16, y: -100))
    book.receive(["kind":"return","y":0.25])
    book.dropFocus(y: 0.1)
    precondition(!book.remote && book.bookCursor.anchor == nil && associations == [0,1] && visibility == [false,true])
    precondition(warps.last == resized.point(left: false, y: 0.25))

    book.edgeArmed = true
    canWarp = false
    precondition(!book.armBook(entry, on: first) && !book.remote && book.bookCursor.anchor == nil)
    precondition(associations.suffix(2) == [0,1] && visibility.count == 2)
    canWarp = true
    precondition(book.armBook(entry, on: first))
    canWarp = false
    let drift = CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: entry, mouseButton: .left)!
    book.forwardBook(drift)
    precondition(!book.remote && rows.last?["remote"] as? Bool == false && visibility.last == true)
    precondition(associations.last == 1 && book.bookCursor.anchor == nil)
    book.edgeArmed = true; canWarp = true
    precondition(book.armBook(entry, on: first))
    canWarp = false; book.updateDesktop(resized)
    precondition(!book.remote && visibility.last == true && associations.last == 1)
    book.edgeArmed = true; canWarp = true
    precondition(book.armBook(entry, on: first))
    book.receive(["kind":"online","value":false])
    precondition(!book.remote && !book.online && book.bookCursor.anchor == nil)
    precondition(associations.last == 1 && visibility.last == true)

    // At reconnect the pointer can still be parked at the right edge.
    // Readiness alone must not create a focus event or touch the cursor.
    let count = rows.count, associationCount = associations.count
    book.receive(["kind":"online","value":true])
    precondition(book.edgeArmed && !book.remote && rows.count == count && associations.count == associationCount)
    let edgePush = CGEvent(mouseEventSource: nil, mouseType: .mouseMoved,
                           mouseCursorPosition: entry, mouseButton: .left)!
    edgePush.flags = []
    edgePush.setIntegerValueField(.mouseEventDeltaX, value: -1)
    precondition(!book.pushRightEdge(edgePush, pressedButtons: { 0 }))
    edgePush.setIntegerValueField(.mouseEventDeltaX, value: 1)
    precondition(!book.pushRightEdge(edgePush, pressedButtons: { 1 }))
    var now = 0.0
    book.wakeClock = { now }
    book.wakeCapable = true
    book.edgeWakeIntent.readSource = { _ in .init(pid: 123, point: entry) }
    precondition(book.pushRightEdge(edgePush, pressedButtons: { 0 }))
    precondition(book.remote && rows.last?["kind"] as? String == "focus")
    func wakeCount() -> Int { rows.filter { $0["kind"] as? String == "wakeDisplay" }.count }
    now = 2.49
    book.forwardBook(edgePush)
    precondition(wakeCount() == 0)
    now = 2.5
    book.forwardBook(edgePush)
    precondition(wakeCount() == 1 && rows.last?["kind"] as? String == "input")
    book.receive(["kind":"return","y":0.25])
    now = 12
    book.wakeOnPointerActivity(edgePush)
    precondition(wakeCount() == 1)
    book.receive(["kind":"online","value":true])
    precondition(!book.remote && !book.edgeArmed && !book.pushRightEdge(edgePush, pressedButtons: { 0 }))
}
