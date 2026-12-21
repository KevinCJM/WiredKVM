import Foundation
import IOKit
import Darwin

// MultitouchSupport has no public record contract. This layout is validated only
// for the Book's built-in SPI trackpad on 15.6.1. An ABI/clock mismatch stops it.
typealias Device = UnsafeRawPointer
private typealias ContactCallback = @convention(c) (Device?, UnsafeRawPointer?, Int, Double, Int) -> Int32
private typealias DeviceList = @convention(c) () -> Unmanaged<CFArray>?
private typealias DeviceFlag = @convention(c) (Device) -> UInt8
private typealias DeviceService = @convention(c) (Device) -> io_service_t
private typealias RegisterContact = @convention(c) (Device, ContactCallback) -> Void
private typealias StartContact = @convention(c) (Device, Int32) -> Int32
private typealias StopContact = @convention(c) (Device) -> Int32

private struct TouchAPI {
    let list: DeviceList, builtin: DeviceFlag, running: DeviceFlag, service: DeviceService
    let register: RegisterContact, unregister: RegisterContact
    let start: StartContact, stop: StopContact

    init?() {
        guard let lib = dlopen("/System/Library/PrivateFrameworks/MultitouchSupport.framework/MultitouchSupport", RTLD_NOW) else { return nil }
        func sym<T>(_ name: String, _ t: T.Type) -> T? {
            guard let ptr = dlsym(lib, name) else { return nil }
            return unsafeBitCast(ptr, to: t)
        }
        guard let list = sym("MTDeviceCreateList", DeviceList.self),
              let builtin = sym("MTDeviceIsBuiltIn", DeviceFlag.self),
              let running = sym("MTDeviceIsRunning", DeviceFlag.self),
              let service = sym("MTDeviceGetService", DeviceService.self),
              let register = sym("MTRegisterContactFrameCallback", RegisterContact.self),
              let unregister = sym("MTUnregisterContactFrameCallback", RegisterContact.self),
              let start = sym("MTDeviceStart", StartContact.self),
              let stop = sym("MTDeviceStop", StopContact.self) else { return nil }
        self.list = list; self.builtin = builtin; self.running = running; self.service = service
        self.register = register; self.unregister = unregister; self.start = start; self.stop = stop
        // Keep the code mapped until process exit, including throughout late callbacks.
    }
}

struct FourFingerSwipe {
    // The two normalized axes each span 0...1 despite different physical
    // lengths. The scale is relative to pad height; no unit assumption.
    private let widthToHeight: CGFloat
    private var origins = [Int32: CGPoint]()
    private var fired = false
    private var liftingSince: Double?

    init(width: NSNumber? = nil, height: NSNumber? = nil) {
        widthToHeight = Self.surfaceRatio(width: width, height: height)
    }

    private static func surfaceRatio(width: NSNumber?, height: NSNumber?) -> CGFloat {
        guard let width, let height,
              CFGetTypeID(width) == CFNumberGetTypeID(), CFGetTypeID(height) == CFNumberGetTypeID(),
              width.doubleValue.isFinite, height.doubleValue.isFinite,
              width.doubleValue > 0, height.doubleValue > 0 else { return 1 }
        let ratio = width.doubleValue / height.doubleValue
        return (1...2.5).contains(ratio) ? CGFloat(ratio) : 1
    }

    private mutating func begin(_ contacts: [Int32: CGPoint]) {
        origins = contacts.count == 4 ? contacts : [:]
        fired = false
        liftingSince = nil
    }

    mutating func update(_ contacts: [Int32: CGPoint], ending: [Int32: CGPoint] = [:],
                         at time: Double = ProcessInfo.processInfo.systemUptime) -> String? {
        // A momentary lift/recontact of one finger is still the same swipe.
        if fired {
            if contacts.count >= 3 && contacts.keys.filter({ origins[$0] != nil }).count >= 3 { return nil }
            begin(contacts)
            return nil
        }
        guard !origins.isEmpty, contacts.count <= 4,
              contacts.keys.allSatisfy({ origins[$0] != nil }) else {
            begin(contacts)
            return nil
        }
        if let liftingSince, !(0...0.060).contains(time - liftingSince) {
            begin(contacts)
            return nil
        }
        // BreakTouch (5) carries the final location, but is never counted as
        // a finger down. Evaluate this last sample before dropping the chord.
        let deltas = origins.compactMap { id, origin -> CGPoint? in
            guard let point = contacts[id] ?? ending[id] else { return nil }
            return CGPoint(x: point.x - origin.x, y: point.y - origin.y)
        }
        guard deltas.count >= 3 else { begin(contacts); return nil }
        func commonDelta(_ axis: KeyPath<CGPoint, CGFloat>) -> CGFloat {
            // Require at least three of the four fingers to move together.
            let values = deltas.map { $0[keyPath: axis] }.sorted()
            if values[values.count - 3] > 0 { return values[values.count - 3] }
            return min(0, values[2])
        }
        let dx = commonDelta(\.x), dy = commonDelta(\.y)
        let physicalX = abs(dx) * widthToHeight
        let action: String
        if liftingSince == nil && abs(dy) > 0.085 && abs(dy) > abs(dx) * 1.35 {
            action = dy > 0 ? "missionControl" : "appWindows"
        } else if abs(dx) > 0.05 && physicalX > 0.085 && physicalX > abs(dy) * 1.35 {
            action = dx > 0 ? "spaceLeft" : "spaceRight"
        } else {
            // Complete an already-moving four-finger chord when one finger
            // lifts slightly earlier. A stationary fourth-finger tap cannot
            // turn a subsequent three-finger drag into a desktop switch.
            if contacts.count == 4 { liftingSince = nil }
            else if contacts.count == 3 && physicalX > 0.035 && physicalX > abs(dy) * 1.35 {
                liftingSince = liftingSince ?? time
            } else { begin(contacts) }
            return nil
        }
        fired = contacts.count >= 3
        if !fired { begin(contacts) }
        return action
    }
}

final class TouchStream {
    static let shared = TouchStream()
    var status = "idle"
    var onStatus: () -> Void = {}
    var onSwipe: (String) -> Void = { _ in }
    private lazy var api = TouchAPI()
    private var devices: CFArray?
    private var failedStop: CFArray?
    private var active: Device?
    private let lock = NSLock()
    private var generation = 0, reported = false, fault = false
    private var swipe = FourFingerSwipe()

    func enable() {
#if arch(arm64)
        let os = ProcessInfo.processInfo.operatingSystemVersion
        guard (os.majorVersion, os.minorVersion, os.patchVersion) == (15, 6, 1) else { change("unsupported-macos"); return }
        guard failedStop == nil else { change("observer-stop-failed"); return }
        guard active == nil else { return }
        guard let api, let array = api.list()?.takeRetainedValue() else { change("observer-unavailable"); return }
        let n = CFArrayGetCount(array)
        guard (1...32).contains(n) else { change("no-built-in-trackpad"); return }
        let matches: [Device] = (0..<n).compactMap { i in
            guard let d = CFArrayGetValueAtIndex(array, i), api.builtin(d) != 0 else { return nil }
            let port = api.service(d)
            func str(_ name: String) -> String? {
                IORegistryEntryCreateCFProperty(port, name as CFString, nil, 0)?.takeRetainedValue() as? String
            }
            var id: UInt64 = 0
            guard port != 0, IORegistryEntryGetRegistryEntryID(port, &id) == KERN_SUCCESS, id != 0,
                  str("Transport")?.lowercased() == "spi", str("Product")?.lowercased().contains("trackpad") == true else { return nil }
            return d
        }
        guard matches.count == 1 else { change("no-unique-built-in-trackpad"); return }
        let d = matches[0]
        guard api.running(d) == 0 else { change("device-busy"); return }
        let selectedService = api.service(d)
        func dimension(_ key: String) -> NSNumber? {
            IORegistryEntryCreateCFProperty(selectedService, key as CFString, nil, 0)?.takeRetainedValue() as? NSNumber
        }
        let recognition = FourFingerSwipe(width: dimension("Sensor Surface Width"), height: dimension("Sensor Surface Height"))
        devices = array
        lock.lock(); active = d; generation &+= 1; reported = false; fault = false; swipe = recognition; lock.unlock()
        api.register(d, contactCallback)
        guard api.start(d, 0) == 0 else { disable(); change("observer-start-failed"); return }
        change("awaiting-contacts")
#else
        change("unsupported-architecture")
#endif
    }

    func disable() {
        lock.lock(); let d = active; active = nil; generation &+= 1; lock.unlock()
        if let d, let api {
            if api.running(d) != 0 { _ = api.stop(d) }
            api.unregister(d, contactCallback)
            if api.running(d) != 0 { failedStop = devices }
        }
        devices = nil; change(failedStop == nil ? "idle" : "observer-stop-failed")
    }

    private func change(_ value: String) {
        if value != status { status = value; onStatus() }
    }

    fileprivate func frame(_ device: Device?, _ buffer: UnsafeRawPointer?, _ count: Int, _ time: Double, _ frame: Int) {
        lock.lock(); defer { lock.unlock() }
        guard device != nil, device == active, !fault else { return }
        let epoch = generation
        // Never retain framework-owned records after this callback.
        func report(_ value: String, _ action: String? = nil) {
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == epoch else { return }
                if value == "unsupported-contact-layout" { self.disable() }
                self.change(value)
                if let action { self.onSwipe(action) }
            }
        }
        guard let sample = TouchFrame(buffer, count, time, frame) else {
            fault = true; report("unsupported-contact-layout"); return
        }
        if !reported && !sample.contacts.isEmpty { reported = true; report("contact-frames") }
        if let action = swipe.update(sample.contacts, ending: sample.ending, at: time) { report("four-finger-recognized", action) }
    }
}

struct TouchFrame {
    let contacts: [Int32: CGPoint], ending: [Int32: CGPoint]

    init?(_ buffer: UnsafeRawPointer?, _ count: Int, _ time: Double, _ frame: Int) {
        guard (0...16).contains(count), count == 0 || buffer != nil,
              time.isFinite, time >= 0, let expected = UInt32(exactly: frame) else { return nil }
        var contacts = [Int32: CGPoint](), ending = [Int32: CGPoint](), seen = Set<Int32>()
        for i in 0..<count {
            let r = buffer!.advanced(by: i * 96)
            let number = r.loadUnaligned(as: UInt32.self), timestamp = r.loadUnaligned(fromByteOffset: 8, as: Double.self)
            let id = r.loadUnaligned(fromByteOffset: 16, as: Int32.self), state = r.loadUnaligned(fromByteOffset: 20, as: Int32.self)
            let x = r.loadUnaligned(fromByteOffset: 32, as: Float.self), y = r.loadUnaligned(fromByteOffset: 36, as: Float.self)
            guard number == expected, abs(timestamp - time) <= 0.1, id >= 0, (0...7).contains(state),
                  seen.insert(id).inserted, (-0.25...1.25).contains(x), (-0.25...1.25).contains(y)
            else { return nil }
            let point = CGPoint(x: Double(x), y: Double(y))
            if state == 3 || state == 4 { contacts[id] = point }
            else if state == 5 { ending[id] = point }
        }
        self.contacts = contacts; self.ending = ending
    }
}

private let contactCallback: ContactCallback = { d, p, count, time, frame in
    TouchStream.shared.frame(d, p, count, time, frame); return 0
}
