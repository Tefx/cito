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
func settingsScrollRestoration() async throws {
    struct Fixture: View {
        @ObservedObject var store: SettingsStore
        var body: some View {
            CitoSettingsPage {
                ForEach(0..<24) { row in Text("\(store.tab.rawValue) settings row \(row)").frame(height: 36) }
            }
            .id(store.tab)
            .environment(\.settingsScrollStore, store)
        }
    }
    let store = SettingsStore()
    let window = NSWindow(contentRect: .init(x: 0, y: 0, width: 420, height: 300), styleMask: .titled,
                          backing: .buffered, defer: true)
    let host = NSHostingController(rootView: Fixture(store: store))
    host.sizingOptions = []
    window.contentViewController = host
    defer { window.contentViewController = nil }
    func findScroll(_ view: NSView) -> NSScrollView? {
        if let scroll = view as? NSScrollView { return scroll }
        return view.subviews.lazy.compactMap(findScroll).first
    }
    func mountedScroll() async throws -> NSScrollView {
        host.view.layoutSubtreeIfNeeded()
        try await Task.sleep(for: .milliseconds(1))
        host.view.layoutSubtreeIfNeeded()
        guard let scroll = findScroll(host.view) else { throw TestFailure(description: "Missing native Settings scroll view") }
        return scroll
    }
    func scroll(_ view: NSScrollView, to y: CGFloat) {
        view.contentView.scroll(to: .init(x: 0, y: y))
        view.reflectScrolledClipView(view.contentView)
    }
    let apps = try await mountedScroll()
    scroll(apps, to: 200)
    guard let saved = store.scrollOrigin(for: .apps) else { throw TestFailure(description: "No scroll origin recorded from the native clip view") }
    try expect(saved.y == 200)
    store.open(tab: .channels)
    let channels = try await mountedScroll()
    scroll(channels, to: 350)
    try expect(store.scrollOrigin(for: .channels)?.y == 350 && store.scrollOrigin(for: .apps) == saved)
    store.open(tab: .apps)
    let restored = try await mountedScroll()
    try expect(restored.contentView.bounds.origin == saved, "The remounted Apps scroll view must restore its own previous position")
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
    let window = NSWindow(contentViewController: host)
    defer { window.contentViewController = nil }
    window.setContentSize(AppShell.popoverContentSize(host, visibleHeight: 388))
    host.view.layoutSubtreeIfNeeded()
    // The persistent scroll view measures its fleet once mounted. Repeat the
    // shell's post-layout sizing pass before asserting the sparse height.
    _ = RunLoop.main.run(mode: .default, before: Date())
    let size = AppShell.popoverContentSize(host, visibleHeight: 388)
    try expect(size.width == 360 && size.height <= 360)
    window.setContentSize(size)
    host.view.layoutSubtreeIfNeeded()
    func scrollViews(_ view: NSView) -> [NSScrollView] {
        if let scroll = view as? NSScrollView { return [scroll] }
        return view.subviews.flatMap(scrollViews)
    }
    let scrolls = scrollViews(host.view)
    try expect(scrolls.count == 1, "The fleet must keep exactly one scroll owner at every height")
    if dense {
        try expect(size.height == 360, "Dense fleet must reach the popover height cap")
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
        try expect(size.height < 360, "Sparse popovers must fit their intrinsic content")
        let scroll = scrolls[0]
        guard let document = scroll.documentView else { throw TestFailure(description: "Sparse fleet has no scroll document") }
        try expect(document.bounds.height <= scroll.contentView.bounds.height + 1, "Sparse fleet must not need to scroll")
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
                   "3 agents listening", "7 online across Hubs", "Unread count unavailable"] {
        try expect(attention.tooltip.contains(clause) && attention.accessibilityLabel.contains(clause), clause)
    }
    try expect(attention.unreadCount == nil && StatusItemPresentation(unreadCount: 0).tooltip.contains("0 unread"))
    try expect(StatusItemPresentation(listeningAgentCount: 1).visualState == .active)
    try expect(StatusItemPresentation(unreadCount: 2, pendingApprovals: 1).visualState == .warning)
    try expect(StatusItemPresentation(paused: true, listeningAgentCount: 1).visualState == .warning)
    try expect(StatusItemPresentation(detachedHubs: ["work"]).visualState == .warning)
    let initial = StatusItemPresentation(connectedHubCount: 1, unreadCount: 2)
    let changedTooltip = StatusItemPresentation(connectedHubCount: 2, unreadCount: 2)
    CitoStatusIcon.apply(initial, to: item, dockTile: app.dockTile)
    // A collateral rewrite would replace these independently owned values.
    let originalImage = NSImage(size: .init(width: 20, height: 20))
    button.image = originalImage
    button.title = "Existing badge"
    app.dockTile.badgeLabel = "Existing Dock badge"
    CitoStatusIcon.apply(changedTooltip, to: item, dockTile: app.dockTile, previous: initial)
    try expect(button.image === originalImage && button.title == "Existing badge" && app.dockTile.badgeLabel == "Existing Dock badge")
    try expect(button.toolTip == changedTooltip.tooltip)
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
