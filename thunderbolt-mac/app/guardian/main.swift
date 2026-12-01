import AppKit
import ServiceManagement
import Darwin

// LaunchServices opens the same GUI bundle the user opens in Finder. This
// LaunchAgent never starts the engine or any permission-sensitive input helper.
final class Guardian {
    let app: URL, identifier: String, state: RecoveryState, service: SMAppService
    var retry = RecoveryRetry(), request: UUID?, requestedAt = 0.0
    init?() {
        let b = Bundle.main
        guard let id = b.bundleIdentifier, let role = b.object(forInfoDictionaryKey: "KVMRole") as? String,
              ["book","mini"].contains(role), id == "io.github.wiredkvm.thunderbolt." + role,
              b.bundleURL.pathExtension == "app" else { return nil }
        identifier = id; app = b.bundleURL
        state = RecoveryState(identifier: id)
        service = .agent(plistName: id + ".guardian.plist")
    }
    func tick() {
        let now = ProcessInfo.processInfo.systemUptime
        let running = NSRunningApplication.runningApplications(withBundleIdentifier: identifier).contains { candidate in
            // The helper can inherit its GUI bundle identifier. Only an actual
            // menu executable counts. Respect an already running user copy.
            guard !candidate.isTerminated, candidate.processIdentifier != getpid(),
                  let path = candidate.executableURL, let bundle = candidate.bundleURL else { return false }
            return path.resolvingSymlinksInPath() == bundle.appendingPathComponent("Contents/MacOS/tb-menu").resolvingSymlinksInPath()
        }
        if running {
            _ = retry.shouldOpen(running: true, permitted: false, now: now)
            return
        }
        if request != nil && now - requestedAt > 20 { request = nil }
        // Recheck the user's choice and the registered job immediately before
        // launching. A disabled item must not start a GUI.
        let allowed = request == nil && state.permits(RecoveryState.session()) && service.status == .enabled
        guard retry.shouldOpen(running: false, permitted: allowed, now: now) else { return }
        let id = UUID(); request = id; requestedAt = now
        let configuration = NSWorkspace.OpenConfiguration()
        configuration.arguments = ["--guardian-reopen"]
        configuration.activates = false
        configuration.addsToRecentItems = false
        configuration.createsNewApplicationInstance = false
        NSWorkspace.shared.openApplication(at: app, configuration: configuration) { [weak self] _, _ in
            DispatchQueue.main.async { if self?.request == id { self?.request = nil } }
        }
    }
}

func selfTest() throws {
    let fm = FileManager.default
    let temp = fm.temporaryDirectory.appendingPathComponent("tb-guardian-test-" + UUID().uuidString)
    defer { try? fm.removeItem(at: temp) }
    let source = RecoveryState(temp.appendingPathComponent("intent.json"))
    let session = "fixture-login-A"
    precondition(!source.permits(session))
    try source.save(enabled: true)
    var retry = RecoveryRetry()
    precondition(retry.shouldOpen(running: false, permitted: source.permits(session), now: 0))
    let child = Process()
    child.executableURL = URL(fileURLWithPath: "/bin/sleep"); child.arguments = ["30"]
    try child.run()
    precondition(!retry.shouldOpen(running: child.isRunning, permitted: true, now: 1))
    kill(child.processIdentifier, SIGKILL); child.waitUntilExit()
    precondition(child.terminationReason == .uncaughtSignal && !child.isRunning)
    precondition(!retry.shouldOpen(running: false, permitted: true, now: 2))
    precondition(retry.shouldOpen(running: false, permitted: true, now: 4))
    let replacement = Process()
    replacement.executableURL = URL(fileURLWithPath: "/bin/sleep"); replacement.arguments = ["30"]
    try replacement.run()
    precondition(replacement.isRunning && replacement.processIdentifier != child.processIdentifier)
    precondition(!retry.shouldOpen(running: true, permitted: true, now: 5))
    try source.pause(session)
    replacement.terminate(); replacement.waitUntilExit()
    precondition(!retry.shouldOpen(running: false, permitted: source.permits(session), now: 100))
    precondition(!retry.shouldOpen(running: false, permitted: source.permits(session), now: 200))
    precondition(retry.shouldOpen(running: false, permitted: source.permits("fixture-login-B"), now: 201))
    try source.manuallyOpened(); precondition(source.permits(session))
    try source.pause(nil); precondition(!source.permits("fixture-login-B"))
    try source.manuallyOpened()
    try source.save(enabled: false); precondition(!source.permits("fixture-login-B"))
    precondition(!source.permits(nil))
    print("Guardian self-test passed: interrupted child reaped, retry bounded, manual quit and disabled login respected")
}

if CommandLine.arguments.dropFirst().elementsEqual(["--self-test"]) {
    do { try selfTest(); exit(0) } catch { fputs("Guardian self-test failed: \(error)\n", stderr); exit(1) }
}
guard CommandLine.arguments.count == 1, let guardian = Guardian() else { exit(78) }
// AppKit refreshes NSRunningApplication state between turns of the main run
// loop. A dispatch-only loop can retain a stale snapshot after a GUI exits.
let timer = Timer(timeInterval: 2, repeats: true) { _ in guardian.tick() }
timer.tolerance = 0.25
RunLoop.main.add(timer, forMode: .common)
guardian.tick()
CFRunLoopRun()
