// Observes registry entry IDs in the caller's logged-in GUI session. A match
// establishes that a service remained registered, not that it received input.
import CoreGraphics
import Darwin
import Foundation
import IOKit
import Security

enum Console: String { case unlocked, locked, other, unknown }

struct Seat: Equatable {
    let state: Console
    var identity: String? = nil
    var detail = ""

    static func read() -> Seat {
        if let session = CGSessionCopyCurrentDictionary() as? [String: Any] {
            return decode(session, uid: getuid(), audit: callerGraphicalSession)
        }
        let root = IORegistryEntryFromPath(kIOMainPortDefault, "IOService:/")
        guard root != 0 else { return Seat(state: .unknown, detail: "quartz-session-unavailable,io-root-unavailable") }
        defer { IOObjectRelease(root) }
        let value = IORegistryEntryCreateCFProperty(root, "IOConsoleUsers" as CFString, kCFAllocatorDefault, 0)?.takeRetainedValue()
        return consoleSeat(value as? [[String: Any]], uid: getuid())
    }

    static func callerGraphicalSession() -> (String?, String) {
        var id: SecuritySessionId = 0, attributes = SessionAttributeBits()
        let status = SessionGetInfo(SecuritySessionId.max, &id, &attributes)
        guard status == errSecSuccess else { return (nil, "security-session-error-\(status)") }
        guard id != 0, attributes.rawValue & 0x10 != 0 else { return (nil, "no-graphic-security-session") }
        return ("audit/\(id)", "graphic-security-session")
    }

    static func consoleSeat(_ rows: [[String: Any]]?, uid: uid_t) -> Seat {
        guard let rows else { return Seat(state: .unknown, detail: "quartz-session-unavailable,console-property-unavailable") }
        let activeKey = kCGSessionOnConsoleKey as String
        guard rows.allSatisfy({ $0[activeKey] is Bool }) else { return Seat(state: .unknown, detail: "console-users,missing-on-console") }
        let active = rows.filter { $0[activeKey] as? Bool == true }
        guard active.count == 1 else { return Seat(state: .unknown, detail: active.isEmpty ? "console-users,no-active-seat" : "console-users,ambiguous-active-seat") }
        // A caller without a Quartz dictionary may run outside the desktop's
        // security session. Only the selected console record can identify it.
        var seat = decode(active[0], uid: uid, audit: { (nil, "console-identity-absent") })
        seat.detail = "console-users," + seat.detail
        return seat
    }

    static func decode(_ session: [String: Any]?, uid: uid_t, audit: () -> (String?, String)) -> Seat {
        guard let session else { return Seat(state: .unknown, detail: "quartz-session-unavailable") }
        let user = session[kCGSessionUserIDKey as String] as? NSNumber
        let onConsole = session[kCGSessionOnConsoleKey as String] as? Bool
        let loggedIn = session[kCGSessionLoginDoneKey as String] as? Bool
        guard let user, let onConsole, let loggedIn else {
            let missing = [user == nil ? "uid" : nil, onConsole == nil ? "on-console" : nil, loggedIn == nil ? "login-done" : nil]
            return Seat(state: .unknown, detail: "missing-or-invalid-" + missing.compactMap { $0 }.joined(separator: ","))
        }
        if uid == 0 || user.uint32Value != uid { return Seat(state: .other, detail: "not-own-user-session") }
        if !onConsole { return Seat(state: .other, detail: "off-console") }
        if !loggedIn { return Seat(state: .other, detail: "login-incomplete") }
        let identity: String
        let source: String
        if let id = session["kCGSSessionIDKey"] as? NSNumber { identity = "session/\(id.uint32Value)"; source = "quartz-id" }
        else if let id = session["kCGSSessionAuditIDKey"] as? NSNumber { identity = "audit/\(id.uint32Value)"; source = "record-audit-id" }
        else if let set = session[kCGSessionConsoleSetKey as String] as? NSNumber { identity = "console/\(set.uint32Value)"; source = "console-set" }
        else {
            let (fallback, reason) = audit()
            guard let fallback else { return Seat(state: .unknown, detail: "missing-seat-id,\(reason)") }
            identity = fallback; source = reason
        }
        // WindowServer normally omits this entry on an unlocked desktop.
        let lock = session["CGSSessionScreenIsLocked"]
        if lock != nil && !(lock is Bool) { return Seat(state: .unknown, detail: "invalid-lock-flag") }
        return Seat(state: (lock as? Bool == true) ? .locked : .unlocked, identity: identity,
                    detail: source + (lock == nil ? ",lock-flag-absent" : ",lock-flag-present"))
    }
}

struct RegistrySample {
    let ids: Set<UInt64>?
    let detail: String
}

func keyboardIDs() -> RegistrySample {
    // v8.9.0 DriverKit Info.plist, VirtualHIDKeyboardProperties. The pointing
    // device has its own IOUserClass. A client may choose its own VID/PID.
    let matching: [String: Any] = [
        kIOProviderClassKey: "AppleUserHIDDevice",
        kIOPropertyMatchKey: ["IOUserClass": "org_pqrs_Karabiner_DriverKit_VirtualHIDKeyboard"],
    ]
    var iterator: io_iterator_t = 0
    let status = IOServiceGetMatchingServices(kIOMainPortDefault, matching as CFDictionary, &iterator)
    return readIDs(status: status, iterator: iterator)
}

func readIDs(status: kern_return_t, iterator: io_iterator_t) -> RegistrySample {
    guard status == KERN_SUCCESS else { return RegistrySample(ids: nil, detail: String(format: "matching-error-0x%08x", status)) }
    // IOKitLib.h explicitly defines a successful null iterator as no matches.
    guard iterator != 0 else { return RegistrySample(ids: [], detail: "no-match-null-iterator") }
    defer { IOObjectRelease(iterator) }
    var ids = Set<UInt64>()
    while true {
        let service = IOIteratorNext(iterator)
        if service == 0 { break }
        var id: UInt64 = 0
        let result = IORegistryEntryGetRegistryEntryID(service, &id)
        IOObjectRelease(service)
        guard result == KERN_SUCCESS else { return RegistrySample(ids: nil, detail: String(format: "entry-id-error-0x%08x", result)) }
        ids.insert(id)
    }
    guard IOIteratorIsValid(iterator) != 0 else { return RegistrySample(ids: nil, detail: "iterator-invalidated") }
    return RegistrySample(ids: ids, detail: "enumerated")
}

func idList(_ ids: Set<UInt64>) -> String {
    ids.isEmpty ? "none" : ids.sorted().map { String($0, radix: 16) }.joined(separator: ",")
}

enum Outcome: String {
    case observed, noMatch = "no-match", removed, switched = "seat-switch"
    case unknownSeat = "session-unobserved", startLocked = "baseline-unobserved"
    case noLock = "lock-unobserved", shortLock = "insufficient-locked-samples"
    case registryError = "registry-unobserved", samplingGap = "sampling-gap"
}

struct Observation {
    var identity: String?
    var surviving = Set<UInt64>()
    var lockedSamples = 0
    var sawLock = false

    mutating func sample(_ seat: Seat, _ ids: Set<UInt64>?) -> Outcome? {
        if seat.state == .other { return .switched }
        guard let current = seat.identity, seat.state != .unknown else { return .unknownSeat }
        if let identity, current != identity { return .switched }
        guard let ids else { return .registryError }
        if identity == nil {
            guard seat.state == .unlocked else { return .startLocked }
            guard !ids.isEmpty else { return .noMatch }
            identity = current
            surviving = ids
        }
        // A re-enumerated device has a new registry ID, even when every other
        // identity property is the same. Never admit later arrivals as proof.
        surviving.formIntersection(ids)
        guard !surviving.isEmpty else { return .removed }
        if seat.state == .locked {
            sawLock = true
            lockedSamples += 1
        } else { lockedSamples = 0 }
        return lockedSamples >= 3 ? .observed : nil
    }

    var timeout: Outcome { sawLock ? .shortLock : .noLock }
}

func selfTest() {
    let nullMatch = readIDs(status: KERN_SUCCESS, iterator: 0)
    precondition(nullMatch.ids == [] && nullMatch.detail == "no-match-null-iterator")
    let failed = readIDs(status: KERN_FAILURE, iterator: 0)
    precondition(failed.ids == nil && failed.detail == "matching-error-0x00000005")
    var session: [String: Any] = [kCGSessionUserIDKey as String: 501, kCGSessionOnConsoleKey as String: true,
                                  kCGSessionLoginDoneKey as String: true, "CGSSessionScreenIsLocked": true]
    let audit = { (Optional("audit/1"), "graphic-security-session") }
    precondition(Seat.decode(session, uid: 501, audit: audit) == Seat(state: .locked, identity: "audit/1", detail: "graphic-security-session,lock-flag-present"))
    precondition(Seat.decode(session, uid: 501, audit: { (nil, "no-graphic-security-session") }).state == .unknown)
    var console = session
    console["kCGSSessionIDKey"] = 20
    precondition(Seat.consoleSeat([console], uid: 501).state == .locked)
    precondition(Seat.consoleSeat([console], uid: 502).state == .other && Seat.consoleSeat([console], uid: 0).state == .other)
    precondition(Seat.consoleSeat([console, console], uid: 501).state == .unknown)
    precondition(Seat.consoleSeat([], uid: 501).state == .unknown && Seat.consoleSeat(nil, uid: 501).state == .unknown)
    console.removeValue(forKey: "CGSSessionScreenIsLocked")
    console[kCGSessionOnConsoleKey as String] = false
    precondition(Seat.consoleSeat([console], uid: 501).state == .unknown)
    console[kCGSessionOnConsoleKey as String] = true
    precondition(Seat.consoleSeat([console], uid: 501).state == .unlocked)
    console[kCGSessionLoginDoneKey as String] = false
    precondition(Seat.consoleSeat([console], uid: 501).state == .other)
    session.removeValue(forKey: "CGSSessionScreenIsLocked")
    precondition(Seat.decode(session, uid: 501, audit: audit).state == .unlocked)
    session[kCGSessionLoginDoneKey as String] = false
    precondition(Seat.decode(session, uid: 501, audit: audit).state == .other)
    session.removeValue(forKey: kCGSessionOnConsoleKey as String)
    precondition(Seat.decode(session, uid: 501, audit: audit).detail == "missing-or-invalid-on-console")
    precondition(Seat.decode(nil, uid: 501, audit: audit).detail == "quartz-session-unavailable")
    let desktop = Seat(state: .unlocked, identity: "session/1"), lock = Seat(state: .locked, identity: "session/1")
    var run = Observation()
    precondition(run.sample(desktop, [7, 8]) == nil && run.timeout == .noLock)
    precondition(run.sample(lock, [7, 9]) == nil && run.timeout == .shortLock)
    precondition(run.sample(desktop, [7]) == nil && run.lockedSamples == 0)
    precondition(run.sample(lock, [7, 10]) == nil && run.sample(lock, [7]) == nil)
    precondition(run.sample(lock, [7]) == .observed && run.surviving == [7])
    run = Observation()
    precondition(run.sample(desktop, [7]) == nil && run.sample(lock, [17]) == .removed)
    run = Observation()
    precondition(run.sample(desktop, [7]) == nil && run.sample(desktop, []) == .removed)
    run = Observation()
    precondition(run.sample(desktop, []) == .noMatch && run.sample(lock, [7]) == .startLocked)
    precondition(run.sample(Seat(state: .other), [7]) == .switched)
    precondition(run.sample(Seat(state: .unknown), [7]) == .unknownSeat && run.sample(desktop, nil) == .registryError)
    precondition(run.sample(desktop, [7]) == nil && run.sample(Seat(state: .locked, identity: "session/2"), [7]) == .switched)
    print("self-test=passed")
}

func watch(seconds: Int) -> Outcome {
    var run = Observation()
    let clock = ContinuousClock(), deadline = clock.now + .seconds(seconds)
    var previousTime = clock.now
    while clock.now < deadline {
        let now = clock.now
        if now - previousTime > .seconds(2) { return .samplingGap }
        previousTime = now
        let seat = Seat.read(), registry = keyboardIDs(), previousIDs = run.surviving
        let result = run.sample(seat, registry.ids)
        if !previousIDs.isEmpty, let ids = registry.ids {
            let removed = previousIDs.subtracting(ids)
            if !removed.isEmpty { print("removed-ids=\(idList(removed))") }
        }
        if let result {
            if result == .observed { print("stable-ids=\(idList(run.surviving)) locked-samples=\(run.lockedSamples)") }
            else { print("seat=\(seat.state.rawValue) seat-detail=\(seat.detail) registry=\(registry.detail)") }
            return result
        }
        if previousIDs.isEmpty { print("baseline-ids=\(idList(run.surviving))"); fflush(stdout) }
        Thread.sleep(forTimeInterval: 0.5)
    }
    return run.timeout
}

let args = Array(CommandLine.arguments.dropFirst())
if args == ["--self-test"] {
    selfTest()
} else if args == ["--snapshot"] {
    let seat = Seat.read(), registry = keyboardIDs()
    let detail = "seat=\(seat.state.rawValue) seat-detail=\(seat.detail) registry=\(registry.detail)"
    guard let ids = registry.ids else { print("\(detail) keyboard=unobserved"); exit(2) }
    print("\(detail) keyboard=\(ids.isEmpty ? "no-match" : "matched") ids=\(idList(ids))")
    if ids.isEmpty || seat.state == .other || seat.state == .unknown { exit(2) }
} else if args.first == "--watch", args.count == 1 || args.count == 2,
          let seconds = Int(args.count == 2 ? args[1] : "60"), (2...600).contains(seconds) {
    let result = watch(seconds: seconds)
    print("result=\(result.rawValue)")
    if result != .observed { exit(2) }
} else {
    FileHandle.standardError.write(Data("usage: lock-keyboard-check --snapshot | --watch [seconds: 2...600] | --self-test\n".utf8))
    exit(64)
}
