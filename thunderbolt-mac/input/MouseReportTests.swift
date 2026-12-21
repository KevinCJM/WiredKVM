import AppKit

func runMouseReportTests() {
    let injector = Injector()
    injector.desktop = Desktop([CGRect(x: 0, y: 0, width: 200, height: 100)])
    injector.position = CGPoint(x: 50, y: 50)
    var events = [CGEvent]()
    injector.post = { events.append($0) }
    func send(_ row: Row) {
        let data = try! JSONSerialization.data(withJSONObject: row.merging(["flags": 0]) { old, _ in old })
        injector.apply(try! JSONSerialization.jsonObject(with: data) as! Row) { _ in preconditionFailure() }
    }
    func press(_ b: Int, _ time: Double) { send(["type":"button", "button":b, "down":true, "time":time]) }
    func lift(_ b: Int) { send(["type":"button", "button":b, "down":false]) }
    func click(_ b: Int, _ time: Double) { press(b, time); lift(b) }
    func lastClick() -> Int64 { events.last!.getIntegerValueField(.mouseEventClickState) }

    for b in [0, 1, 0, 0, 0] { click(b, 1) }
    precondition(events.map { $0.getIntegerValueField(.mouseEventClickState) } == [1,1,1,1,1,1,2,2,3,3])
    let numbers = events.map { $0.getIntegerValueField(.mouseEventNumber) }
    precondition(Set(numbers).count == 5)
    for n in stride(from: 0, to: numbers.count, by: 2) { precondition(numbers[n] == numbers[n + 1]) }

    // JSON round trip through the capture encoder for an extended button and
    // pressure-sensitive drag. Change the up metadata to check down/up pairing.
    let other = CGMouseButton(rawValue: 4)!
    for type in [CGEventType.otherMouseDown, .otherMouseDragged, .otherMouseUp] {
        let event = CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: .zero, mouseButton: other)!
        event.flags = .maskAlternate
        event.setIntegerValueField(.mouseEventNumber, value: type == .otherMouseDown ? 501 : 777)
        event.setIntegerValueField(.mouseEventButtonNumber, value: 4)
        event.setDoubleValueField(.mouseEventPressure, value: type == .otherMouseDragged ? 0.75 : type == .otherMouseDown ? 0.4 : 0)
        send(encodeEvent(event)!)
        let actual = events.last!
        precondition(actual.type == type && actual.flags == .maskAlternate)
        precondition(actual.getIntegerValueField(.mouseEventButtonNumber) == 4 &&
                     actual.getIntegerValueField(.mouseEventNumber) == 501 && lastClick() == 1)
        precondition(actual.getDoubleValueField(.mouseEventPressure) == event.getDoubleValueField(.mouseEventPressure))
    }

    click(0, 50); press(0, 50); precondition(lastClick() == 2)
    send(["type":"move", "dx":8, "dy":0])
    send(["type":"move", "dx":-8, "dy":0])
    lift(0); precondition(lastClick() == 2)
    click(0, 50); precondition(lastClick() == 1)
    press(0, 50); press(3, 50)
    send(["type":"move", "dx":1, "dy":0, "button":3])
    precondition(events.last!.type == .otherMouseDragged && events.last!.getIntegerValueField(.mouseEventButtonNumber) == 3)
    lift(0); lift(3); click(3, 50); precondition(lastClick() == 1)

    let wheel: Row = ["type":"scroll", "axes":[0, 0, 5, -2, 1, 0, 1], "fraction":[0.25, -0.5]]
    send(wheel); click(3, 50); precondition(lastClick() == 1)
    injector.release()
    precondition(events.last!.getIntegerValueField(.scrollWheelEventScrollPhase) == 8)
    click(3, 50); precondition(lastClick() == 1)
    injector.desktop = Desktop([CGRect(x: 0, y: 0, width: 300, height: 100)])
    click(3, 50); precondition(lastClick() == 1)
    click(3, 49); precondition(lastClick() == 1)

    let eventCount = events.count, position = injector.position
    send(["type":"button", "button":0, "down":1])
    send(["type":"button", "button":32, "down":true])
    send(["type":"button", "button":1, "down":true, "pressure":1.1])
    send(["type":"button", "button":1, "down":true, "time":true])
    send(["type":"button", "button":1, "down":true, "number":0.25])
    send(["type":"move", "dx":5, "dy":0, "button":-1])
    send(["type":"move", "dx":5, "dy":0, "pressure":false])
    for invalid: [Any] in [[true,0,0,0,0,0,1], [0,0,0,0,16,0,1], [0,0,0,0,0,4,1], [0,0,0,0,0,0,2]] {
        send(wheel.merging(["axes":invalid]) { _, new in new })
    }
    precondition(events.count == eventCount && injector.heldButtons.isEmpty && injector.position == position)
}
