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
    let inbox = shell.window(for: .inbox)
    let normal = NSWindow(contentRect: .init(x: 0, y: 0, width: 480, height: 300),
                          styleMask: .titled, backing: .buffered, defer: false)
    normal.isReleasedWhenClosed = false
    let observed = ActivationEvents()
    let center = NotificationCenter.default
    let key = center.addObserver(forName: NSWindow.didBecomeKeyNotification, object: nil, queue: .main) { note in
        MainActor.assumeIsolated {
            if let window = note.object as? NSWindow { observed.keys.append(ObjectIdentifier(window)) }
        }
    }
    let shown = center.addObserver(forName: NSPopover.didShowNotification, object: nil, queue: .main) { note in
        MainActor.assumeIsolated { observed.popover = note.object as? NSPopover }
    }
    let closed = center.addObserver(forName: NSPopover.didCloseNotification, object: nil, queue: .main) { _ in
        MainActor.assumeIsolated { observed.closed += 1 }
    }
    defer {
        [key, shown, closed].forEach(center.removeObserver)
        observed.popover?.close()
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
    func stacked(_ front: NSWindow, above back: NSWindow) -> Bool {
        let onScreen = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
            as? [[String: Any]] ?? []
        let ids = onScreen.compactMap { $0[kCGWindowNumber as String] as? Int }
        guard let a = ids.firstIndex(of: front.windowNumber), let b = ids.firstIndex(of: back.windowNumber) else { return false }
        return a < b
    }
    func wait(_ message: String, until condition: () -> Bool) async throws {
        let clock = ContinuousClock()
        let deadline = clock.now + .seconds(3)
        while !condition() && clock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
        try expect(condition(), "\(message); app active: \(app.isActive), key: \(app.keyWindow?.title ?? "none")")
    }
    func waitForKey(_ window: NSWindow, after transition: String = "opening") async throws {
        try await wait("Expected new key focus for \(window.title) after \(transition)") {
            app.isActive && app.keyWindow === window && window.isKeyWindow && observed.keys.contains(ObjectIdentifier(window))
        }
    }

    // Anchor the production transient popover to a fixture in this process,
    // not to the desktop's system status bar (which may be hidden or full).
    normal.center()
    normal.orderFrontRegardless()
    let anchor = NSView(frame: .init(x: 20, y: 210, width: 24, height: 20))
    normal.contentView?.addSubview(anchor)
    for surface in [ConfirmationRequest.Surface.directory, .inbox, .settings] {
        let target = shell.window(for: surface)
        if app.activationPolicy() != .accessory { try expect(app.setActivationPolicy(.accessory)) }
        try await wait("Expected accessory policy") { app.activationPolicy() == .accessory }
        // A process-local anchor stays enabled through the policy transition.
        normal.orderFrontRegardless()
        observed.popover = nil
        shell.togglePopover(relativeTo: anchor)
        try await wait("The transient popover did not open") { observed.popover?.isShown == true }
        let closeCount = observed.closed
        observed.keys.removeAll()
        shell.show(surface)
        try await wait("The transient popover did not close") { observed.closed > closeCount && observed.popover?.isShown == false }
        await nextTurn()
        try await waitForKey(target, after: "popover dismissal")
        try expect(app.activationPolicy() == .regular)
        target.close()
        await nextTurn()
    }

    observed.keys.removeAll()
    shell.show(.directory)
    normal.setFrame(NSRect(origin: panel.frame.origin, size: normal.frame.size), display: false)
    // Order this *after* the panel, so the panel wins by WindowServer level,
    // not because it was the last window to be ordered forward.
    normal.orderFrontRegardless()
    try await waitForKey(panel)
    try expect(panel.frame.intersects(normal.frame))
    try await wait("Directory must stack above the later-ordered normal window in WindowServer") { stacked(panel, above: normal) }
    try expect(app.activationPolicy() == .regular)

    do {
        let (alert, _, _) = AppShell.makeConfirmationAlert(.init(surface: .directory, title: "Confirm Directory action",
            detail: "The sheet takes key focus.", acceptTitle: "Confirm", defaultAction: .cancel, isCurrent: { true }, complete: { _ in }))
        let sheet = alert.window
        alert.beginSheetModal(for: panel, completionHandler: nil)
        defer { if sheet.sheetParent === panel { panel.endSheet(sheet, returnCode: .cancel) } }
        shell.show(.directory)
        try await waitForKey(sheet)
        try await wait("Confirmation sheet must stack above Directory in WindowServer") { stacked(sheet, above: panel) }
        try expect(!shell.windowShouldClose(panel))
        observed.keys.removeAll()
        panel.endSheet(sheet, returnCode: .cancel)
        shell.show(.inbox) // No wait or user click between sheet dismissal and Inbox activation.
        await nextTurn()
        try await waitForKey(inbox, after: "Directory sheet dismissal")
        try expect(panel.isVisible && inbox.level == .normal && panel.level == .floating)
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
    try await wait("Do not reactivate an app explicitly hidden before the retry") { app.isHidden && !app.isActive }
    app.unhide(nil)
    try await wait("Expected app to unhide") { !app.isHidden }

    shell.show(.directory)
    try await waitForKey(panel)
    observed.keys.removeAll()
    // Queue back-to-back requests without an artificial third window taking key focus.
    shell.show(.directory)
    shell.show(.inbox)
    await nextTurn()
    try await waitForKey(inbox, after: "superseding Directory")
    try expect(panel.isVisible && !observed.keys.contains(ObjectIdentifier(panel)), "Never reactivate the superseded surface")

    shell.show(.directory)
    normal.makeKeyAndOrderFront(nil)
    observed.keys.removeAll()
    try expect(shell.applicationShouldTerminate(app) == .terminateLater)
    await nextTurn()
    try expect(panel.isVisible && normal.isKeyWindow && !observed.keys.contains(ObjectIdentifier(panel)),
               "Do not take key focus during termination")
}

@MainActor
private final class ActivationEvents {
    var keys: [ObjectIdentifier] = []
    var popover: NSPopover?
    var closed = 0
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
