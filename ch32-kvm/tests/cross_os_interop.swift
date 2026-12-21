// In-process interoperability. Named pasteboard, fixture directories and memory
// queues only. Never starts the menu app, HID capture or a USB device.
import AppKit
import Foundation

private struct Failure: Error, CustomStringConvertible {
  let description: String
  init(_ s: String) { description = s }
}
private final class MemoryPipe: WKStreamIO {
  let port: UInt8
  private let lock = NSLock()
  private var rx = Data(), tx = Data()
  init(_ p: UInt8) { port = p }
  func close() {}
  func read(maximum: Int) throws -> Data {
    lock.lock()
    defer { lock.unlock() }
    let n = min(maximum, rx.count)
    let data = Data(rx.prefix(n))
    rx.removeFirst(n)
    return data
  }
  func write(_ data: Data) throws -> Int {
    lock.lock()
    defer { lock.unlock() }
    tx.append(data)
    return data.count
  }
  func receive(_ cells: [Data]) {
    lock.lock()
    defer { lock.unlock() }
    for cell in cells { rx.append(cell) }
  }
  func drain() -> [Data] {
    lock.lock()
    defer { lock.unlock() }
    var out = [Data]()
    while tx.count >= 512 {
      out.append(Data(tx.prefix(512)))
      tx.removeFirst(512)
    }
    return out
  }
}
private final class Clock { var value = 100.0 }
private typealias Object = [String: Any]
private typealias Items = [[String: String]]
private final class Pair {
  let root: URL, board: NSPasteboard, clipboard: WKClipboard, portal: WKPipelineMockPortal
  let transport = WKPipelineMemoryTransport(), time = Clock(), pipe: MemoryPipe,
    stream: WKStreamFiles, swift: WKCompanion, rust: UnsafeMutableRawPointer
  let swiftHost: Bool
  var events = [String](), logs = [String](), rev = 0, compatible = false, bulkCount = 0,
    sequence = 0, focus = 0, token = 0
  init(_ host: Bool) throws {
    swiftHost = host
    root = FileManager.default.temporaryDirectory.appendingPathComponent(
      "wk-mixed-" + UUID().uuidString)
    try FileManager.default.createDirectory(
      at: root, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
    board = NSPasteboard.withUniqueName()
    board.clearContents()
    guard board.setString("private fixture", forType: .string) else {
      throw Failure("private named pasteboard unavailable")
    }
    clipboard = WKClipboard(board: board, receiveRoot: root.appendingPathComponent("received"))
    portal = WKPipelineMockPortal(root: root.appendingPathComponent("portal"))
    pipe = MemoryPipe(host ? 0 : 1)
    stream = WKStreamFiles(connect: { [pipe] in pipe })
    swift = WKCompanion(
      role: host ? "host" : "target", clipboard: clipboard, transport: transport, portal: portal,
      stream: stream, clock: { [time] in time.value })
    rust = wk_interop_new(!host)!
    swift.reply = { [weak self] in self?.events.append($0) }
    swift.log = { [weak self] in self?.logs.append($0) }
    swift.usbLinkRateProvider = { .high }
    swift.startPortal()
    stream.start()
    transport.onConnection(true)
    try until("build-16 handshake") {
      self.swift.link.ready && self.compatible && self.stream.isReady
    }
    try drive(90)
  }
  deinit {
    stream.stop()
    wk_interop_close(rust)
    board.releaseGlobally()
    try? FileManager.default.removeItem(at: root)
  }
  @discardableResult func send(_ object: Object) throws -> Object {
    let msg = String(decoding: try JSONSerialization.data(withJSONObject: object), as: UTF8.self)
    guard let r = wk_interop_step(rust, msg) else { throw Failure("empty Rust reply") }
    defer { wk_interop_free(r) }
    guard
      let response = try JSONSerialization.jsonObject(with: Data(String(cString: r).utf8))
        as? Object, response["error"] == nil
    else { throw Failure("Rust fixture error: " + String(cString: r)) }
    events.append(contentsOf: response["events"] as! [String])
    compatible = response["compatible"] as! Bool
    rev = response["rev"] as! Int
    let cells = (response["bulk"] as! [String]).map { Data(base64Encoded: $0)! }
    bulkCount += cells.count
    pipe.receive(cells)
    for control in response["controls"] as! [String] {
      transport.onReport(Data(base64Encoded: control)!)
    }
    return response
  }
  var dropFromSwift = false
  func drive(_ n: Int) throws {
    for _ in 0..<n {
      _ = RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.001))
      time.value += 0.005
      swift.tick(time.value)
      let controls = transport.reports.map { $0.base64EncodedString() }
      transport.reports.removeAll()
      let cells = pipe.drain()
      bulkCount += cells.count
      try send([
        "tick": Int(time.value * 1000), "controls": dropFromSwift ? [] : controls,
        "bulk": cells.map { $0.base64EncodedString() },
      ])
    }
  }
  func until(_ what: String, _ ok: () -> Bool) throws {
    for _ in 0..<2400 {
      if ok() { return }
      try drive(1)
    }
    throw Failure(
      "\(what) failed. SwiftHost=\(swiftHost) compatible=\(compatible) events=\(events.suffix(8)) logs=\(logs.suffix(15))"
    )
  }
  func command(_ cmd: String) throws {
    if swiftHost { swift.command(cmd) } else { try send(["command": cmd]) }
  }
  func context(_ side: Int) throws {
    sequence += 1
    focus += 1
    try command("CONTEXT \(sequence) \(side) \(focus)")
  }
  func setSwift(_ items: Items) throws {
    let objects = items.map { dict -> NSPasteboardItem in
      let item = NSPasteboardItem()
      for (k, v) in dict {
        switch k {
        case "text":
          item.setString(String(decoding: Data(base64Encoded: v)!, as: UTF8.self), forType: .string)
        case "file-url": item.setString(URL(fileURLWithPath: v).absoluteString, forType: .fileURL)
        case "png": item.setData(Data(base64Encoded: v)!, forType: .png)
        default:
          item.setData(
            Data(base64Encoded: v)!, forType: .init(k == "html" ? "public.html" : "public.rtf"))
        }
      }
      return item
    }
    board.clearContents()
    if !board.writeObjects(objects) { throw Failure("fixture write failed") }
  }
  func checkSwift(_ items: Items) throws -> Bool {
    guard let output = board.pasteboardItems, output.count == items.count else { return false }
    for (item, want) in zip(output, items) {
      for (k, v) in want {
        switch k {
        case "file-url":
          guard let s = item.string(forType: .fileURL), let to = URL(string: s) else {
            return false
          }
          if !(try sameFile(URL(fileURLWithPath: v), to)) { return false }
        case "text":
          if item.string(forType: .string)
            != String(decoding: Data(base64Encoded: v)!, as: UTF8.self)
          {
            return false
          }
        default:
          let type: NSPasteboard.PasteboardType = k == "html" ? .html : (k == "rtf" ? .rtf : .png)
          if item.data(forType: type) != Data(base64Encoded: v) { return false }
        }
      }
    }
    return true
  }
  func sameFile(_ a: URL, _ b: URL) throws -> Bool {
    let fm = FileManager.default
    var ad: ObjCBool = false
    var bd: ObjCBool = false
    guard fm.fileExists(atPath: a.path, isDirectory: &ad),
      fm.fileExists(atPath: b.path, isDirectory: &bd), ad.boolValue == bd.boolValue,
      a.lastPathComponent == b.lastPathComponent
    else { return false }
    if !ad.boolValue { return try Data(contentsOf: a) == Data(contentsOf: b) }
    let aa = try fm.contentsOfDirectory(atPath: a.path).sorted()
    let bb = try fm.contentsOfDirectory(atPath: b.path).sorted()
    guard aa == bb else { return false }
    return try aa.allSatisfy {
      try sameFile(a.appendingPathComponent($0), b.appendingPathComponent($0))
    }
  }
  func paste(fromSwift: Bool, items: Items, name: String, expectBulk: Bool) throws {
    let source = (fromSwift == swiftHost) ? 0 : 1
    let dest = 1 - source
    try context(source)
    try drive(60)
    sequence += 1
    let route = events.last { $0.hasPrefix("WKCLIP_ROUTE ") }?.dropFirst("WKCLIP_ROUTE ".count)
      .split(separator: ",")
    let base = route.map { String($0[source == 0 ? 3 : 4]) } ?? "0"
    try command("SELECT \(sequence) \(source) copy \(base) \(focus)")
    if fromSwift { try setSwift(items) } else { try send(["set": ["items": items]]) }
    try drive(80)
    try context(dest)
    try drive(10)
    token += 1
    let start = bulkCount
    let revision = dest == 0 ? (swiftHost ? board.changeCount : rev) : 0
    let guarded = swiftHost && dest == 1
    let window = events.last { $0.hasPrefix("WKCLIP_WINDOW ") }?.split(separator: " ").last
    let intent = guarded ? "WINPASTE" : "PASTE"
    let suffix = guarded ? " " + String(window ?? "0") : ""
    try command("\(intent) \(token) \(dest) \(sequence) \(revision) \(focus)\(suffix)")
    if name == "switch-before-prepare" {
      let oldRevision = rev, oldReplays = try send([:])["replays"] as! Int
      // The target changes focus after the keydown but before the USB prepare arrives.
      try send(["window": 19])
      try until("stale focus refused") {
        self.events.contains { $0 == "WKCLIP_RESULT \(self.token) blocked" || $0 == "WKCLIP_RESULT \(self.token) cancelled" }
      }
      try command("REPLAY \(token)"); try drive(40)
      let replays = try send([:])["replays"] as! Int
      guard rev == oldRevision, replays == oldReplays else { throw Failure("stale focus wrote or replayed") }
      print("PASS swift=host source=swift fixture=switch-before-prepare")
      return
    }
    try until(name + " ready") {
      self.events.contains { $0.hasPrefix("WKCLIP_RESULT \(self.token) ready ") }
    }
    if guarded {
      let before = try send([:])["replays"] as! Int
      if name == "unicode" {
        try until("control idle before contention") { !self.swift.link.transmitting }
        let request = try WKMessage(kind: "metadata-refresh", nonce: "999999").encoded()
        guard swift.link.send(request) != nil, swift.link.transmitting else { throw Failure("control contention setup") }
      }
      try command("REPLAY \(token)")
      if name == "rich-png" {
        // Focus changes between the Mac approval and receipt at the target.
        try send(["window": 18])
      }
      try drive(75); try command("REPLAY \(token)"); try drive(50)
      let after = try send([:])["replays"] as! Int
      guard after == before + (name == "rich-png" ? 0 : 1) else { throw Failure("target replay count " + name) }
    }
    if fromSwift {
      let actual = try send(["inspect": true])["items"] as! Items
      guard actual.count == items.count else { throw Failure(name + " item count") }
      for (got, want) in zip(actual, items) {
        for (k, v) in want {
          if k == "file-url" {
            guard let path = got[k],
              try sameFile(URL(fileURLWithPath: v), URL(fileURLWithPath: path))
            else { throw Failure(name + " tree mismatch") }
          } else if got[k] != v {
            throw Failure(name + " " + k + " mismatch")
          }
        }
      }
    } else {
      if items.contains(where: { $0["file-url"] != nil }) {
        try until(name + " completed tree") { !self.portal.streamFulfilled.isEmpty }
        try portal.materializeTrees()
      }
      guard try checkSwift(items) else { throw Failure(name + " Mac pasteboard mismatch") }
    }
    if expectBulk && bulkCount <= start { throw Failure(name + " did not use WKS5") }
    print(
      "PASS swift=\(swiftHost ? "host":"target") source=\(fromSwift ? "swift":"rust") fixture=\(name) bulk_cells=\(bulkCount-start)"
    )
  }
  func suite() throws {
    let coding: (String) -> String = { Data($0.utf8).base64EncodedString() }
    let fm = FileManager.default
    dropFromSwift = true; try drive(720); dropFromSwift = false
    try until("simplex interruption recovered") { self.swift.link.ready && self.compatible && self.stream.isReady }
    try drive(90)
    if swiftHost {
      try paste(fromSwift: true, items: [["text": coding("stale focus")]], name: "switch-before-prepare", expectBulk: false)
    }
    for fromSwift in [true, false] {
      let marker = fromSwift ? "Mac" : "Win"
      try paste(
        fromSwift: fromSwift, items: [["text": coding("\(marker) 中文🙂\nsecond")]], name: "unicode",
        expectBulk: false)
      let bitmap = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: 2, pixelsHigh: 2, bitsPerSample: 8, samplesPerPixel: 4,
        hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 8,
        bitsPerPixel: 32)!
      for i in 0..<16 { bitmap.bitmapData![i] = UInt8((i + 1) * 13) }
      let png = bitmap.representation(using: .png, properties: [:])!.base64EncodedString()
      try paste(
        fromSwift: fromSwift,
        items: [
          ["text": coding(marker + " image"), "html": coding("<b>" + marker + "</b>"), "png": png]
        ], name: "rich-png", expectBulk: true)
      let dir = root.appendingPathComponent(marker + "-文件夹")
      let empty = dir.appendingPathComponent("emptydir")
      let file = root.appendingPathComponent(marker + "-note.txt")
      try fm.createDirectory(at: empty, withIntermediateDirectories: true)
      try Data().write(to: dir.appendingPathComponent("zero"))
      try Data(repeating: 0x2a, count: 8 * 1024 * 1024 + 13).write(to: dir.appendingPathComponent("payload"))
      try Data(marker.utf8).write(to: file)
      try paste(
        fromSwift: fromSwift, items: [["file-url": dir.path], ["file-url": file.path]],
        name: "mixed-roots", expectBulk: true)
    }
  }
}
@main private struct CrossInterop {
  static func main() {
    do { for role in [true, false] { try Pair(role).suite() } } catch {
      fputs("INTEROP_FAILURE \(error)\n", stderr)
      exit(1)
    }
  }
}
