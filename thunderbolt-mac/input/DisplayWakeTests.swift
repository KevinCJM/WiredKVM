import Foundation
import IOKit.pwr_mgt

func runDisplayWakeTests() {
    let wake = DisplayWake()
    var time: TimeInterval = 0
    var previousIDs = [IOPMAssertionID](), released = [IOPMAssertionID]()
    var timers = [DispatchWorkItem]()
    var succeed = true
    wake.now = { time }
    wake.declare = { id in
        previousIDs.append(id)
        id = IOPMAssertionID(previousIDs.count)
        return succeed ? kIOReturnSuccess : kIOReturnError
    }
    wake.release = { released.append($0) }
    wake.expire = { timers.append($0) }

    wake.request(authenticated: false)
    precondition(previousIDs.isEmpty)
    wake.request(authenticated: true)
    for _ in 0..<100 { wake.request(authenticated: true) }
    precondition(previousIDs == [0] && timers.count == 1)
    // Even if the run loop delayed the expiry, reuse the previous assertion.
    time += 2
    wake.request(authenticated: true)
    precondition(previousIDs == [0, 1] && timers[0].isCancelled && released.isEmpty)
    timers[1].perform()
    wake.stop()
    precondition(released == [2])

    succeed = false
    wake.request(authenticated: true)
    wake.request(authenticated: true)
    precondition(released == [2] && timers.count == 2)
    time += 0.5; succeed = true
    wake.request(authenticated: true)
    precondition(previousIDs == [0, 1, 0, 0])
    wake.stop(); wake.stop()
    precondition(timers[2].isCancelled && released == [2, 4])
}
