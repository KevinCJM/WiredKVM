import CryptoKit
import Darwin
import Foundation

enum TestError: Error { case failed(String) }
func expect(_ ok: Bool, _ label: String) throws { if !ok { throw TestError.failed(label) } }
final class Cancelled: @unchecked Sendable {
  private let lock = NSLock()
  private var ids = [String]()
  func add(_ id: String) {
    lock.lock()
    ids.append(id)
    lock.unlock()
  }
  func has(_ id: String) -> Bool {
    lock.lock()
    defer { lock.unlock() }
    return ids.contains(id)
  }
}
final class Client {
  private var fd: Int32
  init(
    _ server: PortalHTTP, _ method: String, _ target: String, _ headers: String = "",
    host: String? = nil
  ) throws {
    fd = socket(AF_INET, SOCK_STREAM, 0)
    guard fd >= 0 else { throw PortalError.system(errno) }
    var a = sockaddr_in()
    a.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
    a.sin_family = sa_family_t(AF_INET)
    a.sin_addr.s_addr = inet_addr("127.0.0.1")
    a.sin_port = server.port.bigEndian
    var timeout = timeval(tv_sec: 3, tv_usec: 0)
    _ = setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout<timeval>.size))
    let ok = withUnsafePointer(to: &a) {
      $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
        connect(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
      }
    }
    guard ok == 0 else { throw PortalError.system(errno) }
    let request =
      "\(method) \(target) HTTP/1.1\r\nHost: \(host ?? "127.0.0.1:\(server.port)")\r\n\(headers)\r\n"
    try expect(
      request.withCString { Darwin.send(fd, $0, request.utf8.count, 0) } == request.utf8.count,
      "send request")
  }
  deinit { closeNow() }
  func closeNow() {
    if fd >= 0 {
      _ = Darwin.close(fd)
      fd = -1
    }
  }
  func header() throws -> String {
    var d = Data()
    while !d.suffix(4).elementsEqual([13, 10, 13, 10]) {
      var b: UInt8 = 0
      guard recv(fd, &b, 1, 0) == 1 && d.count < 16384 else {
        throw TestError.failed("incomplete header")
      }
      d.append(b)
    }
    return String(decoding: d, as: UTF8.self)
  }
  func body(_ n: Int) throws -> Data {
    var data = Data()
    while data.count < n {
      var b = [UInt8](repeating: 0, count: n - data.count)
      let m = recv(fd, &b, b.count, 0)
      guard m > 0 else { throw TestError.failed("short body") }
      data.append(contentsOf: b.prefix(m))
    }
    return data
  }
  func readable(_ millis: Int32) -> Bool {
    var p = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
    return poll(&p, 1, millis) > 0
  }
  func reset() -> Bool {
    var b: UInt8 = 0
    return recv(fd, &b, 1, 0) < 0 && errno == ECONNRESET
  }
}
func run() throws {
  let spool = FileManager.default.temporaryDirectory.appendingPathComponent(
    "portal-test-" + UUID().uuidString)
  guard mkdir(spool.path, 0o700) == 0 else { throw PortalError.system(errno) }
  defer { try? FileManager.default.removeItem(at: spool) }
  let stage = "in-0000000000000123-4545"
  let rel = "0/test & document.txt"
  let directory = spool.appendingPathComponent(stage).appendingPathComponent("0")
  try FileManager.default.createDirectory(
    at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
  let file = directory.appendingPathComponent("test & document.txt")
  let bytes = Data("0123456789".utf8)
  try bytes.write(to: file)
  let cancellations = Cancelled()
  let store = try PortalStore(spool, retryGrace: 0.35, cancel: { cancellations.add($0) })
  let server = PortalHTTP(store: store, proxyCheck: { _ in true })
  try server.start()
  defer {
    store.stop()
    server.stop()
  }
  func offer(_ id: String) throws {
    try store.offer(
      id: id, stage: stage,
      files: [OfferedFile(relative: rel, size: bytes.count, mtime: 1_700_000_000)])
  }
  func target(_ id: String) -> String { "/\(server.capability)/\(id)/0/test%20%26%20document.txt" }
  try offer("a")
  let meta = try Client(server, "HEAD", target("a")).header()
  try expect(
    meta.contains("200 OK") && meta.contains("Content-Length: 10"), "metadata immediately visible")
  let prop = try Client(server, "PROPFIND", "/\(server.capability)/a/0/", "Depth: 1\r\n")
  let ph = try prop.header()
  let n = Int(ph.components(separatedBy: "Content-Length: ")[1].components(separatedBy: "\r\n")[0])!
  let xml = String(decoding: try prop.body(n), as: UTF8.self)
  try expect(
    xml.contains("test &amp; document.txt") && xml.contains("test%20%26%20document.txt"),
    "Finder URL escaped and listed")
  try expect(
    try Client(server, "GET", "/wrong/a/0/test").header().contains("404"), "capability required")
  try expect(
    try Client(server, "GET", target("a"), host: "example.invalid").header().contains("400"),
    "host restricted")
  try expect(try Client(server, "PUT", target("a")).header().contains("405"), "read only")
  let get = try Client(server, "GET", target("a"))
  try expect(!get.readable(80), "no data before verified prefix")
  try store.verified(id: "a", relative: rel, bytes: 4)
  try expect(try get.header().contains("200 OK"), "early GET starts")
  try expect(try get.body(4) == bytes.prefix(4), "early GET prefix")
  try expect(!get.readable(80), "unverified suffix held")
  try store.verified(id: "a", relative: rel, bytes: 10)
  try expect(try get.body(5) == bytes.subdata(in: 4..<9), "progress before complete")
  try expect(!get.readable(100), "last byte gated")
  let range = try Client(server, "GET", target("a"), "Range: bytes=1-3\r\n")
  try expect(try range.header().contains("Content-Range: bytes 1-3/10"), "range")
  try expect(try range.body(3) == bytes.subdata(in: 1..<4), "range body")
  try store.complete("a")
  try expect(try get.body(1) == bytes.suffix(1), "whole-transaction commit releases tail")
  try offer("b")
  try store.verified(id: "b", relative: rel, bytes: 2)
  let abandoned = try Client(server, "GET", target("b"))
  _ = try abandoned.header()
  _ = try abandoned.body(2)
  abandoned.closeNow()
  let retry = try Client(server, "GET", target("b"), "Range: bytes=1-9\r\n")
  _ = try retry.header()
  _ = try retry.body(1)
  Thread.sleep(forTimeInterval: 0.55)
  try expect(!cancellations.has("b"), "Range retry preserved")
  retry.closeNow()
  let deadline = Date().addingTimeInterval(3)
  while !cancellations.has("b") && Date() < deadline { Thread.sleep(forTimeInterval: 0.02) }
  try expect(cancellations.has("b"), "abandoned reader cancels transfer")
  try offer("c")
  try store.verified(id: "c", relative: rel, bytes: 10)
  let broken = try Client(server, "GET", target("c"))
  _ = try broken.header()
  _ = try broken.body(9)
  let f = try FileHandle(forWritingTo: file)
  try f.truncate(atOffset: 2)
  try f.close()
  try store.complete("c")
  try expect(broken.reset(), "short read resets announced body")
  // The production Rust receiver compares its whole-file digest and sends fail
  // instead of complete on mismatch. Exercise that same failure at the server.
  try bytes.write(to: file)
  try offer("d")
  try store.verified(id: "d", relative: rel, bytes: 10)
  let bad = try Client(server, "GET", target("d"))
  _ = try bad.header()
  _ = try bad.body(9)
  let real = SHA256.hash(data: bytes)
  let expected = SHA256.hash(data: Data("other".utf8))
  try expect(real != expected, "fixture digest mismatch")
  if real != expected { store.fail("d") } else { try store.complete("d") }
  try expect(bad.reset(), "whole checksum rejection aborts body")
  try expect(
    try Client(server, "GET", target("d")).header().contains("404"),
    "failed bytes cannot be retried")
  try offer("e")
  try store.verified(id: "e", relative: rel, bytes: 1)
  do {
    try store.complete("e")
    throw TestError.failed("transaction committed too early")
  } catch PortalError.invalid {}
  do {
    try store.offer(
      id: "f", stage: "../escape", files: [OfferedFile(relative: rel, size: 1, mtime: nil)])
    throw TestError.failed("stage traversal")
  } catch PortalError.invalid {}
  do {
    try store.offer(
      id: "f", stage: stage, files: [OfferedFile(relative: "0/../secret", size: 1, mtime: nil)])
    throw TestError.failed("file traversal")
  } catch PortalError.invalid {}
  print("PASS 1 HEAD and PROPFIND expose escaped metadata before body")
  print("PASS 2 capability, Host and read-only methods")
  print("PASS 3 GET releases only verified prefix, holds final byte")
  print("PASS 4 Range returns only requested bytes")
  print("PASS 5 verified whole transaction releases final byte")
  print("PASS 6 reader retry suppresses cancellation")
  print("PASS 7 abandoned active reader cancels transfer")
  print("PASS 8 disk short read resets unfinished TCP body")
  print("PASS 9 whole-digest rejection resets GET and rejects retry")
  print("PASS 10 incomplete transaction rejected")
  print("PASS 11 traversal in stage and item rejected")
  print("PORTAL_HTTP_PASS 11 scenarios, no mount or Finder")
}
do { try run() } catch {
  fputs("portal-test: \(error)\n", stderr)
  exit(1)
}
