import Foundation
import Security
import Darwin

struct RecoveryChoice: Codable {
    var enabled: Bool
    var stoppedSession: String?
}

struct RecoveryState {
    let file: URL
    init(_ file: URL) { self.file = file }
    init(identifier: String) {
        let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        file = support.appendingPathComponent(identifier).appendingPathComponent("login-recovery.json")
    }

    func read() -> RecoveryChoice? {
        guard let data = try? Data(contentsOf: file) else { return nil }
        return try? JSONDecoder().decode(RecoveryChoice.self, from: data)
    }
    func save(enabled: Bool, stoppedSession: String? = nil) throws {
        try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true,
                                                attributes: [.posixPermissions: 0o700])
        try JSONEncoder().encode(RecoveryChoice(enabled: enabled, stoppedSession: stoppedSession)).write(to: file, options: .atomic)
    }
    func permits(_ session: String?) -> Bool {
        guard let session, let choice = read(), choice.enabled else { return false }
        return choice.stoppedSession != session && choice.stoppedSession != "manual"
    }
    func manuallyOpened() throws {
        if let choice = read(), choice.enabled && choice.stoppedSession != nil { try save(enabled: true) }
    }
    func pause(_ session: String?, registered: Bool = false) throws {
        // A job can still be waiting for approval. Its saved enrollment is
        // sufficient to honor this Quit if approval comes later in this login.
        if read()?.enabled ?? registered { try save(enabled: true, stoppedSession: session ?? "manual") }
    }
    // Security documents a distinct security session for each graphical login.
    // Include the boot UUID so that a reused session number cannot carry over.
    static func session() -> String? {
        var id: SecuritySessionId = 0, attributes = SessionAttributeBits()
        guard SessionGetInfo(SecuritySessionId.max, &id, &attributes) == errSecSuccess, id != 0,
              attributes.rawValue & 0x10 != 0 else { return nil }
        var size = 0
        guard sysctlbyname("kern.bootsessionuuid", nil, &size, nil, 0) == 0, size > 1, size <= 128 else { return nil }
        var bytes = [CChar](repeating: 0, count: size)
        guard sysctlbyname("kern.bootsessionuuid", &bytes, &size, nil, 0) == 0,
              let uuid = UUID(uuidString: String(cString: bytes)) else { return nil }
        return uuid.uuidString + "/" + String(id)
    }
}

struct RecoveryRetry {
    var next = 0.0, delay = 1.0, runningSince: Double?
    mutating func shouldOpen(running: Bool, permitted: Bool, now: Double) -> Bool {
        if running {
            if runningSince == nil { runningSince = now }
            if now - (runningSince ?? now) >= 45 { delay = 1 }
            return false
        }
        if runningSince != nil { runningSince = nil; next = now + delay }
        guard permitted && now >= next else { return false }
        next = now + delay; delay = min(30, delay * 2)
        return true
    }
}
