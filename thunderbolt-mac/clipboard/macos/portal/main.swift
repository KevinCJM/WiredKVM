import Darwin
import Foundation

private let outputLock = NSLock()
private func event(_ fields: [String: Any]) {
  guard var bytes = try? JSONSerialization.data(withJSONObject: fields) else { return }
  bytes.append(10)
  outputLock.lock()
  defer { outputLock.unlock() }
  try? FileHandle.standardOutput.write(contentsOf: bytes)
}
private struct Command: Decodable {
  let op: String
  let id: String
  var stage: String?, files: [OfferedFile]?, relative: String?, bytes: Int?
}
private final class Daemon: @unchecked Sendable {
  let store: PortalStore, http: PortalHTTP, volume: PortalMount
  private let state = NSLock()
  private var available = false
  private var stopping = false
  let lifecycle = DispatchQueue(label: "WiredKVM.tb.portal.mount")
  init(_ spool: URL) throws {
    store = try PortalStore(spool) { id in event(["event": "cancel", "id": id]) }
    http = PortalHTTP(store: store)
    volume = try PortalMount(spool: spool)
  }
  func finish() {
    state.lock()
    if stopping {
      state.unlock()
      return
    }
    stopping = true
    available = false
    state.unlock()
    lifecycle.async {
      self.store.stop()
      self.http.stop()
      self.volume.close()
      exit(0)
    }
  }
  func start() {
    http.onProxyFailure = { [weak self] in
      event(["event": "unavailable"])
      self?.finish()
    }
    lifecycle.async {
      do {
        try self.http.start()
        try self.volume.mount(server: self.http.url)
        self.state.lock()
        if self.stopping {
          self.state.unlock()
          return
        }
        self.available = true
        self.state.unlock()
        event(["event": "ready", "mount": self.volume.url.path])
      } catch {
        event(["event": "unavailable"])
        self.finish()
      }
    }
  }
  func command(_ data: Data) {
    guard let c = try? JSONDecoder().decode(Command.self, from: data),
      c.id.range(of: "^[0-9a-f]{1,16}\\z", options: .regularExpression) != nil
    else { return }
    do {
      state.lock()
      let ready = available
      state.unlock()
      guard ready else { throw PortalError.unavailable }
      switch c.op {
      case "offer":
        guard let stage = c.stage, let files = c.files else { throw PortalError.invalid }
        try store.offer(id: c.id, stage: stage, files: files)
        let urls = files.map {
          volume.url.appendingPathComponent(c.id, isDirectory: true).appendingPathComponent(
            $0.relative, isDirectory: false
          ).path
        }
        event(["event": "offered", "id": c.id, "paths": urls])
      case "verified":
        guard let path = c.relative, let n = c.bytes else { throw PortalError.invalid }
        try store.verified(id: c.id, relative: path, bytes: n)
      case "complete": try store.complete(c.id)
      case "fail": store.fail(c.id)
      case "retire": store.retire(c.id)
      default: throw PortalError.invalid
      }
    } catch {
      store.fail(c.id)
      event(["event": "failed", "id": c.id])
    }
  }
}
private func run() throws {
  guard CommandLine.arguments.count == 2 else { throw PortalError.invalid }
  let daemon = try Daemon(URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true))
  signal(SIGPIPE, SIG_IGN)
  var signals = [DispatchSourceSignal]()
  for sig in [SIGTERM, SIGHUP, SIGINT] {
    signal(sig, SIG_IGN)
    let s = DispatchSource.makeSignalSource(signal: sig, queue: .global())
    s.setEventHandler { daemon.finish() }
    s.resume()
    signals.append(s)
  }
  daemon.start()
  DispatchQueue.global(qos: .userInitiated).async {
    var pending = Data()
    var buffer = [UInt8](repeating: 0, count: 8192)
    while true {
      let count = Darwin.read(STDIN_FILENO, &buffer, buffer.count)
      if count < 0 && errno == EINTR { continue }
      guard count > 0 else { break }
      pending.append(contentsOf: buffer.prefix(count))
      while let end = pending.firstIndex(of: 10) {
        let record = pending[..<end]
        if record.count <= 65536 { daemon.command(Data(record)) }
        pending.removeSubrange(...end)
      }
      if pending.count > 65536 { break }
    }
    daemon.finish()
  }
  withExtendedLifetime(signals) { dispatchMain() }
}
do { try run() } catch {
  event(["event": "unavailable"])
  exit(1)
}
