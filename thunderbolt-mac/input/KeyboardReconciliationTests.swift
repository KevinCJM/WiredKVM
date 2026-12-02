import CoreGraphics

func testKeyboardReconciliation() {
    let injector = Injector()
    var events = [CGEvent]()
    injector.post = { events.append($0) }
    func key(_ code: Int, _ type: CGEventType, flags: CGEventFlags = [], repeatCount: Int = 0,
             accepted: Bool = true) {
        let row: Row = ["type": "key", "code": code, "t": type.rawValue, "flags": flags.rawValue,
                        "repeat": repeatCount, "keyboard": 42]
        let count = events.count
        precondition(injector.acceptsKey(row) == accepted)
        injector.apply(row) { _ in preconditionFailure() }
        precondition(events.count == count + (accepted ? 1 : 0))
        if accepted {
            let event = events.last!
            precondition(event.type == type && event.flags == flags)
            precondition(event.getIntegerValueField(.keyboardEventKeycode) == Int64(code))
            precondition(event.getIntegerValueField(.keyboardEventKeyboardType) == 42)
            precondition(event.getIntegerValueField(.keyboardEventAutorepeat) == Int64(repeatCount))
        }
    }
    key(8, .keyUp, accepted: false)
    key(8, .keyDown, repeatCount: 1, accepted: false)
    key(8, .keyDown)
    key(8, .keyDown, accepted: false)
    key(8, .keyDown, repeatCount: 1)
    key(8, .keyDown, repeatCount: 1)
    key(8, .keyUp)
    key(8, .keyUp, accepted: false)
    key(8, .keyDown, repeatCount: 1, accepted: false)

    let leftShift = CGEventFlags.maskShift.union(CGEventFlags(rawValue: 2))
    let rightShift = CGEventFlags.maskShift.union(CGEventFlags(rawValue: 4))
    let both = leftShift.union(rightShift)
    key(56, .flagsChanged, flags: leftShift)
    key(56, .flagsChanged, flags: leftShift, accepted: false)
    key(60, .flagsChanged, flags: both)
    key(56, .flagsChanged, flags: rightShift)
    key(56, .flagsChanged, flags: rightShift, accepted: false)
    precondition(injector.heldKeys == [60])
    key(60, .flagsChanged)

    // An arrow can carry an intrinsic Fn flag without the Fn key being down.
    key(124, .keyDown, flags: .maskSecondaryFn)
    precondition(injector.heldKeys == [124])
    key(124, .keyUp, flags: .maskSecondaryFn)
    key(63, .flagsChanged, flags: .maskSecondaryFn)
    key(63, .flagsChanged, flags: .maskSecondaryFn, accepted: false)
    key(63, .flagsChanged)

    key(57, .flagsChanged, flags: .maskAlphaShift)
    key(57, .flagsChanged, flags: .maskAlphaShift, accepted: false)
    key(56, .flagsChanged, flags: leftShift.union(.maskAlphaShift))
    key(60, .flagsChanged, flags: both.union(.maskAlphaShift))
    let arrowFlags = both.union([.maskNumericPad, .maskSecondaryFn, .maskAlphaShift])
    key(124, .keyDown, flags: arrowFlags)
    events.removeAll()
    injector.release()
    precondition(events.map { $0.getIntegerValueField(.keyboardEventKeycode) } == [124,56,60])
    precondition(events.allSatisfy { $0.getIntegerValueField(.keyboardEventKeyboardType) == 42 })
    precondition(events.map(\.type) == [.keyUp,.flagsChanged,.flagsChanged])
    precondition(events.map(\.flags) == [arrowFlags,rightShift.union(.maskAlphaShift),.maskAlphaShift])
    precondition(injector.heldKeys.isEmpty)
    injector.release()
    precondition(events.count == 3)
    key(124, .keyUp, accepted: false)
    // A latched Caps Lock continues until its next explicit off transition.
    key(57, .flagsChanged)
    key(57, .flagsChanged, accepted: false)
}
