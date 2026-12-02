import CoreGraphics
import Foundation

func runLockPointerReceiverTests() {
    let receiver = LockPointerReceiver()
    let lock: Row = ["kCGSSessionUserIDKey":501, "kCGSSessionOnConsoleKey":true,
                     "kCGSessionLoginDoneKey":true, "CGSSessionScreenIsLocked":true]
    precondition(LockPointerReceiver.matchesLock(lock, uid: 501))
    for key in lock.keys {
        var changed = lock
        changed.removeValue(forKey: key)
        precondition(!LockPointerReceiver.matchesLock(changed, uid: 501))
        changed[key] = false
        precondition(!LockPointerReceiver.matchesLock(changed, uid: 501))
    }
    precondition(!LockPointerReceiver.matchesLock(lock, uid: 502))
    precondition(!LockPointerReceiver.matchesLock(nil, uid: 501))

    let mini = Adapter("mini")
    var reports = [Row]()
    var ownConsoleLocked = false
    mini.writer = { reports.append($0) }
    mini.lockReceiver.lockedConsole = { ownConsoleLocked }
    mini.lockReceiver.authorized = { false }
    mini.reason = "secure-input"
    mini.ready()
    precondition(reports.last?["consoleLocked"] == nil)
    ownConsoleLocked = true
    mini.ready()
    precondition(reports.last?["consoleLocked"] as? Bool == true && reports.last?["lockPointer"] == nil)
    precondition(reports.last?["ready"] as? Bool == false)
    ownConsoleLocked = false
    mini.ready()
    precondition(reports.count == 3 && reports.last?["consoleLocked"] == nil)

    var visible = CGPoint(x: 200, y: 100)
    var warps = 0, canMove = true, locked = true, allowed = true, enabled = true
    var frames: [Row] = []
    var time = 0.0, delayed = false
    var nextPosition: CGPoint?
    var reads: [() -> Void] = []
    receiver.now = { time }
    receiver.scheduleRead = { reads.append($0) }
    func tick(_ seconds: TimeInterval) {
        time += seconds
        let pending = reads
        reads.removeAll()
        for read in pending { read() }
    }
    let screen = Desktop([CGRect(x: -500, y: -200, width: 500, height: 400),
                          CGRect(x: 0, y: 0, width: 1000, height: 600)])
    receiver.displays = { screen }
    receiver.authorized = { allowed }
    receiver.lockedConsole = { locked }
    receiver.location = { visible }
    receiver.warp = { point in
        warps += 1
        if canMove {
            if delayed { nextPosition = point } else { visible = point }
        }
        return .success
    }
    func send(_ op: String, _ id: Int, _ args: Row = [:]) {
        var row = args
        row["kind"] = "lockPointer"; row["op"] = op; row["token"] = id
        receiver.handle(row, enabled: enabled) { frames.append($0) }
    }
    func check(_ op: String, _ id: Int) {
        precondition(frames.count == 1 && frames[0]["op"] as? String == op && frames[0]["token"] as? Int == id)
        frames.removeAll()
    }
    send("move", 1, ["dx":5, "dy":0])
    send("enter", 1, ["y":true]); send("enter", 1, ["y":Double.nan])
    precondition(warps == 0 && frames.isEmpty)
    for forbid in 0..<3 {
        enabled = forbid != 0; allowed = forbid != 1; locked = forbid != 2
        send("enter", 1, ["y":0.5])
        check("return", 1)
    }
    precondition(warps == 0)
    enabled = true; locked = true; allowed = true
    visible = screen.point(left: true, y: 0.5); canMove = false
    send("enter", 1, ["y":0.5])
    precondition(frames.isEmpty && reads.count == 1)
    tick(0.16)
    check("return", 1)
    canMove = true
    send("enter", 2, ["y":0.5]); check("entered", 2)
    send("enter", 3, ["y":0.9]); check("return", 3)
    let count = warps
    send("enter", 2, ["y":0.5]); check("entered", 2)
    send("key", 2); send("button", 2); send("leave", 1)
    send("move", 1, ["dx":3, "dy":3]); send("move", 2, ["dx":0.5, "dy":false])
    precondition(warps == count && frames.isEmpty)
    // The first outward push puts the cursor at the edge, the next returns.
    send("move", 2, ["dx":-200, "dy":0]); precondition(visible.x == -500 && frames.isEmpty)
    send("move", 2, ["dx":-1, "dy":0]); check("return", 2)
    send("enter", 4, ["y":0.8]); check("entered", 4)
    canMove = false
    send("move", 4, ["dx":20, "dy":3]); tick(0.16); check("return", 4)
    canMove = true; send("enter", 5, ["y":0.8]); check("entered", 5)
    allowed = false; let final = warps
    send("move", 5, ["dx":5, "dy":0]); check("return", 5)
    send("move", 5, ["dx":5, "dy":0]); precondition(warps == final && frames.isEmpty)

    // A successful request can be visible on the next run-loop turn.
    allowed = true; delayed = true
    send("enter", 6, ["y":0.1])
    send("enter", 6, ["y":0.1]); send("move", 6, ["dx":9, "dy":0])
    precondition(frames.isEmpty && warps == final + 1 && reads.count == 1)
    tick(0.014); precondition(frames.isEmpty && reads.count == 1)
    visible = nextPosition!; tick(0.015); check("entered", 6)
    let start = visible
    send("move", 6, ["dx":5, "dy":0])
    send("move", 6, ["dx":5, "dy":0]); send("move", 6, ["dx":6, "dy":2])
    precondition(reads.count == 1 && frames.isEmpty && warps == final + 2)
    visible = nextPosition!; tick(0.02)
    precondition(nextPosition! == CGPoint(x: start.x + 16, y: start.y + 2) && reads.count == 1)
    visible = nextPosition!; tick(0.02); precondition(reads.isEmpty && frames.isEmpty)
    send("leave", 6); check("return", 6)

    // A canceled verification cannot re-enter even when the same token is reused.
    send("enter", 7, ["y":0.4]); let obsolete = reads.removeLast()
    send("leave", 7); check("return", 7)
    send("enter", 7, ["y":0.7])
    visible = nextPosition!; obsolete(); precondition(frames.isEmpty)
    tick(0.01); check("entered", 7)
    send("move", 7, ["dx":20, "dy":0]); locked = false
    visible = nextPosition!; tick(0.01); check("return", 7)
}
