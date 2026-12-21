import Darwin
import Foundation

final class PortalMount {
  let url: URL
  private let directory: URL
  private var identity: fsid_t?
  init(spool: URL) throws {
    let privateDirectory = spool.appendingPathComponent(
      "portal-" + UUID().uuidString, isDirectory: true)
    guard mkdir(privateDirectory.path, 0o700) == 0 else { throw PortalError.system(errno) }
    guard let real = realpath(privateDirectory.path, nil) else {
      _ = rmdir(privateDirectory.path)
      throw PortalError.system(errno)
    }
    directory = URL(fileURLWithPath: String(cString: real), isDirectory: true)
    free(real)
    url = directory.appendingPathComponent("mount", isDirectory: true)
    guard mkdir(url.path, 0o700) == 0 else {
      _ = rmdir(directory.path)
      throw PortalError.system(errno)
    }
  }
  func mount(server: URL) throws {
    let ok = Self.run(
      "/sbin/mount_webdav",
      [
        "-S", "-o", "nobrowse,rdonly,nodev,nosuid", "-v", "Thunderbolt KVM Files",
        server.absoluteString, url.path,
      ], seconds: 12)
    guard var r = record(), r.f_owner == getuid() else { throw PortalError.unavailable }
    let kind = withUnsafePointer(to: &r.f_fstypename) {
      $0.withMemoryRebound(to: CChar.self, capacity: Int(MFSTYPENAMELEN)) { String(cString: $0) }
    }
    let flags = UInt32(MNT_RDONLY | MNT_DONTBROWSE | MNT_NODEV | MNT_NOSUID)
    guard kind == "webdav" else { throw PortalError.unavailable }
    identity = r.f_fsid
    guard r.f_flags & flags == flags, ok else { throw PortalError.unavailable }
    // Request normal macOS network-volume access before reporting usable URLs.
    _ = try FileManager.default.contentsOfDirectory(at: url, includingPropertiesForKeys: nil)
  }
  func close() {
    if let prior = identity, let r = record(), prior.val.0 == r.f_fsid.val.0,
      prior.val.1 == r.f_fsid.val.1
    {
      if !Self.run("/sbin/umount", [url.path], seconds: 5), let curr = record(),
        curr.f_fsid.val.0 == prior.val.0, curr.f_fsid.val.1 == prior.val.1
      {
        _ = Self.run("/sbin/umount", ["-f", url.path], seconds: 5)
      }
    }
    if record() == nil {
      _ = rmdir(url.path)
      _ = rmdir(directory.path)
    }  // never descend into a mount
  }
  private func record() -> statfs? {
    let n = getfsstat(nil, 0, MNT_NOWAIT)
    guard n > 0 else { return nil }
    let capacity = Int(n) + 16
    let rows = UnsafeMutablePointer<statfs>.allocate(capacity: capacity)
    defer { rows.deallocate() }
    let count = getfsstat(rows, Int32(capacity * MemoryLayout<statfs>.stride), MNT_NOWAIT)
    guard count > 0 else { return nil }
    for i in 0..<min(capacity, Int(count)) {
      var row = rows[i]
      let p = withUnsafePointer(to: &row.f_mntonname) {
        $0.withMemoryRebound(to: CChar.self, capacity: Int(MAXPATHLEN)) { String(cString: $0) }
      }
      if p == url.path { return row }
    }
    return nil
  }
  private static func run(_ tool: String, _ args: [String], seconds: Double) -> Bool {
    let p = Process()
    p.executableURL = URL(fileURLWithPath: tool)
    p.arguments = args
    p.standardInput = FileHandle.nullDevice
    p.standardOutput = FileHandle.nullDevice
    p.standardError = FileHandle.nullDevice
    do { try p.run() } catch { return false }
    let until = ProcessInfo.processInfo.systemUptime + seconds
    while p.isRunning, ProcessInfo.processInfo.systemUptime < until {
      Thread.sleep(forTimeInterval: 0.05)
    }
    if p.isRunning {
      p.terminate()
      Thread.sleep(forTimeInterval: 0.2)
      if p.isRunning { _ = kill(p.processIdentifier, SIGKILL) }
      return false
    }
    return p.terminationStatus == 0
  }
}
