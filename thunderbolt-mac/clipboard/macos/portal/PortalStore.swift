import Darwin
import Foundation

enum PortalError: Error {
  case invalid, unavailable, failed, capacity
  case system(Int32)
}
struct OfferedFile: Decodable {
  let relative: String
  let size: Int
  let mtime: Int64?
}
struct DAVResource {
  let path: [String]
  let directory: Bool
  let size: Int
  let date: Date
  let etag: String
}

// Directory descriptors are opened component by component under the private Rust
// spool. No HTTP path is interpreted as a local filesystem path.
private func fdAt(_ directory: Int32, _ name: String, directoryOnly: Bool) throws -> FileHandle {
  let fd = openat(
    directory, name,
    O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK | (directoryOnly ? O_DIRECTORY : 0))
  guard fd >= 0 else { throw PortalError.system(errno) }
  let f = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
  var info = stat()
  guard fstat(fd, &info) == 0, info.st_uid == geteuid(),
    (info.st_mode & S_IFMT) == (directoryOnly ? S_IFDIR : S_IFREG)
  else { throw PortalError.invalid }
  return f
}

final class PortalStore: @unchecked Sendable {
  private final class Offered {
    let description: OfferedFile
    let index: String
    let name: String
    let date: Date
    var verified = 0
    var file: FileHandle?
    var device: dev_t?
    var inode: ino_t?
    init(_ description: OfferedFile) throws {
      let parts = description.relative.split(separator: "/", omittingEmptySubsequences: false).map(
        String.init)
      guard parts.count == 2, let n = Int(parts[0]), (0..<128).contains(n), String(n) == parts[0],
        !parts[1].isEmpty, ![".", ".."].contains(parts[1]), parts[1].utf8.count <= 255,
        !parts[1].contains("\\"),
        !parts[1].unicodeScalars.contains(where: { $0.value < 32 || $0.value == 127 }),
        description.size >= 0
      else { throw PortalError.invalid }
      self.description = description
      index = parts[0]
      name = parts[1]
      date = description.mtime.map { Date(timeIntervalSince1970: Double($0)) } ?? Date()
    }
  }
  private final class Entry {
    let dir: FileHandle
    let files: [Offered]
    let byRelative: [String: Offered]
    let date = Date()
    var complete = false, failed = false, reads = 0, generation = 0
    var retired: Date?
    init(_ dir: FileHandle, _ files: [Offered]) {
      self.dir = dir
      self.files = files
      byRelative = Dictionary(uniqueKeysWithValues: files.map { ($0.description.relative, $0) })
    }
  }
  private let spool: FileHandle
  private let condition = NSCondition()
  private var entries = [String: Entry]()
  private var stopped = false
  private let cancel: @Sendable (String) -> Void
  private let retryGrace: TimeInterval
  init(_ spool: URL, retryGrace: TimeInterval = 1.5, cancel: @escaping @Sendable (String) -> Void)
    throws
  {
    self.retryGrace = retryGrace
    self.cancel = cancel
    let fd = open(spool.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
    guard fd >= 0 else { throw PortalError.system(errno) }
    self.spool = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
    var info = stat()
    guard fstat(fd, &info) == 0, info.st_uid == geteuid(), info.st_mode & 0o077 == 0 else {
      throw PortalError.invalid
    }
  }
  private func prune() {
    let expiry = Date().addingTimeInterval(-600)
    entries = entries.filter { _, e in
      e.reads > 0 || (!e.complete && !e.failed) || e.retired.map { $0 > expiry } != false
    }
  }
  func offer(id: String, stage: String, files: [OfferedFile]) throws {
    guard id.range(of: "^[0-9a-f]{1,16}\\z", options: .regularExpression) != nil,
      stage.range(of: "^in-[0-9a-f]{16}-[0-9]{1,10}\\z", options: .regularExpression) != nil,
      (1...128).contains(files.count)
    else { throw PortalError.invalid }
    let descriptions = try files.map(Offered.init)
    guard Set(descriptions.map(\.index)).count == descriptions.count else {
      throw PortalError.invalid
    }
    let dir = try fdAt(spool.fileDescriptor, stage, directoryOnly: true)
    condition.lock()
    defer { condition.unlock() }
    prune()
    guard !stopped, entries.count < 64, entries[id] == nil else { throw PortalError.capacity }
    entries[id] = Entry(dir, descriptions)
  }
  func verified(id: String, relative: String, bytes: Int) throws {
    condition.lock()
    defer { condition.unlock() }
    guard let e = entries[id], !e.failed, !e.complete, let file = e.byRelative[relative],
      (file.verified...file.description.size).contains(bytes)
    else { throw PortalError.invalid }
    let handle = try descriptor(e, file)
    var info = stat()
    guard fstat(handle.fileDescriptor, &info) == 0, info.st_size >= bytes else {
      throw PortalError.failed
    }
    file.verified = bytes
    if bytes == file.description.size && e.reads == 0 { file.file = nil }
    condition.broadcast()
  }
  // Completed URLs may survive clipboard replacement. Close idle descriptors
  // and verify inode identity on the next range read.
  private func descriptor(_ e: Entry, _ file: Offered) throws -> FileHandle {
    if let h = file.file { return h }
    let dir = try fdAt(e.dir.fileDescriptor, file.index, directoryOnly: true)
    let h = try fdAt(dir.fileDescriptor, file.name, directoryOnly: false)
    var info = stat()
    guard fstat(h.fileDescriptor, &info) == 0 else { throw PortalError.failed }
    if let inode = file.inode {
      guard file.device == info.st_dev && inode == info.st_ino else { throw PortalError.failed }
    }
    file.device = info.st_dev
    file.inode = info.st_ino
    file.file = h
    return h
  }
  func complete(_ id: String) throws {
    condition.lock()
    defer { condition.unlock() }
    guard let e = entries[id], !e.failed, e.files.allSatisfy({ $0.verified == $0.description.size })
    else { throw PortalError.invalid }
    e.complete = true
    if e.reads == 0 { for f in e.files { f.file = nil } }
    condition.broadcast()
  }
  func fail(_ id: String) {
    condition.lock()
    defer { condition.unlock() }
    if let e = entries[id], !e.complete {
      e.failed = true
      e.retired = Date()
      for f in e.files { f.file = nil }
      condition.broadcast()
    }
  }
  func retire(_ id: String) {
    condition.lock()
    defer { condition.unlock() }
    entries[id]?.retired = Date()
    prune()
  }
  func stop() {
    condition.lock()
    stopped = true
    condition.broadcast()
    condition.unlock()
  }
  private func resource(_ path: [String], _ e: Entry?, _ f: Offered? = nil) -> DAVResource {
    DAVResource(
      path: path, directory: f == nil, size: f?.description.size ?? 0,
      date: f?.date ?? e?.date ?? Date(timeIntervalSince1970: 0),
      etag: path.count == 3
        ? path.prefix(2).joined(separator: "-") : "dir-" + path.joined(separator: "-"))
  }
  func lookup(_ path: [String], children: Bool) -> [DAVResource]? {
    condition.lock()
    defer { condition.unlock() }
    guard !stopped else { return nil }
    if path.isEmpty {
      return [resource([], nil)]
        + (children ? entries.filter { !$0.value.failed }.map { resource([$0.key], $0.value) } : [])
    }
    guard let e = entries[path[0]], !e.failed else { return nil }
    if path.count == 1 {
      return [resource(path, e)] + (children ? e.files.map { resource(path + [$0.index], e) } : [])
    }
    guard let f = e.files.first(where: { $0.index == path[1] }) else { return nil }
    if path.count == 2 {
      return [resource(path, e)] + (children ? [resource(path + [f.name], e, f)] : [])
    }
    return path.count == 3 && path[2] == f.name ? [resource(path, e, f)] : nil
  }
  func begin(_ id: String) throws {
    condition.lock()
    defer { condition.unlock() }
    guard !stopped, let e = entries[id], !e.failed else { throw PortalError.failed }
    e.reads += 1
    e.generation += 1
  }
  func end(_ id: String, abandoned: Bool) {
    condition.lock()
    guard let e = entries[id] else {
      condition.unlock()
      return
    }
    e.reads -= 1
    if e.reads == 0 && (e.failed || e.complete) { for f in e.files { f.file = nil } }
    let gen = e.generation
    let shouldCancel = abandoned && e.reads == 0 && !e.complete && !e.failed && !stopped
    condition.unlock()
    guard shouldCancel else { return }
    DispatchQueue.global().asyncAfter(deadline: .now() + retryGrace) { [weak self] in
      guard let self else { return }
      self.condition.lock()
      let send: Bool
      if let e = self.entries[id], !self.stopped, e.reads == 0, e.generation == gen, !e.complete,
        !e.failed
      {
        e.failed = true
        e.retired = Date()
        for f in e.files { f.file = nil }
        self.condition.broadcast()
        send = true
      } else {
        send = false
      }
      self.condition.unlock()
      if send { self.cancel(id) }
    }
  }
  func read(_ path: [String], offset: Int, maximum: Int, cancelled: () -> Bool) throws -> Data {
    guard path.count == 3, offset >= 0, (0...65536).contains(maximum) else {
      throw PortalError.invalid
    }
    let key = "\(path[1])/\(path[2])"
    while true {
      guard !cancelled() else { throw PortalError.failed }
      condition.lock()
      guard !stopped, let entry = entries[path[0]], !entry.failed, let f = entry.byRelative[key],
        offset <= f.description.size
      else {
        condition.unlock()
        throw PortalError.failed
      }
      let end =
        entry.complete ? f.description.size : min(f.verified, max(0, f.description.size - 1))
      if entry.complete && maximum == 0 {
        condition.unlock()
        return Data()
      }
      let n = min(maximum, end - offset)
      if n > 0 {
        let fd: FileHandle
        do { fd = try descriptor(entry, f) } catch {
          condition.unlock()
          throw error
        }
        condition.unlock()
        var data = Data(count: n)
        let amount = data.withUnsafeMutableBytes { (p: UnsafeMutableRawBufferPointer) in
          pread(fd.fileDescriptor, p.baseAddress, n, off_t(offset))
        }
        guard amount == n else { throw PortalError.failed }
        return data
      }
      _ = condition.wait(until: Date().addingTimeInterval(0.1))
      condition.unlock()
    }
  }
}
