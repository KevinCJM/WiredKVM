import CoreGraphics
import Foundation

@main
enum QuartzReportTest {
    static func main() throws {
        func key(_ code: CGKeyCode, _ type: CGEventType, _ flags: CGEventFlags = [],
                 repeated: Bool = false) -> Row {
            let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: type == .keyDown)!
            event.type = type
            event.flags = flags
            event.setIntegerValueField(.keyboardEventAutorepeat, value: repeated ? 1 : 0)
            event.setIntegerValueField(.keyboardEventKeyboardType, value: 40) // ANSI
            return encodeEvent(event)!
        }

        let left = CGEventFlags.maskShift.union(CGEventFlags(rawValue: 2))
        let right = CGEventFlags.maskShift.union(CGEventFlags(rawValue: 4))
        let both = left.union(right)
        let rows = [
            key(0, .keyDown, repeated: true), // orphan repeat
            key(0, .keyDown), key(0, .keyDown), key(0, .keyDown, repeated: true),
            key(0, .keyUp), key(0, .keyUp),
            key(56, .flagsChanged, left), key(60, .flagsChanged, .maskShift),
            key(60, .flagsChanged, both), key(56, .flagsChanged, right),
            key(18, .keyDown, right), key(18, .keyUp, right), // Shift+1
            key(56, .flagsChanged, both), key(60, .flagsChanged),
            key(57, .flagsChanged, .maskAlphaShift), key(57, .flagsChanged),
            key(63, .flagsChanged, .maskSecondaryFn),
        ]
        let data = try JSONSerialization.data(withJSONObject: rows)
        data.withUnsafeBytes { buffer in
            check_quartz_reports(buffer.baseAddress, buffer.count)
        }
        print("Quartz keyboard reports passed (\(rows.count) events)")
    }
}
