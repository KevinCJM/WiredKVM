import Darwin
import Foundation
import Security

enum InputParent {
    static func permits(role: String) -> Bool {
        #if WIREDKVM_PARENT_PINS
        let pin: String
        switch role {
        case "book": pin = PackagedInputParents.book
        case "mini": pin = PackagedInputParents.mini
        default: return false
        }
        let pid = getppid()
        guard pid > 1, privateInputPipe(),
              let parent = process(pid), parent.user == geteuid(),
              let childPath = executable(getpid()), childPath.lastPathComponent == "tb-input",
              let parentPath = executable(pid),
              parentPath == childPath.deletingLastPathComponent().appendingPathComponent("tb-engine")
        else { return false }

        let flags = SecCSFlags(rawValue: 0)
        var requirement: SecRequirement?, guest: SecCode?
        let attributes = [kSecGuestAttributePid as String: NSNumber(value: pid)] as CFDictionary
        guard SecRequirementCreateWithString(pin as CFString, flags, &requirement) == errSecSuccess,
              let requirement,
              SecCodeCopyGuestWithAttributes(nil, attributes, flags, &guest) == errSecSuccess,
              let guest, SecCodeCheckValidity(guest, flags, requirement) == errSecSuccess
        else { return false }
        return getppid() == pid && process(pid) == parent && executable(pid) == parentPath
        #else
        return false
        #endif
    }

    #if WIREDKVM_PARENT_PINS
    private static func privateInputPipe() -> Bool {
        var info = pipe_fdinfo()
        let size = Int32(MemoryLayout.size(ofValue: info))
        // Named FIFOs are vnodes. Only an anonymous pipe provides PIPEINFO.
        guard proc_pidfdinfo(getpid(), STDIN_FILENO, PROC_PIDFDPIPEINFO, &info, size) == size
        else { return false }
        let flags = fcntl(STDIN_FILENO, F_GETFL)
        return flags >= 0 && flags & O_ACCMODE == O_RDONLY
    }

    private struct ProcessIdentity: Equatable {
        let user: uid_t
        let startSeconds: UInt64
        let startMicroseconds: UInt64
    }

    private static func process(_ pid: pid_t) -> ProcessIdentity? {
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout.size(ofValue: info))
        guard proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size else { return nil }
        return ProcessIdentity(user: info.pbi_uid, startSeconds: info.pbi_start_tvsec,
                               startMicroseconds: info.pbi_start_tvusec)
    }

    private static func executable(_ pid: pid_t) -> URL? {
        var path = [CChar](repeating: 0, count: Int(MAXPATHLEN) * 4)
        let capacity = UInt32(path.count)
        guard proc_pidpath(pid, &path, capacity) > 0 else { return nil }
        return URL(fileURLWithPath: String(cString: path)).resolvingSymlinksInPath().standardizedFileURL
    }
    #endif
}
