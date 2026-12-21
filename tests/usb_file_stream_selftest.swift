import Foundation
import CryptoKit
import IOKit

private final class WKTestFilePipes: WKFileBulkPipes {
    struct Request {
        let buffer: NSMutableData, done: (IOReturn, Int) -> Void
    }
    var inputs: [Request] = [], outputs: [Request] = [], closes = 0
    func enqueue(input: Bool, buffer: NSMutableData, completion: @escaping (IOReturn, Int) -> Void) throws {
        let request = Request(buffer: buffer, done: completion)
        if input { inputs.append(request) } else { outputs.append(request) }
    }
    func close() { closes += 1 }
    func deliver(_ index: Int, _ bytes: [UInt8]) {
        let request = inputs[index]
        precondition(bytes.count <= request.buffer.length)
        if !bytes.isEmpty { bytes.withUnsafeBytes { request.buffer.mutableBytes.copyMemory(from: $0.baseAddress!, byteCount: $0.count) } }
        request.done(kIOReturnSuccess, bytes.count)
    }
}

// The other endpoint of the memory-only USB bus. Delayed OUT completion
// exercises admission of a new paste while bytes of an old paste are in flight.
private final class WKTestFileHost: WKStreamIO {
    let port: UInt8 = 0, pipes: WKTestFilePipes
    var outputOffset = 0
    init(_ pipes: WKTestFilePipes) { self.pipes = pipes }
    func close() {}
    func read(maximum: Int) throws -> Data {
        guard let output = pipes.outputs.first else { return Data() }
        let n = min(maximum, output.buffer.length - outputOffset)
        let data = Data(bytes: output.buffer.bytes.advanced(by: outputOffset), count: n)
        outputOffset += n
        if outputOffset == output.buffer.length {
            pipes.outputs.removeFirst(); outputOffset = 0
            output.done(kIOReturnSuccess, output.buffer.length)
        }
        return data
    }
    func write(_ data: Data) throws -> Int {
        guard let input = pipes.inputs.first else { return 0 }
        let n = min(data.count, input.buffer.length)
        data.withUnsafeBytes { input.buffer.mutableBytes.copyMemory(from: $0.baseAddress!, byteCount: n) }
        pipes.inputs.removeFirst(); input.done(kIOReturnSuccess, n)
        return n
    }
}

enum WKUSBFileSelfTest {
    private static func identity() {
        func accepts(_ vendor: Int = 0x05ac, product: Int = 0x0265, revision: Int = 0x026e,
                     manufacturer: String = "WiredKVM Prototype", name: String = "WiredKVM CH32 Target",
                     serial: String = "CH32V407-DoNotShip", interface: Int = 7,
                     cls: Int = 0xff, subclass: Int = 0x57, proto: Int = 2) -> Bool {
            WKUSBDiscovery.acceptsVendorFile(vendor: vendor, product: product, revision: revision,
                manufacturer: manufacturer, name: name, serial: serial, interface: interface,
                usbClass: cls, subclass: subclass, proto: proto)
        }
        precondition(accepts())
        for wrong in [accepts(0x1a86), accepts(product: 0x4070), accepts(revision: 0x026d),
                      accepts(manufacturer: "Apple Inc."), accepts(name: "Magic Trackpad"), accepts(serial: "other"),
                      accepts(interface: 4), accepts(cls: 1), accepts(subclass: 0), accepts(proto: 1)] {
            precondition(!wrong)
        }
        let bulk = WKUSBDiscovery.Port(path: "wiredkvm-if7://1", serial: "CH32V407-DoNotShip",
                                      product: 0x0265, interface: 7, registryID: 1, rate: .high)
        let cdc = WKUSBDiscovery.Port(path: "/dev/cu.legacy", serial: bulk.serial, product: 0x4071, interface: 3)
        precondition(WKUSBDiscovery.unique(role: "target", files: true, inventory: [bulk]) == bulk.path)
        precondition(WKUSBDiscovery.unique(role: "target", files: true, inventory: [cdc]) == cdc.path)
        precondition(WKUSBDiscovery.unique(role: "target", files: true, inventory: [bulk, cdc]) == nil)
        precondition(WKUSBDiscovery.unique(role: "host", files: true, inventory: [bulk]) == nil)
        for address: UInt8 in [0x05, 0x85] {
            for (size, rate, expected) in [(512, WKUSBDiscovery.Rate.high, true), (64, .full, true),
                                           (64, .high, false), (512, .full, false), (512, .unknown, false)] {
                precondition(WKUSBFileStream.acceptsEndpoint(address: address, expected: address, attributes: 2,
                             packetSize: UInt16(size), rate: rate) == expected)
            }
            for (actual, kind) in [(address ^ 0x80, UInt8(2)), (0x86, 2), (address, 1)] {
                precondition(!WKUSBFileStream.acceptsEndpoint(address: actual, expected: address, attributes: kind,
                                                             packetSize: 512, rate: .high))
            }
        }
    }

    private static func cancelAndTransfer() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("wk-usb-file-test-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: directory) }
        let pipes = WKTestFilePipes()
        let host = WKStreamEngine(io: WKTestFileHost(pipes), directory: directory, inlineDisk: true)
        let target = WKStreamEngine(io: WKUSBFileStream(pipes: pipes), directory: directory, inlineDisk: true)
        defer { host.stop(); target.stop() }
        host.onControl = { [weak target] in target?.control($0) }; target.onControl = { [weak host] in host?.control($0) }
        host.setEpoch(13); target.setEpoch(13)
        var received: [String:String] = [:]
        host.onFile = { received[$0] = $1.sha256 }; target.onFile = host.onFile
        func source(_ nonce: String, _ count: Int, _ byte: UInt8) throws -> (WKStreamSource, String) {
            let url = directory.appendingPathComponent(nonce + ".bin"), data = Data(repeating: byte, count: count)
            try data.write(to: url)
            return try (WKStreamSource(url: url, nonce: nonce), SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined())
        }
        let (old, _) = try source("1", 150123, 7)
        let (toHost, toHostHash) = try source("2", 91237, 22)
        let (toTarget, toTargetHash) = try source("3", 110057, 33)
        try target.add(old, now: 0); try host.expect(old.offer, now: 0)
        host.step(now: 0)
        for i in 1...12 where pipes.outputs.isEmpty { target.step(now: Double(i) / 1000) }
        precondition(pipes.outputs.count == 1)
        host.cancel(old.offer.id)
        try target.add(toHost, now: 0.02); try host.expect(toHost.offer, now: 0.02)
        try host.add(toTarget, now: 0.02); try target.expect(toTarget.offer, now: 0.02)
        for tick in 20..<4000 {
            let now = Double(tick) / 1000
            host.step(now: now); target.step(now: now)
            if received.count == 2 && host.activeCount == 0 && target.activeCount == 0 { break }
        }
        precondition(received == [toHost.offer.id: toHostHash, toTarget.offer.id: toTargetHash])
        precondition(host.activeCount == 0 && target.activeCount == 0 && !host.stopped && !target.stopped)
    }

    static func run() throws {
        identity()
        let pipes = WKTestFilePipes(), io = WKUSBFileStream(pipes: pipes)
        var wakes = 0
        io.setWakeHandler { wakes += 1 }
        precondition(try! io.read(maximum: 128).isEmpty)
        precondition(try! io.read(maximum: 128).isEmpty)
        precondition(pipes.inputs.count == WKUSBFileStream.readDepth && pipes.inputs.allSatisfy { $0.buffer.length == 512 })
        pipes.deliver(1, [4,5]); precondition(wakes == 0)
        pipes.deliver(0, [1,2,3]); precondition(wakes == 1)
        precondition(try! io.read(maximum: 2) == Data([1,2]))
        precondition(try! io.read(maximum: 8) == Data([3,4,5]))
        pipes.deliver(2, []); pipes.deliver(3, [6])
        precondition(try! io.read(maximum: 8) == Data([6]))

        let bytes = Data((0..<(WKUSBFileStream.writeLimit+11)).map { UInt8(truncatingIfNeeded: $0) })
        let n = try io.write(bytes, offset: 5)
        precondition(n == WKUSBFileStream.writeLimit && pipes.outputs.count == 1)
        precondition((pipes.outputs[0].buffer as Data) == bytes.subdata(in: 5..<(5+n)))
        precondition(try! io.write(bytes, offset: 5+n) == 0)
        pipes.outputs[0].done(kIOReturnSuccess, n)
        precondition(try! io.write(bytes, offset: 5+n) == 6)
        precondition((pipes.outputs[1].buffer as Data) == bytes.suffix(6))
        // Never replay an ambiguous prefix following a short OUT completion.
        pipes.outputs[1].done(kIOReturnSuccess, 3)
        precondition((try? io.write(bytes)) == nil && (try? io.read(maximum: 1)) == nil)
        let beforeClose = wakes
        io.close(); io.close(); pipes.deliver(4, [1])
        precondition(pipes.closes == 1 && wakes == beforeClose)

        let next = WKTestFilePipes(), newIO = WKUSBFileStream(pipes: next)
        precondition(try! newIO.write(Data([42])) == 1)
        _ = try newIO.read(maximum: 512)
        next.inputs[0].done(kIOReturnNoDevice, 0)
        precondition((try? newIO.read(maximum: 1)) == nil && (try? newIO.write(bytes)) == nil)
        newIO.close(); next.outputs[0].done(kIOReturnAborted, 0)
        precondition(next.closes == 1)
        try cancelAndTransfer()
        print("USB_FILE_STREAM_PASS identity endpoints CDC reordering backpressure completion unplug close reconnect in-flight-cancellation bidirectional-SHA256")
    }
}
#if WK_USB_FILE_SELFTEST
@main private enum WKUSBFileTestMain {
    static func main() throws { try WKUSBFileSelfTest.run() }
}
#endif
