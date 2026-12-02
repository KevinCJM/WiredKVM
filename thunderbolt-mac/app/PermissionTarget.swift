import AppKit

enum PermissionTarget {
    case application, inputHelper

    func url(in bundle: Bundle) -> URL {
        switch self {
        case .application: return bundle.bundleURL
        case .inputHelper: return bundle.bundleURL.appendingPathComponent("Contents/MacOS/tb-input")
        }
    }

    func dragItem(in bundle: Bundle) -> NSPasteboardItem {
        let item = NSPasteboardItem()
        item.setString(url(in: bundle).absoluteString, forType: .fileURL)
        return item
    }

    // Exercise the same on-demand pasteboard writer used by the drag session.
    // No system pasteboard, accessibility prompt, or window is needed.
    static func checkBundle(_ bundle: Bundle, executableDirectory: URL) -> Bool {
        let targets: [(PermissionTarget, URL)] = [
            (.application, bundle.bundleURL),
            (.inputHelper, executableDirectory.appendingPathComponent("tb-input"))
        ]
        return bundle.bundleURL.pathExtension == "app" && targets.allSatisfy { target, expected in
            let item = target.dragItem(in: bundle)
            guard item.types == [.fileURL], let raw = item.string(forType: .fileURL),
                  let file = URL(string: raw), file.isFileURL else { return false }
            return file.standardizedFileURL.path == expected.standardizedFileURL.path
        }
    }
}

final class PermissionDragView: NSView, NSDraggingSource {
    let bundle: Bundle
    var target: PermissionTarget = .application { didSet { updateTarget() } }
    private let icon = NSImageView()
    private let name = NSTextField(labelWithString: "")
    private var mouseOrigin: NSPoint?

    init(frame: NSRect, bundle: Bundle) {
        self.bundle = bundle
        super.init(frame: frame)
        icon.frame = NSRect(x: 12, y: 9, width: 40, height: 40)
        icon.imageScaling = .scaleProportionallyUpOrDown
        addSubview(icon)
        name.frame = NSRect(x: 62, y: 29, width: frame.width - 74, height: 20)
        name.font = .systemFont(ofSize: 14, weight: .semibold)
        name.lineBreakMode = .byTruncatingMiddle
        addSubview(name)
        let hint = NSTextField(labelWithString: "拖入系统设置的权限列表")
        hint.frame = NSRect(x: 62, y: 9, width: frame.width - 74, height: 18)
        hint.font = .systemFont(ofSize: 12)
        hint.textColor = .secondaryLabelColor
        addSubview(hint)
        updateTarget()
    }

    required init?(coder: NSCoder) { nil }

    private func updateTarget() {
        let url = target.url(in: bundle)
        name.stringValue = url.lastPathComponent
        icon.image = NSWorkspace.shared.icon(forFile: url.path)
        toolTip = url.path
        setAccessibilityElement(true)
        setAccessibilityRole(.image)
        setAccessibilityLabel("可拖动：" + name.stringValue)
    }

    override func draw(_ dirtyRect: NSRect) {
        let shape = NSBezierPath(roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5), xRadius: 8, yRadius: 8)
        NSColor.controlBackgroundColor.setFill()
        shape.fill()
        NSColor.separatorColor.setStroke()
        shape.stroke()
    }

    override func resetCursorRects() {
        super.resetCursorRects()
        addCursorRect(bounds, cursor: .openHand)
    }

    // Clicking the image or either label starts tracking on this view.
    override func hitTest(_ point: NSPoint) -> NSView? { super.hitTest(point) == nil ? nil : self }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func mouseDown(with event: NSEvent) { mouseOrigin = event.locationInWindow }
    override func mouseUp(with event: NSEvent) { mouseOrigin = nil }
    override func mouseDragged(with event: NSEvent) {
        let current = event.locationInWindow
        guard let start = mouseOrigin, hypot(current.x - start.x, current.y - start.y) >= 3 else { return }
        mouseOrigin = nil
        let item = NSDraggingItem(pasteboardWriter: target.dragItem(in: bundle))
        item.setDraggingFrame(icon.frame, contents: icon.image)
        beginDraggingSession(with: [item], event: event, source: self)
    }

    func draggingSession(_ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation {
        [.copy, .link, .generic]
    }
}
