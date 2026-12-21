import AVFoundation
import AppKit
import CoreAudio
import CoreGraphics
import notify

enum MicrophoneAction: Equatable { case stop, wait, start, keep }
struct MicrophonePolicy {
    static func action(
        enabled: Bool, authorized: Bool, asleep: Bool, locked: Bool,
        requested: Bool, epoch: UInt32, active: UInt32?
    ) -> MicrophoneAction {
        guard enabled, authorized, !asleep, requested, epoch != 0 else {
            return active == nil ? .wait : .stop
        }
        if active == epoch { return .keep }
        if active != nil { return .stop }
        return locked ? .wait : .start
    }
}

private func sessionLocked() -> Bool {
    guard let state = CGSessionCopyCurrentDictionary() as? [String: Any],
        state[kCGSessionOnConsoleKey as String] as? Bool == true,
        state[kCGSessionLoginDoneKey as String] as? Bool == true
    else { return true }
    return (state["CGSSessionScreenIsLocked"] as? Bool) == true
}
private func property(_ id: AudioObjectID, _ selector: AudioObjectPropertySelector) -> UInt32 {
    var address = AudioObjectPropertyAddress(
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    var value: UInt32 = 0, size: UInt32 = 4
    return AudioObjectGetPropertyData(id, &address, 0, nil, &size, &value) == noErr ? value : 0
}

private func inputTransport(_ id: AudioDeviceID) -> UInt32 {
    guard id != 0, property(id, kAudioDevicePropertyDeviceIsAlive) != 0 else { return 0 }
    let owner = pid_t(bitPattern: property(id, kAudioDevicePropertyHogMode))
    if owner > 0 && owner != getpid() { return 0 }
    var address = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyStreams,
        mScope: kAudioDevicePropertyScopeInput, mElement: kAudioObjectPropertyElementMain)
    var size: UInt32 = 0
    guard AudioObjectGetPropertyDataSize(id, &address, 0, nil, &size) == noErr, size >= 4 else { return 0 }
    return property(id, kAudioDevicePropertyTransportType)
}

private func builtInInput() -> AudioDeviceID {
    let system = AudioObjectID(kAudioObjectSystemObject)
    var address = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDevices,
        mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    var size: UInt32 = 0
    guard AudioObjectGetPropertyDataSize(system, &address, 0, nil, &size) == noErr,
          size > 0, size % 4 == 0 else { return 0 }
    var ids = [AudioDeviceID](repeating: 0, count: Int(size / 4))
    guard AudioObjectGetPropertyData(system, &address, 0, nil, &size, &ids) == noErr else { return 0 }
    return ids.first { inputTransport($0) == kAudioDeviceTransportTypeBuiltIn } ?? 0
}

private func defaultInput() -> AudioDeviceID {
    property(AudioObjectID(kAudioObjectSystemObject), kAudioHardwarePropertyDefaultInputDevice)
}

struct MicrophoneRoute {
    var lastWorking: AudioDeviceID = 0
    private var failed: AudioDeviceID = 0
    private var retryAt = 0.0

    mutating func failed(_ id: AudioDeviceID, at now: Double) {
        failed = id
        retryAt = now + 30
        if lastWorking == id { lastWorking = 0 }
    }

    func select(preferred: AudioDeviceID, now: Double, transport: (AudioDeviceID) -> UInt32,
                builtIn: () -> AudioDeviceID) -> AudioDeviceID {
        for id in [preferred, lastWorking] where id != 0 && (id != failed || now >= retryAt) {
            switch transport(id) {
            case kAudioDeviceTransportTypeBuiltIn, kAudioDeviceTransportTypeUSB,
                 kAudioDeviceTransportTypeBluetooth, kAudioDeviceTransportTypeBluetoothLE,
                 kAudioDeviceTransportTypeThunderbolt, kAudioDeviceTransportTypePCI,
                 kAudioDeviceTransportTypeFireWire, kAudioDeviceTransportTypeContinuityCaptureWired,
                 kAudioDeviceTransportTypeContinuityCaptureWireless:
                return id
            default: continue
            }
        }
        // No unrelated external input is opened just because it happens to be connected.
        return builtIn()
    }

    func selected(at now: Double, preferred: AudioDeviceID = defaultInput()) -> AudioDeviceID {
        select(preferred: preferred, now: now, transport: inputTransport, builtIn: builtInInput)
    }
}

private func nominalRate(_ device: AudioDeviceID) -> Double? {
    var address = AudioObjectPropertyAddress(
        mSelector: kAudioDevicePropertyNominalSampleRate,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain)
    var value = 0.0
    var size = UInt32(MemoryLayout<Double>.size)
    guard AudioObjectGetPropertyData(device, &address, 0, nil, &size, &value) == noErr,
        value.isFinite, value > 0
    else { return nil }
    return value
}
private final class MicrophoneCapture {
    private var handle: OpaquePointer?
    let fifo: OpaquePointer
    let device: AudioDeviceID
    let rate: Double
    init?(_ selected: AudioDeviceID) {
        guard selected != 0, let inputRate = nominalRate(selected), let h = wk_mic_capture_prepare(selected),
            let f = wk_mic_capture_fifo(h)
        else { return nil }
        device = selected
        rate = inputRate
        handle = h
        fifo = f
    }
    func start() -> Bool { wk_mic_capture_start(handle) }
    func stop() {
        if let h = handle {
            wk_mic_capture_stop(h)
            handle = nil
        }
    }
    deinit { stop() }
}

final class MicrophoneSession {
    // Bounded IOKit calls, resampling and USB discovery are isolated from the
    // render callback, main run loop, HID and file I/O.
    private let worker = DispatchQueue(label: "com.wiredkvm.microphone.usb", qos: .userInitiated)
    private var timer: DispatchSourceTimer?
    private var allowed = false, sleeping = false, lockNotification = false
    private var usb: OpaquePointer?, current: UInt32?, capture: MicrophoneCapture?
    private var board = wk_mic_device_state(), nextDiscovery = 0.0, lastStatus = -1.0
    private var lastDesktop = -1.0, locked = true, nextCapture = 0.0, lastInputCheck = 0.0
    private var queued = 0.0, estimatedAt = 0.0, sequence: UInt32 = 0
    private var lastReadAt = 0.0
    private var route = MicrophoneRoute()
    private var lastAccepted: UInt32 = 0, lastProgress = 0.0
    private var nextPulse = 0.0
    private var pulse: Int32 = -1
    private var block = [Int16](repeating: 0, count: Int(wk_mic_usb_max_samples())), used = 0
    private var lastLabel = ""
    private var startedAt = 0.0, publishedAt = 0.0, initialAccepted: UInt32 = 0
    private var initialDrops: UInt32 = 0, warmUnderruns: UInt32?
    private var lastStats = "", lowWater = UInt32.max, highWater: UInt32 = 0
    let stats: (String) -> Void
    let changed: (String) -> Void
    init(changed: @escaping (String) -> Void, stats: @escaping (String) -> Void) {
        self.changed = changed
        self.stats = stats
        let name = "user.uid.\(getuid()).com.wiredkvm.microphone.pulse.\(getpid())"
        if notify_register_check(name, &pulse) != 0 { pulse = -1 }
    }
    private func publishStats(_ now: Double, final: Bool = false) {
        guard capture != nil, startedAt > 0, let epoch = current, board.epoch == epoch else { return }
        let sent = board.accepted &- initialAccepted
        if warmUnderruns == nil && sent >= board.target { warmUnderruns = board.underruns }
        if warmUnderruns != nil {
            lowWater = min(lowWater, board.queued)
            highWater = max(highWater, board.queued)
        }
        guard final || now - publishedAt >= 1 else { return }
        publishedAt = now
        let under = warmUnderruns.map { String(board.underruns &- $0) } ?? "预热中"
        let drop = capture.map { wk_mic_audio_dropped($0.fifo) } ?? 0
        let text =
            "会话 \(epoch) · \(Int(now-startedAt)) 秒 · 已收 \(sent) 帧 · 预热后欠载 \(under) 帧 · 丢弃 \(board.overruns &- initialDrops)/\(drop) 帧（板/Book）· 水位 \(lowWater == .max ? 0:lowWater)–\(highWater) 帧"
        if text != lastStats {
            lastStats = text
            DispatchQueue.main.async { [stats] in stats(text) }
        }
    }
    private func label(_ s: String) {
        guard s != lastLabel else { return }
        lastLabel = s
        DispatchQueue.main.async { [changed] in changed(s) }
    }
    func start(enabled: Bool) {
        worker.async {
            self.allowed = enabled
            self.clockTimer(interval: enabled ? 50 : 500)
            self.tick()
        }
    }
    private func clockTimer(interval: Int) {
        timer?.cancel()
        let source = DispatchSource.makeTimerSource(queue: worker)
        source.setEventHandler { [weak self] in self?.tick() }
        source.schedule(
            deadline: .now() + .milliseconds(interval), repeating: .milliseconds(interval),
            leeway: .milliseconds(interval <= 4 ? 1 : 10))
        source.resume()
        timer = source
    }
    func share(_ enabled: Bool) {
        worker.async {
            self.allowed = enabled
            self.nextCapture = 0
            self.nextDiscovery = 0
            if !enabled { self.disconnect() }
            self.clockTimer(interval: enabled ? 50 : 500)
            self.tick()
        }
    }
    func sleep(_ value: Bool) {
        worker.async {
            self.sleeping = value
            if value { self.disconnect() } else { self.lockNotification = false }
            self.locked = true
            self.lastDesktop = -1
            self.nextDiscovery = 0
            self.tick()
        }
    }
    func lock(_ value: Bool) {
        worker.async {
            self.lockNotification = value
            self.lastDesktop = -1
            self.tick()
        }
    }
    func close() {
        worker.sync {
            timer?.cancel()
            timer = nil
            disconnect()
        }
    }
    private func stop(clear: Bool = true) {
        let epoch = current
        publishStats(ProcessInfo.processInfo.systemUptime, final: true)
        current = nil
        startedAt = 0
        capture?.stop()
        capture = nil
        used = 0
        queued = 0
        lastReadAt = 0
        lastStatus = -1
        if clear, let port = usb, let epoch { _ = wk_mic_usb_clear(port, epoch) }
        if timer != nil { clockTimer(interval: allowed ? 50 : 500) }
    }
    private func disconnect() {
        stop()
        if let p = usb {
            wk_mic_usb_close(p)
            usb = nil
        }
        nextDiscovery = ProcessInfo.processInfo.systemUptime + 0.5
    }
    private func tick() {
        let now = ProcessInfo.processInfo.systemUptime
        // A pulse requires both the USB worker and the menu's main queue to run.
        if pulse >= 0 && now >= nextPulse {
            nextPulse = now + 1
            DispatchQueue.main.async { [pulse] in _ = notify_set_state(pulse, UInt64(now * 1000)) }
        }
        guard allowed else {
            label("共享已关闭")
            return
        }
        guard !sleeping else {
            label("电脑休眠")
            return
        }
        // Authorization is checked before opening the engine; requesting it
        // is exclusively a user-initiated action in the menu app.
        guard AVCaptureDevice.authorizationStatus(for: .audio) == .authorized else {
            if current != nil { stop() }
            label("未获麦克风权限")
            return
        }
        if now - lastDesktop >= 0.10 || lastDesktop < 0 {
            locked = sessionLocked() || lockNotification
            lastDesktop = now
        }
        if usb == nil {
            guard now >= nextDiscovery else { return }
            nextDiscovery = now + 1
            guard let p = wk_mic_usb_open() else {
                label("等待支持麦克风的开发板")
                return
            }
            usb = p
            lastStatus = -1
        }
        guard let port = usb else { return }
        if lastStatus < 0 || now - lastStatus >= (current == nil ? 0.045 : 0.012) {
            guard wk_mic_usb_status(port, &board) else {
                disconnect()
                label("等待开发板重新连接")
                return
            }
            // A previously crashed sender may have left firmware enabled. Clear
            // its samples and sequence before claiming the new epoch.
            if current == nil && board.enabled {
                guard wk_mic_usb_clear(port, board.epoch) else {
                    disconnect()
                    return
                }
                lastStatus = -1
                return
            }
            lastStatus = now
            queued = Double(board.queued)
            estimatedAt = now
            if capture != nil { publishStats(now) }
        }
        if board.tone {
            if current != nil { stop() }
            label("开发板正在自测")
            return
        }
        let action = MicrophonePolicy.action(
            enabled: allowed, authorized: true, asleep: sleeping, locked: locked,
            requested: board.streaming, epoch: board.epoch, active: current)
        switch action {
        case .wait:
            label(board.streaming && locked ? "等待解锁后开始" : "等待 mini 使用麦克风")
            return
        case .stop:
            stop()
            return
        case .start:
            guard now >= nextCapture else { return }
            // Check immediately before admission too, including when this app
            // starts in an already locked login session.
            guard !lockNotification && !sessionLocked() else {
                label("等待解锁后开始")
                return
            }
            let requestedEpoch = board.epoch
            let selected = route.selected(at: now)
            guard let device = MicrophoneCapture(selected) else {
                if selected != 0 { route.failed(selected, at: now) }
                nextCapture = now + 1
                label("等待可用的系统输入设备")
                return
            }
            // AUHAL preparation, particularly for Bluetooth devices, may take
            // longer than a USB epoch. Verify the same request before capture.
            lastStatus = -1
            guard wk_mic_usb_status(port, &board) else {
                disconnect()
                return
            }
            guard board.streaming, !board.tone, !board.enabled, board.epoch == requestedEpoch,
                route.selected(at: ProcessInfo.processInfo.systemUptime) == selected,
                !sessionLocked(), AVCaptureDevice.authorizationStatus(for: .audio) == .authorized
            else { return }
            guard wk_mic_usb_begin(port, requestedEpoch) else {
                disconnect()
                return
            }
            current = requestedEpoch
            sequence = 0
            used = 0
            capture = device
            guard !sessionLocked() else { stop(); return }
            guard device.start() else {
                route.failed(selected, at: ProcessInfo.processInfo.systemUptime)
                stop()
                nextCapture = ProcessInfo.processInfo.systemUptime + 1
                return
            }
            guard !sessionLocked() else { stop(); return }
            startedAt = ProcessInfo.processInfo.systemUptime
            publishedAt = 0
            initialAccepted = board.accepted
            lastAccepted = board.accepted
            lastProgress = startedAt
            initialDrops = board.overruns
            warmUnderruns = nil
            lowWater = .max
            highWater = 0
            lastStatus = -1
            lastReadAt = startedAt
            lastInputCheck = startedAt
            clockTimer(interval: 2)
            sharingLabel(device: selected, preferred: defaultInput())
            return
        case .keep: break
        }
        guard let c = capture, let epoch = current else {
            stop()
            return
        }
        if !board.enabled {
            stop()
            return
        }
        if now - lastInputCheck >= 0.15 {
            lastInputCheck = now
            let preferred = defaultInput()
            if route.selected(at: now, preferred: preferred) != c.device || nominalRate(c.device) != c.rate {
                stop()
                label("系统输入已切换")
                return
            }
            sharingLabel(device: c.device, preferred: preferred)
        }
        if board.accepted != lastAccepted {
            lastAccepted = board.accepted
            lastProgress = now
            route.lastWorking = c.device
        } else if now - lastProgress > 1.5 {
            disconnect()
            label("开发板未收音，重新连接")
            return
        }
        let stalled = now - lastReadAt > 0.6
        if wk_mic_audio_dropped(c.fifo) != 0 || stalled {
            if stalled { route.failed(c.device, at: now) }
            stop()
            label("重新同步音频")
            return
        }
        let frames = block.count
        queued = max(0, queued - (now - estimatedAt) * 48000)
        estimatedAt = now
        for _ in 0..<4 {
            if queued + Double(frames) > Double(min(board.capacity, board.target + UInt32(frames))) { break }
            let n = block.withUnsafeMutableBufferPointer { b in
                wk_mic_audio_render(
                    c.fifo, b.baseAddress!.advanced(by: used), UInt32(frames - used),
                    UInt32(queued), board.target)
            }
            if n > 0 {
                lastReadAt = now
                used += Int(n)
            }
            if used != frames { break }
            let ok = block.withUnsafeBufferPointer {
                wk_mic_usb_write(port, epoch, sequence, $0.baseAddress, UInt32(frames))
            }
            if !ok {
                disconnect()
                label("音频通道等待重连")
                return
            }
            sequence &+= 1
            used = 0
            queued += Double(frames)
        }
    }

    private func sharingLabel(device: AudioDeviceID, preferred: AudioDeviceID) {
        if device == preferred { label("正在向 mini 共享"); return }
        label(inputTransport(device) == kAudioDeviceTransportTypeBuiltIn
            ? "正在向 mini 共享（已切回内置麦克风）" : "正在向 mini 共享（沿用实体麦克风）")
    }
}
