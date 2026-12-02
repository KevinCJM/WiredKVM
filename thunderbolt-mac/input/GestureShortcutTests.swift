import CoreGraphics

// Test with a deterministic preference domain and an in-memory event sink.
func testGestureShortcuts() {
    let injector = Injector()
    var preferences: Row = [:]
    var physical: CGEventFlags = []
    var events = [CGEvent]()
    injector.gesturePreferences = { preferences }
    injector.physicalFlags = { physical }
    injector.post = { events.append($0) }
    func perform(_ action: String) {
        events.removeAll()
        injector.apply(["type": "gesture", "action": action]) { _ in preconditionFailure() }
    }
    func entry(_ key: Int, _ flags: CGEventFlags) -> Row {
        ["enabled": true, "value": ["type": "standard", "parameters": [65535, key, Int(flags.rawValue)]]]
    }
    func codes() -> [Int64] { events.map { $0.getIntegerValueField(.keyboardEventKeycode) } }

    let defaults: [(String, Int64)] = [("spaceLeft",123), ("spaceRight",124), ("missionControl",126), ("appWindows",125)]
    let leftControl = CGEventFlags.maskControl.union(CGEventFlags(rawValue: 0x1))
    let leftShift = CGEventFlags.maskShift.union(CGEventFlags(rawValue: 0x2))
    let leftCommand = CGEventFlags.maskCommand.union(CGEventFlags(rawValue: 0x8))
    let systemSource = CGEventSource(stateID: .privateState)
    func reference(_ key: Int64, down: Bool) -> CGEvent {
        // Quartz also constructs keyboard events with its default (nil) source.
        // Sandboxed and translated processes may lack a private event source.
        guard let event = CGEvent(keyboardEventSource: systemSource, virtualKey: CGKeyCode(key), keyDown: down)
        else { preconditionFailure("Quartz could not construct a reference key event") }
        return event
    }
    func nativeArrowFlags(_ key: Int64, down: Bool) -> CGEventFlags {
        reference(key, down: down).flags.intersection([.maskNumericPad, .maskSecondaryFn])
    }
    for (action, key) in defaults {
        perform(action)
        precondition(injector.gestureStatus == "shortcut-posted")
        precondition(codes() == [59,key,key,59])
        precondition(events.map(\.type) == [.flagsChanged,.keyDown,.keyUp,.flagsChanged])
        let combo = leftControl.union(.maskSecondaryFn)
        precondition(events.map(\.flags) == [leftControl,combo.union(nativeArrowFlags(key, down: true)),combo.union(nativeArrowFlags(key, down: false)),[]])
        for (event, down) in zip(events, [true,true,false,false]) {
            let keyEvent = reference(event.getIntegerValueField(.keyboardEventKeycode), down: down)
            precondition(event.getIntegerValueField(.keyboardEventKeyboardType) == keyEvent.getIntegerValueField(.keyboardEventKeyboardType))
        }
        precondition(events.allSatisfy { $0.getIntegerValueField(.eventSourceUserData) == marker })
    }
    // Actual defaults on the controlled Mac: both entries contain only enabled=true.
    for (action, id, key) in [("spaceLeft", "79", Int64(123)), ("spaceRight", "81", Int64(124))] {
        perform(action)
        let defaultFlags = events.map(\.flags)
        preferences[id] = ["enabled": true]
        perform(action)
        precondition(injector.gestureStatus == "shortcut-posted" && codes() == [59,key,key,59])
        precondition(events.map(\.flags) == defaultFlags)
        preferences[id] = ["enabled": true, "value": [String: Any]()]
        perform(action)
        precondition(injector.gestureStatus == "shortcut-unsupported" && events.isEmpty)
    }
    let custom: CGEventFlags = [.maskCommand, .maskShift]
    preferences["79"] = entry(1, custom)
    perform("spaceLeft")
    precondition(codes() == [56,55,1,1,55,56])
    let chord = leftCommand.union(leftShift)
    precondition(events.map(\.flags) == [leftShift,chord,chord,chord,leftShift,[]])
    // A configured arrow without an explicit Function flag still retains the
    // flags of the key itself. Disabling the right action stops only that action.
    preferences["81"] = entry(124, .maskControl)
    perform("spaceRight")
    precondition(events.map(\.flags) == [leftControl,leftControl.union(nativeArrowFlags(124, down: true)),
                                       leftControl.union(nativeArrowFlags(124, down: false)),[]])
    preferences["81"] = ["enabled": false]
    perform("spaceRight")
    precondition(events.isEmpty && injector.gestureStatus == "shortcut-disabled")

    preferences["79"] = ["enabled": false]
    perform("spaceLeft")
    precondition(events.isEmpty && injector.gestureStatus == "shortcut-disabled")
    preferences["79"] = entry(65535, custom)
    perform("spaceLeft")
    precondition(events.isEmpty && injector.gestureStatus == "shortcut-unsupported")
    preferences["79"] = entry(1, .maskHelp)
    perform("spaceLeft")
    precondition(events.isEmpty && injector.gestureStatus == "shortcut-unsupported")

    physical = .maskAlternate
    perform("missionControl")
    precondition(events.isEmpty && injector.gestureStatus == "shortcut-busy")
    physical = []
    func changeModifier(_ code: Int, _ flags: CGEventFlags) {
        injector.apply(["type": "key", "code": code, "t": CGEventType.flagsChanged.rawValue,
                        "flags": flags.rawValue]) { _ in preconditionFailure() }
    }
    changeModifier(59, leftControl)
    perform("missionControl")
    precondition(events.isEmpty && injector.heldKeys == [59])
    changeModifier(59, [])
    changeModifier(57, .maskAlphaShift)
    physical = .maskAlphaShift
    perform("missionControl")
    precondition(codes() == [59,126,126,59] && injector.heldKeys.isEmpty)
    precondition(events.allSatisfy { $0.flags.contains(.maskAlphaShift) } && events.last?.flags == .maskAlphaShift)
    perform("unknown")
    precondition(events.isEmpty)
}
