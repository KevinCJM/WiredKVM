import AppKit

// Constructs and inspects Quartz events in memory. Never creates an event tap,
// changes cursor association, opens the trackpad or posts to the window server.
func selfTest() {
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
    send(["type":"move","dx":-1000,"dy":0])
    precondition(returned == nil)
    click(false, 10); send(["type":"move","dx":-1,"dy":0])
    precondition(returned?.x == -500)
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
    send(["type":"gesture","action":"spaceLeft"])
    precondition(events.suffix(2).map(\.type) == [.keyDown,.keyUp])
    precondition(events.last!.flags == .maskControl && events.last!.getIntegerValueField(.keyboardEventKeycode) == 123)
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
    print("tb-input self-test passed; no OS input posted")
}
