import Foundation

// Feed the same 96-byte layout that the observer receives, using artificial
// positions only. Never load the framework or open a device.
func testTouchFrames() {
    func sample(_ phases: [Int32], _ dx: [Float], dy: Float = 0) -> TouchFrame {
        var records = Data(count: phases.count * 96)
        records.withUnsafeMutableBytes { (buffer: UnsafeMutableRawBufferPointer) in
            for i in phases.indices {
                let start = i * 96
                buffer.storeBytes(of: UInt32(42), toByteOffset: start, as: UInt32.self)
                buffer.storeBytes(of: 5.0, toByteOffset: start + 8, as: Double.self)
                buffer.storeBytes(of: Int32(i), toByteOffset: start + 16, as: Int32.self)
                buffer.storeBytes(of: phases[i], toByteOffset: start + 20, as: Int32.self)
                buffer.storeBytes(of: Float(0.2) + Float(i) * 0.1 + dx[i], toByteOffset: start + 32, as: Float.self)
                buffer.storeBytes(of: Float(0.5) + dy, toByteOffset: start + 36, as: Float.self)
            }
        }
        return records.withUnsafeBytes { TouchFrame($0.baseAddress, phases.count, 5, 42)! }
    }
    let down = sample([3, 4, 4, 4], [0, 0, 0, 0])
    let end = sample([5, 4, 4, 4], [-0.12, -0.12, -0.12, -0.12])
    precondition(end.contacts.count == 3 && end.ending.count == 1)
    var swipe = FourFingerSwipe()
    func move(_ frame: TouchFrame) -> String? { swipe.update(frame.contacts, ending: frame.ending) }
    precondition(move(down) == nil)
    precondition(move(end) == "spaceRight")
    precondition(move(down) == nil && move(end) == nil) // a momentary lift did not start a new swipe
    let lifted = sample([5, 5, 5, 5], [0, 0, 0, 0])
    precondition(move(lifted) == nil)
    precondition(move(down) == nil)
    precondition(move(sample([5, 5, 5, 5], [0, 0, 0, 0], dy: 0.13)) == "missionControl")
    precondition(move(down) == nil)
    precondition(move(sample([4, 4, 4, 4], [0.45, 0, 0, 0])) == nil) // one moving finger
    precondition(move(sample([6, 2, 4, 4], [0.12, 0.12, 0.12, 0.12])) == nil)
    precondition(move(sample([5, 5, 5, 5], [0.12, 0.12, 0.12, 0.12])) == nil)

    // Internal SPI pad reports 12480 x 7680. These are per-axis fractions,
    // so a 7% sideways and 6% upward motion is predominantly horizontal.
    var calibrated = FourFingerSwipe(width: 12480, height: 7680)
    func feed(_ phases: [Int32], _ x: Float, _ y: Float, _ time: Double) -> String? {
        let f = sample(phases, Array(repeating: x, count: phases.count), dy: y)
        return calibrated.update(f.contacts, ending: f.ending, at: time)
    }
    let four: [Int32] = [4, 4, 4, 4], three: [Int32] = [4, 4, 4]
    for (distance, action) in [(Float(0.07), "spaceLeft"), (-0.07, "spaceRight")] {
        precondition(feed(four, 0, 0, 10) == nil)
        precondition(feed(four, distance, 0.06, 10.04) == action)
        precondition(feed(three, distance * 2, 0.06, 10.05) == nil)
        precondition(feed(four, distance * 2, 0.06, 10.06) == nil)
        precondition(feed([], 0, 0, 10.1) == nil)
    }
    for (distance, action) in [(Float(0.11), "missionControl"), (-0.11, "appWindows")] {
        precondition(feed(four, 0, 0, 11) == nil)
        precondition(feed(four, 0.02, distance, 11.04) == action)
        precondition(feed([], 0, 0, 11.08) == nil)
    }
    precondition(feed(four, 0, 0, 12) == nil)
    precondition(feed(four, 0.045, 0.01, 12.03) == nil)
    precondition(feed(four, -0.04, 0, 12.04) == nil)
    precondition(feed(four, 0.065, 0.084, 12.06) == nil) // ambiguous diagonal
    precondition(feed([], 0, 0, 12.08) == nil)
    precondition(feed(four, 0, 0, 13) == nil)
    precondition(feed([4, 4, 4, 5], -0.04, 0.01, 13.04) == nil)
    precondition(feed(three, -0.07, 0.04, 13.07) == "spaceRight")
    precondition(feed([], 0, 0, 13.1) == nil)
    precondition(feed(four, 0, 0, 14) == nil)
    precondition(feed(three, 0.04, 0.01, 14.04) == nil)
    precondition(feed(three, 0.15, 0, 14.12) == nil) // independent three-finger drag
    precondition(feed(four, 0, 0, 15) == nil)
    precondition(feed(three, 0, 0, 15.01) == nil) // stationary fourth-finger tap
    precondition(feed(three, 0.12, 0, 15.03) == nil)
    precondition(feed([4, 4], 0, 0, 16) == nil)
    precondition(feed([4, 4], 0.3, 0, 16.06) == nil)
    for (width, height) in [(nil, nil), (-1, 2), (100, 1), (NSNumber(value: true), 1)] as [(NSNumber?, NSNumber?)] {
        calibrated = FourFingerSwipe(width: width, height: height)
        precondition(feed(four, 0, 0, 17) == nil)
        precondition(feed(four, 0.07, 0.06, 17.01) == nil)
        precondition(feed(four, 0.11, 0.04, 17.02) == "spaceLeft")
    }
}
