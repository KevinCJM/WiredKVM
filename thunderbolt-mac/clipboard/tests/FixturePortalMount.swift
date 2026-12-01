// Test-only replacement for the mount operation. Production IPC, WebDAV and disk
// storage are exercised on loopback, without mounting a filesystem or launching Finder.
import Foundation
final class PortalMount {
    let url: URL
    private let spool: URL
    init(spool: URL) throws {
        self.spool = spool
        url = spool.appendingPathComponent("fixture-mount", isDirectory: true)
    }
    func mount(server: URL) throws {
        try server.absoluteString.write(to: spool.appendingPathComponent("fixture-http"), atomically: true, encoding: .utf8)
    }
    func close() {}
}
