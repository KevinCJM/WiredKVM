import CoreGraphics
import Foundation
import IOKit.pwr_mgt

// Used on the mini's main run loop. A deliberate input from the paired Book
// can light the adjacent physical display without posting a keyboard event.
final class DisplayWake {
    private var assertion = IOPMAssertionID(kIOPMNullAssertionID)
    private var expiry: DispatchWorkItem?
    private var nextWake = -Double.infinity

    var now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    var declare: (inout IOPMAssertionID) -> IOReturn = { id in
        IOPMAssertionDeclareUserActivity("Thunderbolt KVM mini display" as CFString, kIOPMUserActiveLocal, &id)
    }
    var release: (IOPMAssertionID) -> Void = { _ = IOPMAssertionRelease($0) }
    var expire: (DispatchWorkItem) -> Void = {
        DispatchQueue.main.asyncAfter(deadline: .now() + 3, execute: $0)
    }

    static func screensSleeping() -> Bool? {
        var count: UInt32 = 0
        guard CGGetOnlineDisplayList(0, nil, &count) == .success, count > 0 else { return nil }
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
        guard CGGetOnlineDisplayList(count, &ids, &count) == .success, count > 0 else { return nil }
        return ids.prefix(Int(count)).allSatisfy { CGDisplayIsAsleep($0) != 0 }
    }

    // Call only for an explicit edge entry or actual user input. Connection
    // establishment, health checks and clipboard traffic must not wake a display.
    func request(authenticated: Bool) {
        guard authenticated else { return }
        let time = now()
        guard time >= nextWake else { return }

        // powerd can return a different ID on renewal. Keep the latest
        // successful ID for subsequent calls and release only the ID we own.
        var updated = assertion
        guard declare(&updated) == kIOReturnSuccess, updated != kIOPMNullAssertionID else {
            nextWake = time + 0.5
            return
        }
        nextWake = time + 2
        assertion = updated
        expiry?.cancel()
        let end = DispatchWorkItem { [weak self] in self?.releaseAssertion() }
        expiry = end
        expire(end)
    }

    private func releaseAssertion() {
        expiry = nil
        if assertion != kIOPMNullAssertionID {
            release(assertion)
            assertion = IOPMAssertionID(kIOPMNullAssertionID)
        }
    }

    func stop() {
        expiry?.cancel()
        releaseAssertion()
        nextWake = -Double.infinity
    }

    deinit { stop() }
}
