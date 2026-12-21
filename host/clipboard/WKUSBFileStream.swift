import Foundation
import IOKit
import IOUSBHost

// IOUSBHost delivers completions on a separate serial queue. Submit and close
// operate only on the verified IF7. HID, MSC and Audio keep their own drivers.
protocol WKFileBulkPipes: AnyObject {
    func enqueue(input: Bool, buffer: NSMutableData, completion: @escaping (IOReturn, Int) -> Void) throws
    func close()
}

private final class WKTargetFilePipes: WKFileBulkPipes {
    private let interface: IOUSBHostInterface
    private let input: IOUSBHostPipe, output: IOUSBHostPipe

    init(port: WKUSBDiscovery.Port) throws {
        guard let id = port.registryID else { throw WKStreamError.invalid }
        let service = IOServiceGetMatchingService(kIOMainPortDefault, IORegistryEntryIDMatching(id))
        guard service != 0 else { throw WKStreamError.disconnected }
        defer { IOObjectRelease(service) }
        guard WKUSBDiscovery.vendorFilePort(service) == port else { throw WKStreamError.invalid }
        let interface = try IOUSBHostInterface(__ioService: service, options: [],
            queue: DispatchQueue(label: "WiredKVM.target.file-completion", qos: .userInitiated), interestHandler: nil)
        do {
            let d = interface.interfaceDescriptor.pointee
            guard d.bInterfaceNumber == 7, d.bAlternateSetting == 0, d.bNumEndpoints == 2,
                  d.bInterfaceClass == 0xff, d.bInterfaceSubClass == 0x57, d.bInterfaceProtocol == 2 else {
                throw WKStreamError.invalid
            }
            let input = try interface.copyPipe(withAddress: 0x85)
            let output = try interface.copyPipe(withAddress: 0x05)
            for (pipe, address) in [(input, UInt8(0x85)), (output, UInt8(0x05))] {
                let e = pipe.descriptors.pointee.descriptor
                guard WKUSBFileStream.acceptsEndpoint(address: e.bEndpointAddress, expected: address,
                       attributes: e.bmAttributes, packetSize: UInt16(littleEndian: e.wMaxPacketSize), rate: port.rate)
                else { throw WKStreamError.invalid }
            }
            self.interface = interface; self.input = input; self.output = output
        } catch { interface.destroy(); throw error }
    }

    func enqueue(input reading: Bool, buffer: NSMutableData, completion: @escaping (IOReturn, Int) -> Void) throws {
        // An idle IN stays pending. An OUT of unknown disposition must never
        // be replayed; a failed completion retires the whole stream session.
        try (reading ? input : output).enqueueIORequest(with: buffer, completionTimeout: reading ? 0 : 1) { status, n in
            withExtendedLifetime(buffer) { completion(status, n) }
        }
    }

    func close() {
        // Destruction may wait inside the framework. Keep that off the stream
        // scheduler, which has already detached this instance and its callbacks.
        DispatchQueue.global(qos: .utility).async { [self] in
            try? input.__abort(with: .asynchronous)
            try? output.__abort(with: .asynchronous)
            interface.destroy()
        }
    }
}

final class WKUSBFileStream: WKStreamIO {
    static func connect(path: String, role: String) throws -> WKStreamIO {
        let inventory = WKUSBDiscovery.ports()
        guard WKUSBDiscovery.unique(role: role, files: true, inventory: inventory) == path,
              let port = inventory.first(where: { $0.path == path }) else { throw WKStreamError.disconnected }
        if port.registryID != nil {
            guard role == "target" else { throw WKStreamError.invalid }
            return try WKUSBFileStream(pipes: WKTargetFilePipes(port: port))
        }
        return try WKCDCStreamIO(path: path, role: role)
    }

    static func acceptsEndpoint(address: UInt8, expected: UInt8, attributes: UInt8,
                                packetSize: UInt16, rate: WKUSBDiscovery.Rate) -> Bool {
        address == expected && attributes == 2 &&
            ((rate == .full && packetSize == 64) || (rate == .high && packetSize == 512))
    }

    // A grant/ACK can be a single full 512-byte cell with no terminating ZLP.
    // A larger IN request could wait forever. Queue several cell-sized reads
    // in submission order so a delayed completion cannot reorder stream bytes.
    static let readDepth = 8, cellSize = 512, writeLimit = 8192
    private final class Read {
        let buffer = NSMutableData(length: cellSize)!
        var length: Int?, consumed = 0
    }
    let port: UInt8 = 1
    private let pipes: WKFileBulkPipes
    private let lock = NSLock()
    private var reads: [Read] = []
    private var writing = false, closed = false
    private var failure: Error?
    private var wake: (() -> Void)?

    init(pipes: WKFileBulkPipes) { self.pipes = pipes }
    deinit { close() }

    func setWakeHandler(_ wake: @escaping () -> Void) {
        lock.lock(); defer { lock.unlock() }
        if !closed { self.wake = wake }
    }
    private func check() throws {
        if closed { throw WKStreamError.disconnected }
        if let failure { throw failure }
    }
    // Called under lock. Pipe completions always arrive asynchronously.
    private func fillReads() throws {
        while reads.count < Self.readDepth {
            let read = Read()
            try pipes.enqueue(input: true, buffer: read.buffer) { [weak self, read] status, count in
                guard let self else { return }
                self.lock.lock()
                guard !self.closed else { self.lock.unlock(); return }
                if status != kIOReturnSuccess || !(0...Self.cellSize).contains(count) {
                    self.failure = WKStreamError.disconnected
                } else { read.length = count }
                let notify = self.failure != nil || self.reads.first === read ? self.wake : nil
                self.lock.unlock(); notify?()
            }
            reads.append(read)
        }
    }
    func read(maximum: Int) throws -> Data {
        lock.lock(); defer { lock.unlock() }
        try check()
        guard maximum >= 0 else { throw WKStreamError.invalid }
        var result = Data()
        while result.count < maximum, let read = reads.first, let length = read.length {
            let take = min(length - read.consumed, maximum - result.count)
            if take > 0 {
                result.append(read.buffer.bytes.advanced(by: read.consumed).assumingMemoryBound(to: UInt8.self), count: take)
                read.consumed += take
            }
            if read.consumed == length { reads.removeFirst() }
        }
        try fillReads()
        return result
    }
    func write(_ data: Data) throws -> Int { try write(data, offset: 0) }
    func write(_ data: Data, offset: Int) throws -> Int {
        lock.lock(); defer { lock.unlock() }
        try check()
        guard (0...data.count).contains(offset) else { throw WKStreamError.invalid }
        guard !writing, offset < data.count else { return 0 }
        let length = min(Self.writeLimit, data.count - offset)
        let buffer = data.withUnsafeBytes { NSMutableData(bytes: $0.baseAddress!.advanced(by: offset), length: length) }
        try pipes.enqueue(input: false, buffer: buffer) { [weak self] status, count in
            guard let self else { return }
            self.lock.lock()
            guard !self.closed else { self.lock.unlock(); return }
            self.writing = false
            if status != kIOReturnSuccess || count != length { self.failure = WKStreamError.disconnected }
            let notify = self.wake
            self.lock.unlock(); notify?()
        }
        writing = true
        return length
    }
    func close() {
        lock.lock()
        guard !closed else { lock.unlock(); return }
        closed = true; wake = nil; reads.removeAll()
        lock.unlock()
        pipes.close()
    }
}
