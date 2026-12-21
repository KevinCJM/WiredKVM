import Foundation
import CoreAudio

@main enum MicrophonePolicyTests {
    static func main() {
        func action(
            _ active: UInt32? = nil, enabled: Bool = true, authorized: Bool = true,
            asleep: Bool = false, locked: Bool = false, requested: Bool = true,
            epoch: UInt32 = 42
        ) -> MicrophoneAction {
            MicrophonePolicy.action(
                enabled: enabled, authorized: authorized, asleep: asleep, locked: locked,
                requested: requested, epoch: epoch, active: active)
        }
        precondition(action(enabled: false) == .wait)
        precondition(action(authorized: false) == .wait)
        precondition(action(locked: true) == .wait)
        precondition(action(requested: false) == .wait)
        precondition(action(epoch: 0) == .wait)
        precondition(action() == .start)
        precondition(action(42) == .keep)
        precondition(action(42, locked: true) == .keep)
        precondition(action(41, locked: true) == .stop)
        precondition(action(42, enabled: false) == .stop)
        precondition(action(42, authorized: false) == .stop)
        precondition(action(42, asleep: true) == .stop)
        precondition(action(42, requested: false) == .stop)
        precondition(action(42, epoch: 0) == .stop)

        var route = MicrophoneRoute()
        let devices: [UInt32: UInt32] = [1: kAudioDeviceTransportTypeBuiltIn,
            2: kAudioDeviceTransportTypeBluetooth, 3: kAudioDeviceTransportTypeVirtual,
            4: kAudioDeviceTransportTypeAggregate, 5: kAudioDeviceTransportTypeUSB]
        func selected(_ preferred: UInt32, at now: Double = 10, builtin: UInt32 = 1) -> UInt32 {
            route.select(preferred: preferred, now: now, transport: { devices[$0] ?? 0 }, builtIn: { builtin })
        }
        precondition(selected(3) == 1 && selected(4) == 1)
        precondition(selected(0, builtin: 0) == 0 && selected(3, builtin: 0) == 0)
        precondition(selected(2) == 2)
        route.lastWorking = 2
        precondition(selected(3) == 2 && selected(0) == 2)
        precondition(selected(5) == 5 && selected(1) == 1)
        route.failed(2, at: 10)
        precondition(selected(2, at: 11) == 1)
        precondition(selected(2, at: 41) == 2)
        route.lastWorking = 99
        precondition(selected(3) == 1)
        print("MIC_ROUTE_POLICY_OK")
    }
}
