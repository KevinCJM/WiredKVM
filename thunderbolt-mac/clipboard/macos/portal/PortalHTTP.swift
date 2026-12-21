import CFNetwork
import Darwin
// Socket lifecycle, proxy admission and range parsing adapted from WiredKVM WKFilePortal.
import Foundation

enum PortalProxy {
  // Never execute a PAC script with a capability URL. Refuse automatic proxy
  // configuration, even when a current exception might bypass that script.
  // This never changes global proxies. The system WebDAV client is outside
  // this process: preflight plus periodic checks cannot atomically prevent
  // its requests racing a user-initiated proxy change. Validate that boundary
  // on supported macOS releases before claiming a strict no-proxy guarantee.
  static func direct(_ url: URL) -> Bool {
    guard url.host == "127.0.0.1",
      let settings = CFNetworkCopySystemProxySettings()?.takeRetainedValue()
    else { return false }
    let dictionary = settings as NSDictionary
    for key in [kCFNetworkProxiesProxyAutoConfigEnable, kCFNetworkProxiesProxyAutoDiscoveryEnable] {
      if (dictionary[key] as? NSNumber)?.boolValue == true { return false }
    }
    if dictionary[kCFNetworkProxiesProxyAutoConfigJavaScript] != nil { return false }
    let proxies = CFNetworkCopyProxiesForURL(url as CFURL, settings).takeRetainedValue() as NSArray
    guard proxies.count == 1, let proxy = proxies.firstObject as? NSDictionary,
      let type = proxy[kCFProxyTypeKey] as? String
    else { return false }
    return type == kCFProxyTypeNone as String
  }
}

private final class PortalConnection: @unchecked Sendable {
  private let lock = NSLock()
  private var descriptor: Int32
  init(_ descriptor: Int32) { self.descriptor = descriptor }
  // shutdown interrupts blocking calls; only the owning worker closes the fd,
  // avoiding accidental use of a recycled descriptor during stop().
  func interrupt() {
    lock.lock()
    if descriptor >= 0 { _ = shutdown(descriptor, SHUT_RDWR) }
    lock.unlock()
  }
  func finish() {
    lock.lock()
    if descriptor >= 0 {
      _ = Darwin.close(descriptor)
      descriptor = -1
    }
    lock.unlock()
  }
}

final class PortalHTTP: @unchecked Sendable {
  private let store: PortalStore
  private let state = NSLock()
  private let acceptQueue = DispatchQueue(label: "WiredKVM.portal.accept")
  private let workers = DispatchQueue(
    label: "WiredKVM.portal.http", qos: .utility, attributes: .concurrent)
  private var listener: Int32 = -1
  private var source: DispatchSourceRead?
  private var proxyTimer: DispatchSourceTimer?
  private var connections: [UUID: PortalConnection] = [:]
  private var stopped = false
  private(set) var url: URL!
  private(set) var capability = ""
  private(set) var port: UInt16 = 0
  private let proxyCheck: (URL) -> Bool
  var onProxyFailure: (() -> Void)?

  var isAvailable: Bool {
    state.lock()
    defer { state.unlock() }
    return !stopped && listener >= 0 && source != nil
  }

  init(store: PortalStore, proxyCheck: @escaping (URL) -> Bool = PortalProxy.direct) {
    self.store = store
    self.proxyCheck = proxyCheck
  }
  func start() throws {
    state.lock()
    let canStart = listener < 0 && source == nil && !stopped
    state.unlock()
    guard canStart else { throw PortalError.unavailable }
    let fd = socket(AF_INET, SOCK_STREAM, 0)
    guard fd >= 0 else { throw PortalError.system(errno) }
    var owned = true
    defer { if owned { _ = Darwin.close(fd) } }
    guard fcntl(fd, F_SETFL, O_NONBLOCK) == 0, fcntl(fd, F_SETFD, FD_CLOEXEC) == 0 else {
      throw PortalError.system(errno)
    }
    var address = sockaddr_in()
    address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
    address.sin_family = sa_family_t(AF_INET)
    address.sin_addr.s_addr = inet_addr("127.0.0.1")
    address.sin_port = 0
    let bound = withUnsafePointer(to: &address) {
      $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
        Darwin.bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
      }
    }
    guard bound == 0, listen(fd, 8) == 0 else { throw PortalError.system(errno) }
    var count = socklen_t(MemoryLayout<sockaddr_in>.size)
    guard
      withUnsafeMutablePointer(
        to: &address,
        { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { getsockname(fd, $0, &count) } })
        == 0
    else { throw PortalError.system(errno) }
    var random = [UInt8](repeating: 0, count: 24)
    random.withUnsafeMutableBytes { arc4random_buf($0.baseAddress, $0.count) }
    capability = random.map { String(format: "%02x", $0) }.joined()
    port = UInt16(bigEndian: address.sin_port)
    url = URL(string: "http://127.0.0.1:\(port)/\(capability)/")!
    guard proxyCheck(url) else { throw PortalError.unavailable }
    let reader = DispatchSource.makeReadSource(fileDescriptor: fd, queue: acceptQueue)
    reader.setEventHandler { [weak self] in self?.acceptAvailable(fd) }
    reader.setCancelHandler { _ = Darwin.close(fd) }
    state.lock()
    listener = fd
    source = reader
    state.unlock()
    owned = false
    reader.resume()
    let timer = DispatchSource.makeTimerSource(queue: acceptQueue)
    timer.schedule(deadline: .now() + 1, repeating: 1)
    timer.setEventHandler { [weak self] in
      guard let self, !self.proxyCheck(self.url) else { return }
      self.stop()
      self.store.stop()
      self.onProxyFailure?()
    }
    state.lock()
    proxyTimer = timer
    state.unlock()
    timer.resume()
  }
  func stop() {
    state.lock()
    stopped = true
    let reader = source
    source = nil
    listener = -1
    let timer = proxyTimer
    proxyTimer = nil
    let active = Array(connections.values)
    state.unlock()
    timer?.cancel()
    reader?.cancel()
    for connection in active { connection.interrupt() }
  }
  private func acceptAvailable(_ fd: Int32) {
    for _ in 0..<8 {
      state.lock()
      let isStopped = stopped
      state.unlock()
      if isStopped { return }
      var peer = sockaddr_in()
      var length = socklen_t(MemoryLayout<sockaddr_in>.size)
      let client = withUnsafeMutablePointer(to: &peer) {
        $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { accept(fd, $0, &length) }
      }
      if client < 0 { return }
      var enabled: Int32 = 1
      var timeout = timeval(tv_sec: 5, tv_usec: 0)
      let configured =
        fcntl(client, F_SETFL, 0) == 0 && fcntl(client, F_SETFD, FD_CLOEXEC) == 0
        && setsockopt(
          client, SOL_SOCKET, SO_NOSIGPIPE, &enabled, socklen_t(MemoryLayout<Int32>.size)) == 0
        && setsockopt(
          client, SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout<timeval>.size)) == 0
        && setsockopt(
          client, SOL_SOCKET, SO_SNDTIMEO, &timeout, socklen_t(MemoryLayout<timeval>.size)) == 0
      let id = UUID()
      let connection = PortalConnection(client)
      state.lock()
      let atCapacity = connections.count >= 8
      let accepted =
        !stopped && configured && peer.sin_addr.s_addr == inet_addr("127.0.0.1") && !atCapacity
      if accepted { connections[id] = connection }
      state.unlock()
      guard accepted else {
        connection.finish()
        continue
      }
      workers.async { [self] in
        defer {
          connection.finish()
          state.lock()
          connections.removeValue(forKey: id)
          state.unlock()
        }
        handle(client)
      }
    }
  }

  private struct Request { let method: String, target: String, headers: [String: String] }
  private func request(_ fd: Int32) -> Request? {
    var buffer = Data()
    var scratch = [UInt8](repeating: 0, count: 4096)
    let deadline = ProcessInfo.processInfo.systemUptime + 5
    let marker = Data("\r\n\r\n".utf8)
    while buffer.range(of: marker) == nil {
      guard ProcessInfo.processInfo.systemUptime < deadline else { return nil }
      let count = recv(fd, &scratch, scratch.count, 0)
      guard count > 0 else { return nil }
      buffer.append(contentsOf: scratch.prefix(count))
      guard buffer.count <= 16384 else { return nil }
    }
    guard let end = buffer.range(of: marker),
      let text = String(data: buffer[..<end.lowerBound], encoding: .utf8)
    else { return nil }
    let lines = text.components(separatedBy: "\r\n")
    let first = lines[0].split(separator: " ", omittingEmptySubsequences: false)
    guard first.count == 3, lines[0].utf8.count <= 2048,
      ["HTTP/1.1", "HTTP/1.0"].contains(String(first[2]))
    else { return nil }
    var headers: [String: String] = [:]
    for line in lines.dropFirst() {
      guard !line.hasPrefix(" "), !line.hasPrefix("\t"), let colon = line.firstIndex(of: ":") else {
        return nil
      }
      let name = String(line[..<colon]).lowercased()
      guard name.range(of: "^[a-z0-9-]+$", options: .regularExpression) != nil, headers[name] == nil
      else { return nil }
      let value = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
      guard !value.unicodeScalars.contains(where: { $0.value < 32 || $0.value == 127 }) else {
        return nil
      }
      headers[name] = value
    }
    guard headers["host"] == "127.0.0.1:\(port)", headers["transfer-encoding"] == nil,
      let length = Int(headers["content-length"] ?? "0"), (0...16384).contains(length),
      first[0] == "PROPFIND" || length == 0
    else { return nil }
    var remaining = length - buffer.distance(from: end.upperBound, to: buffer.endIndex)
    while remaining > 0 {
      guard ProcessInfo.processInfo.systemUptime < deadline else { return nil }
      let count = recv(fd, &scratch, min(remaining, scratch.count), 0)
      guard count > 0 else { return nil }
      remaining -= count
    }
    return Request(method: String(first[0]), target: String(first[1]), headers: headers)
  }
  private func components(_ target: String) -> [String]? {
    guard !target.contains("?"), !target.contains("#") else { return nil }
    var parts = target.split(separator: "/", omittingEmptySubsequences: false).map(String.init)
    guard parts.count >= 2, parts[0].isEmpty, parts[1] == capability else { return nil }
    parts.removeFirst(2)
    if parts.last == "" { parts.removeLast() }
    var names = [String]()
    for raw in parts {
      guard let name = raw.removingPercentEncoding, !name.isEmpty, name != ".", name != "..",
        !name.contains("/"), !name.contains("\\"), !name.contains("\0")
      else { return nil }
      names.append(name)
    }
    return names
  }
  private func send(_ fd: Int32, _ bytes: Data) -> Bool {
    let deadline = ProcessInfo.processInfo.systemUptime + 10
    return bytes.withUnsafeBytes { raw in
      guard let base = raw.baseAddress else { return true }
      var offset = 0
      while offset < bytes.count {
        guard ProcessInfo.processInfo.systemUptime < deadline else { return false }
        let count = Darwin.send(fd, base.advanced(by: offset), min(65536, bytes.count - offset), 0)
        if count < 0 && errno == EINTR { continue }
        guard count > 0 else { return false }
        offset += count
      }
      return true
    }
  }
  @discardableResult private func header(
    _ fd: Int32, _ status: Int, length: Int = 0, type: String = "application/octet-stream",
    extra: [String: String] = [:]
  ) -> Bool {
    let reasons = [
      200: "OK", 206: "Partial Content", 207: "Multi-Status", 400: "Bad Request", 403: "Forbidden",
      404: "Not Found", 405: "Method Not Allowed", 416: "Range Not Satisfiable",
      503: "Service Unavailable",
    ]
    var text =
      "HTTP/1.1 \(status) \(reasons[status] ?? "Error")\r\nContent-Length: \(length)\r\nContent-Type: \(type)\r\nConnection: close\r\n"
    for key in extra.keys.sorted() { text += "\(key): \(extra[key]!)\r\n" }
    return send(fd, Data((text + "\r\n").utf8))
  }
  private func disconnected(_ fd: Int32) -> Bool {
    state.lock()
    let isStopped = stopped
    state.unlock()
    if isStopped { return true }
    var byte: UInt8 = 0
    let count = recv(fd, &byte, 1, MSG_PEEK | MSG_DONTWAIT)
    return count == 0 || (count < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR)
  }
  private func handle(_ fd: Int32) {
    guard proxyCheck(url) else {
      header(fd, 503)
      return
    }
    guard let request = request(fd) else {
      header(fd, 400)
      return
    }
    guard let path = components(request.target),
      let item = store.lookup(path, children: false)?.first,
      item.directory || !request.target.hasSuffix("/")
    else {
      header(fd, 404)
      return
    }
    switch request.method {
    case "OPTIONS":
      header(
        fd, 200,
        extra: ["DAV": "1", "Allow": "OPTIONS, HEAD, PROPFIND, GET", "MS-Author-Via": "DAV"])
    case "PROPFIND":
      guard let depth = request.headers["depth"], ["0", "1"].contains(depth) else {
        header(fd, 403)
        return
      }
      guard let items = store.lookup(path, children: depth == "1") else {
        header(fd, 404)
        return
      }
      let body = properties(items)
      if header(fd, 207, length: body.count, type: "application/xml; charset=utf-8") {
        _ = send(fd, body)
      }
    case "GET", "HEAD":
      guard !item.directory, let id = path.first else {
        header(fd, 405)
        return
      }
      guard let r = Self.range(request.headers["range"], size: item.size) else {
        header(fd, 416, extra: ["Content-Range": "bytes */\(item.size)"])
        return
      }
      var extra = ["Accept-Ranges": "bytes", "ETag": "\"\(item.etag)\""]
      if r.partial { extra["Content-Range"] = "bytes \(r.start)-\(r.end-1)/\(item.size)" }
      if request.method == "HEAD" {
        _ = header(fd, r.partial ? 206 : 200, length: r.end - r.start, extra: extra)
        return
      }
      do { try store.begin(id) } catch {
        header(fd, 503)
        return
      }
      var announced = false
      var served = false
      defer {
        if announced && !served {
          var reset = linger(l_onoff: 1, l_linger: 0)
          _ = setsockopt(fd, SOL_SOCKET, SO_LINGER, &reset, socklen_t(MemoryLayout<linger>.size))
        }
        store.end(id, abandoned: !served)
      }
      do {
        var pos = r.start
        repeat {
          let data = try store.read(
            path, offset: pos, maximum: min(65536, r.end - pos),
            cancelled: { self.disconnected(fd) })
          if !announced {
            guard header(fd, r.partial ? 206 : 200, length: r.end - r.start, extra: extra) else {
              return
            }
            announced = true
          }
          guard !data.isEmpty || r.start == r.end, send(fd, data) else { return }
          pos += data.count
        } while pos < r.end
        served = true
      } catch { if !announced && !disconnected(fd) { header(fd, 503) } }
    default: header(fd, 405, extra: ["Allow": "OPTIONS, HEAD, PROPFIND, GET"])
    }
  }
  static func range(_ value: String?, size: Int) -> (start: Int, end: Int, partial: Bool)? {
    guard let value else { return (0, size, false) }
    guard size > 0, value.hasPrefix("bytes="), !value.contains(",") else { return nil }
    let parts = value.dropFirst(6).split(separator: "-", omittingEmptySubsequences: false)
    guard parts.count == 2 else { return nil }
    func number(_ text: Substring) -> Int? {
      guard !text.isEmpty, text.count <= 20, text.allSatisfy({ $0 >= "0" && $0 <= "9" }) else {
        return nil
      }
      return Int(text)
    }
    if parts[0].isEmpty {
      guard let count = number(parts[1]), count > 0 else { return nil }
      return (max(0, size - min(size, count)), size, true)
    }
    guard let start = number(parts[0]), start < size else { return nil }
    if parts[1].isEmpty { return (start, size, true) }
    guard let end = number(parts[1]), end >= start else { return nil }
    return (start, min(size - 1, end) + 1, true)
  }
  private func properties(_ items: [DAVResource]) -> Data {
    func xml(_ s: String) -> String {
      s.replacingOccurrences(of: "&", with: "&amp;").replacingOccurrences(of: "<", with: "&lt;")
        .replacingOccurrences(of: ">", with: "&gt;").replacingOccurrences(of: "\"", with: "&quot;")
        .replacingOccurrences(of: "'", with: "&apos;")
    }
    let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-._~"))
    let format = DateFormatter()
    format.locale = Locale(identifier: "en_US_POSIX")
    format.timeZone = TimeZone(secondsFromGMT: 0)
    format.dateFormat = "EEE, dd MMM yyyy HH:mm:ss 'GMT'"
    let iso = ISO8601DateFormatter()
    var out = "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">"
    for item in items {
      let path =
        "/"
        + ([capability] + item.path).map {
          $0.addingPercentEncoding(withAllowedCharacters: allowed)!
        }.joined(separator: "/") + (item.directory ? "/" : "")
      out +=
        "<D:response><D:href>\(xml(path))</D:href><D:propstat><D:prop><D:displayname>\(xml(item.path.last ?? "Thunderbolt KVM"))</D:displayname><D:resourcetype>\(item.directory ? "<D:collection/>" : "")</D:resourcetype><D:getcontentlength>\(item.size)</D:getcontentlength><D:getcontenttype>\(item.directory ? "httpd/unix-directory" : "application/octet-stream")</D:getcontenttype><D:getetag>&quot;\(xml(item.etag))&quot;</D:getetag><D:getlastmodified>\(format.string(from:item.date))</D:getlastmodified><D:creationdate>\(iso.string(from:item.date))</D:creationdate><D:supportedlock/><D:lockdiscovery/></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
    }
    return Data((out + "</D:multistatus>").utf8)
  }
}
