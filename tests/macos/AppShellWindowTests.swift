import AppKit
import SwiftUI

@MainActor
func appShellWindowTests() -> [(String, @MainActor () throws -> Void)] {
    [
        ("Directory AppKit content size and floating stacking", {
            let shell = makeShell()
            let window = shell.window(for: .directory)
            guard let panel = window as? NSPanel else { throw TestFailure(description: "Directory must be a panel") }
            try expect(panel.level == .floating, "Directory must stack above normal windows")
            try expect(!panel.hidesOnDeactivate && panel.collectionBehavior == [.moveToActiveSpace, .fullScreenAuxiliary])
            try expectSurfaceSize(panel, width: 760, height: 510)
        }),
        ("Inbox AppKit content size", {
            let shell = makeShell()
            let window = shell.window(for: .inbox)
            try expect(window.level == .normal)
            try expectSurfaceSize(window, width: 840, height: 590)
        }),
        ("Settings AppKit content size", {
            let shell = makeShell()
            let window = shell.window(for: .settings)
            try expect(window.level == .normal)
            try expectSurfaceSize(window, width: 800, height: 600)
        }),
        ("Software Update fits the real hosted content in waiting and available states", updateSheetFit),
        ("C-relay template, status button, and Dock badge stay in sync", statusItemBadge)
    ]
}

@MainActor
func appShellWindowServerActivation() throws {
    let app = NSApplication.shared
    var result: Result<Void, Error>?
    Task { @MainActor in
        do {
            try await verifyAppShellWindowServerActivation(app)
            result = .success(())
        } catch { result = .failure(error) }
        app.stop(nil)
        // stop takes effect after AppKit processes another event.
        if let wake = NSEvent.otherEvent(with: .applicationDefined, location: .zero, modifierFlags: [],
                                         timestamp: 0, windowNumber: 0, context: nil, subtype: 0, data1: 0, data2: 0) {
            app.postEvent(wake, atStart: true)
        }
    }
    app.run()
    guard let result else { throw TestFailure(description: "AppKit stopped before the WindowServer check finished") }
    try result.get()
}

@MainActor
private func verifyAppShellWindowServerActivation(_ app: NSApplication) async throws {
    let originalPolicy = app.activationPolicy()
    let caller = NSWorkspace.shared.frontmostApplication
    let shell = AppShell(store: AppStore(writer: { _, _, _ in }))
    // Exercise the quit fence without letting the store's quit timeout exit the test process.
    shell.store.onExit = { _ in }
    let panel = shell.window(for: .directory)
    let normal = NSWindow(contentRect: .init(x: 0, y: 0, width: 480, height: 300),
                          styleMask: .titled, backing: .buffered, defer: false)
    normal.isReleasedWhenClosed = false
    defer {
        for surface in [ConfirmationRequest.Surface.directory, .inbox, .settings] {
            shell.window(for: surface).close()
        }
        normal.close()
        app.setActivationPolicy(originalPolicy)
        if caller?.processIdentifier != ProcessInfo.processInfo.processIdentifier {
            caller?.activate(options: [.activateIgnoringOtherApps])
        }
    }
    func nextTurn() async {
        await withCheckedContinuation { continuation in
            DispatchQueue.main.async { continuation.resume() }
        }
    }
    func windowServerIndex(_ window: NSWindow) -> Int? {
        let onScreen = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
            as? [[String: Any]]
        return onScreen?.firstIndex { $0[kCGWindowNumber as String] as? Int == window.windowNumber }
    }
    func waitForKey(_ window: NSWindow) async throws {
        let clock = ContinuousClock()
        let deadline = clock.now + .seconds(2)
        while !(app.isActive && window.isKeyWindow) && clock.now < deadline {
            try await Task.sleep(for: .milliseconds(10))
        }
        try expect(app.isActive && window.isKeyWindow,
                   "Expected key focus for \(window.title); app active: \(app.isActive), key: \(app.keyWindow?.title ?? "none")")
    }

    try expect(app.setActivationPolicy(.accessory))
    shell.show(.directory)
    normal.setFrame(NSRect(origin: panel.frame.origin, size: normal.frame.size), display: false)
    // Order this *after* the panel, so the panel wins by WindowServer level,
    // not because it was the last window to be ordered forward.
    normal.orderFrontRegardless()
    try await waitForKey(panel)
    guard let panelIndex = windowServerIndex(panel), let normalIndex = windowServerIndex(normal) else {
        throw TestFailure(description: "Both overlapping windows must appear in WindowServer's on-screen list")
    }
    try expect(panel.frame.intersects(normal.frame) && panelIndex < normalIndex)
    try expect(app.activationPolicy() == .regular)

    do {
        let confirmation = NSAlert()
        confirmation.messageText = "Confirm Directory action"
        confirmation.addButton(withTitle: "Cancel")
        confirmation.beginSheetModal(for: panel, completionHandler: nil)
        defer { panel.endSheet(confirmation.window, returnCode: .cancel) }
        shell.show(.directory)
        try await waitForKey(confirmation.window)
        guard let sheetIndex = windowServerIndex(confirmation.window), let parentIndex = windowServerIndex(panel) else {
            throw TestFailure(description: "Both the confirmation sheet and its panel must be on screen")
        }
        try expect(sheetIndex < parentIndex && !shell.windowShouldClose(panel))
    }

    for surface in [ConfirmationRequest.Surface.inbox, .settings] {
        let window = shell.window(for: surface)
        shell.show(surface)
        normal.makeKeyAndOrderFront(nil)
        try expect(!window.isKeyWindow, "Exercise a visible window that has not retained key focus")
        await nextTurn()
        try await waitForKey(window)
    }

    shell.show(.directory)
    panel.close()
    await nextTurn()
    try expect(!panel.isVisible, "Do not reopen a closed target in the deferred activation")

    shell.show(.directory)
    panel.orderOut(nil)
    await nextTurn()
    try expect(!panel.isVisible, "Do not show an ordered-out target in the deferred activation")

    shell.show(.directory)
    app.hide(nil)
    await nextTurn()
    try expect(app.isHidden && !app.isActive, "Do not reactivate an app explicitly hidden before the retry")
    app.unhide(nil)

    let inbox = shell.window(for: .inbox)
    shell.show(.directory)
    shell.show(.inbox)
    normal.makeKeyAndOrderFront(nil)
    // Observe the older request before the newer one can mask a focus steal.
    let keyChanges = KeyChanges()
    let observer = NotificationCenter.default.addObserver(forName: NSWindow.didBecomeKeyNotification,
                                                          object: panel, queue: .main) { _ in
        MainActor.assumeIsolated { keyChanges.count += 1 }
    }
    defer { NotificationCenter.default.removeObserver(observer) }
    await nextTurn()
    try await waitForKey(inbox)
    try expect(panel.isVisible && keyChanges.count == 0, "Never reactivate the superseded surface")

    shell.show(.directory)
    normal.makeKeyAndOrderFront(nil)
    let beforeQuit = keyChanges.count
    try expect(shell.applicationShouldTerminate(app) == .terminateLater)
    await nextTurn()
    try expect(panel.isVisible && normal.isKeyWindow && keyChanges.count == beforeQuit,
               "Do not take key focus during termination")
}

@MainActor
private final class KeyChanges { var count = 0 }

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
