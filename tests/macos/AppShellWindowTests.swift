import AppKit

@MainActor
func appShellWindowTests() -> [(String, @MainActor () throws -> Void)] {
    [
        ("Directory AppKit content size and normal stacking", {
            let shell = makeShell()
            let window = shell.window(for: .directory)
            guard let panel = window as? NSPanel else { throw TestFailure(description: "Directory must be a panel") }
            try expect(!panel.isFloatingPanel && panel.level == .normal, "Directory must stack with other windows")
            try expect(!panel.hidesOnDeactivate && panel.collectionBehavior == [.moveToActiveSpace, .fullScreenAuxiliary])
            try expectSurfaceSize(panel, width: 700, height: 510)
        }),
        ("Inbox AppKit content size", {
            let shell = makeShell()
            try expectSurfaceSize(shell.window(for: .inbox), width: 790, height: 590)
        }),
        ("Settings AppKit content size", {
            let shell = makeShell()
            try expectSurfaceSize(shell.window(for: .settings), width: 680, height: 560)
        }),
        ("Software Update AppKit sheet content size", {
            let shell = makeShell()
            try expectContentSize(shell.makeUpdateSheet(), width: 460, height: 370)
        })
    ]
}

@MainActor
private func makeShell() -> AppShell {
    // Construct real windows without launching the companion, showing UI, or starting stdio.
    _ = NSApplication.shared
    return AppShell(store: AppStore(writer: { _, _, _ in
        preconditionFailure("Window construction must not send a daemon request")
    }))
}

@MainActor
private func expectSurfaceSize(_ window: NSWindow, width: CGFloat, height: CGFloat) throws {
    try expect(window.contentMinSize == NSSize(width: 320, height: 240), "Minimum applies to content, not the title bar")
    try expect(window.minSize.height > window.contentMinSize.height, "Titled frame minimum must include its chrome")
    try expectContentSize(window, width: width, height: height)
}

@MainActor
private func expectContentSize(_ window: NSWindow, width: CGFloat, height: CGFloat) throws {
    // Check the frame used by initial placement before forcing the first layout.
    let initial = window.contentRect(forFrameRect: window.frame).size
    try expect(initial.width >= width && initial.height >= height, "Initial content rect: \(initial), expected at least \(width)×\(height)")
    guard let view = window.contentView else { throw TestFailure(description: "Missing hosted content") }
    view.layoutSubtreeIfNeeded()
    let laidOut = view.bounds.size
    try expect(laidOut.width >= width && laidOut.height >= height, "Laid-out content: \(laidOut), expected at least \(width)×\(height)")
    try expect(!window.isVisible, "Size checks must not show the window")
}
