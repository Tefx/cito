import AppKit
import SwiftUI

@MainActor
func appShellWindowTests() -> [(String, @MainActor () throws -> Void)] {
    [
        ("Directory AppKit content size and normal stacking", {
            let shell = makeShell()
            let window = shell.window(for: .directory)
            guard let panel = window as? NSPanel else { throw TestFailure(description: "Directory must be a panel") }
            try expect(!panel.isFloatingPanel && panel.level == .normal, "Directory must stack with other windows")
            try expect(!panel.hidesOnDeactivate && panel.collectionBehavior == [.moveToActiveSpace, .fullScreenAuxiliary])
            try expectSurfaceSize(panel, width: 760, height: 510)
        }),
        ("Inbox AppKit content size", {
            let shell = makeShell()
            try expectSurfaceSize(shell.window(for: .inbox), width: 840, height: 590)
        }),
        ("Settings AppKit content size", {
            let shell = makeShell()
            try expectSurfaceSize(shell.window(for: .settings), width: 800, height: 600)
        }),
        ("Software Update fits the real hosted content in waiting and available states", updateSheetFit),
        ("C-relay template, status button, and Dock badge stay in sync", statusItemBadge)
    ]
}

@MainActor
private func updateSheetFit() throws {
    _ = NSApplication.shared
    let store = AppStore(writer: { _, _, _ in preconditionFailure("Sizing must not send a request") })
    let shell = AppShell(store: store)
    func height() throws -> CGFloat {
        let sheet = shell.makeUpdateSheet()
        let content = NSHostingView(rootView: UpdateSheetView(store: store.settings, app: store, close: {}))
        let fit = ceil(content.fittingSize.height)
        let actual = sheet.contentRect(forFrameRect: sheet.frame).size
        try expect(actual.width == 460 && (120..<330).contains(actual.height), "Unexpected sheet extent: \(actual)")
        try expect(abs(actual.height - fit) <= 1, "Frame \(actual.height) leaves a void or clips fitted content \(fit)")
        try expectContentSize(sheet, width: 460, height: actual.height)
        return actual.height
    }
    let waiting = try height()
    let update = Data("""
        {"op":"state","status":"ready","hubs":[],"listeners":[],"update":{
          "current_version":"0.34.1","latest_version":"0.35.0","state":"available",
          "install_ownership":"standalone_managed","progress":"idle","major_jump":false}}
        """.utf8)
    let envelope = try JSONDecoder().decode(IncomingFrame.Envelope.self, from: update)
    try expect(envelope.frame != nil, "Available release must decode before testing its geometry")
    store.receive(envelope)
    try expect(store.candidate != nil, "Available release must project an install action")
    try expect(try height() > waiting, "The available release adds content rather than inheriting a fixed height")
}

@MainActor
func verifyPopoverViewport(_ app: AppStore, dense: Bool) throws {
    _ = NSApplication.shared
    let host = NSHostingController(rootView: MenuPopoverView(store: app.menu, openDirectory: { _ in },
                                                             openInbox: {}, openSettings: {}, quit: {}))
    host.sizingOptions = []
    let size = AppShell.popoverContentSize(host, visibleHeight: 388)
    try expect(size.width == 360 && size.height <= 360)
    let window = NSWindow(contentViewController: host)
    defer { window.contentViewController = nil }
    window.setContentSize(size)
    host.view.layoutSubtreeIfNeeded()
    func scrollViews(_ view: NSView) -> [NSScrollView] {
        if let scroll = view as? NSScrollView { return [scroll] }
        return view.subviews.flatMap(scrollViews)
    }
    let scrolls = scrollViews(host.view)
    if dense {
        try expect(size.height == 360 && scrolls.count == 1, "Dense fleet must have only one scroll owner")
        guard let scroll = scrolls.first, let document = scroll.documentView else {
            throw TestFailure(description: "Dense fleet has no scroll document")
        }
        let viewport = scroll.convert(scroll.bounds, to: host.view)
        try expect(viewport.minY >= 20 && viewport.maxY <= size.height - 20,
                   "Fleet viewport \(viewport) must leave room for pinned chrome")
        let clip = scroll.contentView
        let travel = document.bounds.height - clip.bounds.height
        try expect(travel > 100)
        for fraction in [0.25, 0.5, 1.0] {
            let target = CGPoint(x: 0, y: travel * fraction)
            clip.scroll(to: target)
            scroll.reflectScrolledClipView(clip)
            try expect(abs(clip.bounds.origin.y - target.y) <= 1 && scroll.convert(scroll.bounds, to: host.view) == viewport)
        }
    } else {
        try expect(size.height < 360 && scrolls.isEmpty, "Sparse popovers must fit their intrinsic content")
    }
}

@MainActor
private func statusItemBadge() throws {
    let app = NSApplication.shared
    let bar = NSStatusBar.system
    let item = bar.statusItem(withLength: 0)
    item.isVisible = false
    let before = app.dockTile.badgeLabel
    defer {
        app.dockTile.badgeLabel = before
        bar.removeStatusItem(item)
    }
    guard let button = item.button else { throw TestFailure(description: "Missing native status button") }
    for state in StatusItemPresentation.VisualState.allCases {
        let image = CitoStatusIcon.image(state)
        try expect(image.isTemplate && image.size == NSSize(width: 20, height: 20))
    }
    let attention = StatusItemPresentation(needsAttention: true, connectedHubCount: 1, connecting: true,
                                           personalInboxActive: true, paused: true, listeningAgentCount: 3,
                                           onlineCount: 7, pendingApprovals: 2, detachedHubs: ["work"])
    try expect(attention.visualState == .warning && attention.badgeText == nil && attention.dockBadgeLabel == nil)
    for clause in ["Connected to 1 Hub", "Connecting to Hubs", "Hub connection needs attention", "2 approvals pending",
                   "This Mac detached from work", "Inbox paused on some Hubs", "Personal inbox active",
                   "3 agents listening", "7 online across Hubs", "0 unread"] {
        try expect(attention.tooltip.contains(clause) && attention.accessibilityLabel.contains(clause), clause)
    }
    try expect(StatusItemPresentation(listeningAgentCount: 1).visualState == .active)
    try expect(StatusItemPresentation(unreadCount: 2, pendingApprovals: 1).visualState == .warning)
    try expect(StatusItemPresentation(paused: true, listeningAgentCount: 1).visualState == .warning)
    try expect(StatusItemPresentation(detachedHubs: ["work"]).visualState == .warning)
    for unread in [1, 99, 100, 200, 0, -1] {
        let presentation = StatusItemPresentation(needsAttention: unread == 100, unreadCount: unread)
        let badge = unread <= 0 ? nil : unread >= 100 ? "99+" : String(unread)
        try expect(presentation.visualState == (unread == 100 ? .warning : unread > 0 ? .active : .idle))
        try expect(presentation.badgeText == badge && presentation.dockBadgeLabel == badge)
        CitoStatusIcon.apply(presentation, to: item, dockTile: app.dockTile)
        try expect(app.dockTile.badgeLabel == badge && button.attributedTitle.string == (badge.map { " \($0)" } ?? ""))
        try expect(button.image === CitoStatusIcon.image(presentation.visualState) && button.toolTip == presentation.tooltip)
        try expect(button.accessibilityLabel() == presentation.accessibilityLabel)
        try expect(button.imagePosition == (badge == nil ? .imageOnly : .imageLeading))
        if badge != nil {
            let font = button.attributedTitle.attribute(.font, at: 0, effectiveRange: nil) as? NSFont
            try expect(font == .monospacedDigitSystemFont(ofSize: 12, weight: .semibold))
        }
    }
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
    try expect(window.isOpaque && window.backgroundColor == CitoPalette.canvas, "Managed windows use the opaque warm canvas")
    try expectContentSize(window, width: width, height: height)
}

@MainActor
private func expectContentSize(_ window: NSWindow, width: CGFloat, height: CGFloat) throws {
    // Check the frame used by initial placement before forcing the first layout.
    let initial = window.contentRect(forFrameRect: window.frame).size
    try expect(initial == NSSize(width: width, height: height), "Initial content rect: \(initial), expected at least \(width)×\(height)")
    guard let view = window.contentView else { throw TestFailure(description: "Missing hosted content") }
    view.layoutSubtreeIfNeeded()
    let laidOut = view.bounds.size
    try expect(laidOut == NSSize(width: width, height: height), "Laid-out content: \(laidOut), expected at least \(width)×\(height)")
    try expect(!window.isVisible, "Size checks must not show the window")
}
