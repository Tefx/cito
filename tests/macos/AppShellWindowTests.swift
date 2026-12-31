import AppKit
import Combine
import Darwin
import SwiftUI

@MainActor
func appShellWindowTests() -> [(String, @MainActor () throws -> Void)] {
    [
        ("Directory AppKit content size and floating stacking", {
            let shell = makeShell()
            let window = shell.window(for: .directory)
            guard let panel = window as? NSPanel else { throw TestFailure(description: "Directory must be a panel") }
            try expect(panel.level == .floating, "Directory must stack above normal windows")
            try expect(panel.styleMask.contains(.miniaturizable), "Directory must offer native minimization")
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
        ("Lifecycle stdio requires a live reopen deadline and distinguishes Quit acceptance from EOF", lifecycleStdio),
        ("Lifecycle tracks final Channel receipts, typed identity, and restart handover", lifecycleReceipts),
        ("Shortcut codec preserves the native label without changing the physical chord", shortcutReadback),
        ("First run opens Agent Apps once after definitive inspection, without taking over explicit navigation", firstRunAgentApps),
        ("Software Update fits the real hosted content in waiting and available states", updateSheetFit),
        ("Software Update explains unmanaged installs from daemon state", unmanagedUpdateDetail),
        ("How Cito Works fits a small screen without scrolling in Light and Dark", howCitoWorksFit),
        ("C-relay template, status button, and Dock badge stay in sync", statusItemBadge)
    ]
}

@MainActor
private func lifecycleStdio() throws {
    let input = Pipe(), output = Pipe()
    let app = AppStore(transport: Transport(output: output.fileHandleForWriting))
    var activations = 0
    var exits: [Bool] = []
    app.onReopen = { _ in activations += 1 }
    app.onExit = { exits.append($0) }
    app.start(fd: input.fileHandleForReading.fileDescriptor)
    defer { try? input.fileHandleForWriting.close() }

    func send(_ fields: [String: Any]) throws {
        var data = try JSONSerialization.data(withJSONObject: fields)
        data.append(10)
        try input.fileHandleForWriting.write(contentsOf: data)
    }
    func receive() throws -> [String: Any] {
        let reader = output.fileHandleForReading
        var descriptor = pollfd(fd: reader.fileDescriptor, events: Int16(POLLIN), revents: 0)
        guard poll(&descriptor, 1, 1_000) == 1,
              let object = try JSONSerialization.jsonObject(with: reader.availableData) as? [String: Any] else {
            throw TestFailure(description: "Missing outbound lifecycle frame")
        }
        return object
    }
    func runUntil(_ check: () -> Bool) throws {
        let deadline = Date() + 1
        while !check(), Date() < deadline { _ = RunLoop.main.run(mode: .default, before: min(deadline, Date() + 0.01)) }
        try expect(check(), "Lifecycle frame did not settle")
    }

    try send(["op": "reopen_ui", "reopen_id": "expired", "ui_generation": 7, "deadline_uptime_ns": DispatchTime.now().uptimeNanoseconds])
    try send(["op": "reopen_ui", "reopen_id": "current", "request_id": 9, "ui_generation": 7,
              "deadline_uptime_ns": (DispatchTime.now() + .seconds(1)).uptimeNanoseconds])
    try runUntil { activations == 1 }
    let ack = try receive()
    try expect(ack["op"] as? String == "reopen_ack" && ack["reopen_id"] as? String == "current" && ack["ui_generation"] as? Int == 7)

    app.quit()
    let rejected = try receive()
    guard let rejectedID = rejected["request_id"] as? String else { throw TestFailure(description: "Quit must carry a request ID") }
    try send(["op": "error", "source_op": "quit", "request_id": rejectedID, "ok": false, "error": "Test refusal"])
    try runUntil { app.alert?.detail.contains("Test refusal") == true }
    try expect(exits.isEmpty)

    app.quit()
    let quit = try receive()
    guard let id = quit["request_id"] as? String, let deadline = quit["deadline_uptime_ns"] as? UInt64 else {
        throw TestFailure(description: "Quit must carry its request ID and monotonic deadline")
    }
    try expect(id != rejectedID && deadline > DispatchTime.now().uptimeNanoseconds)
    try send(["op": "state", "operation": "quit", "request_id": id, "ui_generation": 7,
              "deadline_uptime_ns": deadline, "ok": true, "quit_status": "accepted"])
    try send(["op": "state", "unread_count": 2])
    try runUntil { app.unreadCount == 2 }
    try expect(exits.isEmpty && !app.emit(.init(.openMenu)), "Acceptance alone must not exit or reopen the request gate")
    try input.fileHandleForWriting.close()
    try runUntil { exits == [true] }
}

@MainActor
private func lifecycleReceipts() throws {
    var clock = Date()
    var lastRequestID: String?
    let app = AppStore(now: { clock }, writer: { request, _, _ in lastRequestID = request.requestID })
    func receive(_ fields: [String: Any]) throws { app.receive(try decode(IncomingFrame.Envelope.self, fields)) }
    try receive(["op": "state", "unread_count": 3])
    try receive(["op": "state", "request_id": 9, "unread_count": 0])
    try receive(["op": "error", "request_id": 9, "error": "Not a passive alert"])
    try expect(app.unreadCount == 3 && app.alert == nil)

    let authority: [String: Any] = ["hub": "work", "endpoint": "https://work.example.com", "auth_mode": "none",
        "epoch": 7, "principal_id": "alice", "instance": "slot"]
    let hubs: [[String: Any]] = [["name": "work", "url": "https://work.example.com", "enabled": true, "is_default": true,
        "status": "connected", "auth_mode": "none", "action_authority": authority]]
    try receive(["op": "state", "hubs": hubs, "listeners": []])
    let settings = app.settings
    settings.open(tab: .channels, hub: "work")
    guard let open = lastRequestID else { throw TestFailure(description: "Missing Open Settings request") }
    let channel: [String: Any] = ["id": "inbox", "display_name": "Inbox", "sf_symbol": "tray", "tint": "teal",
        "enabled": false, "configured": false, "status": "hub_ready", "detail": "", "hub_provided": true, "hub_ready": true,
        "fields": [], "can_test": true, "can_pair": true, "channel_authority": authority, "channel_binding_revision": "binding"]
    try receive(["op": "settings", "request_id": open, "source_op": "open_settings", "hub": "work", "ok": true,
        "settings": ["apps": [], "hubs": hubs, "launch_at_login": false, "settings_hub": "work", "channels": [channel],
                     "channel_inventory_status": "current", "host_hub": ["enabled": false, "running": false, "port": 4310,
                        "endpoint_url": "", "token": "", "invite_command": ""]] as [String: Any]])
    guard let displayed = settings.channels(.personal).first else { throw TestFailure(description: "Missing reviewed Channel") }
    let target = SettingsStore.ChannelTarget(hub: "work", channel: "inbox")
    for (intent, op, preview, payload) in [(SettingsStore.ChannelAction.pair, OutboundOp.channelPair, "pair_code", "code"),
                                            (.test, .channelTest, "channel_test_result", "detail")] {
        settings.actOnChannel(intent, scope: .personal, displayed: displayed)
        guard let id = lastRequestID, app.isPending(id) else { throw TestFailure(description: "Missing Channel waiter") }
        var reply: [String: Any] = ["request_id": id, "hub": "work", "channel_id": "inbox", "scope": "user",
            "receipt_authority": authority, "op": preview, "source_op": op.rawValue, "ok": intent == .pair]
        reply[payload] = 42 // A broken preview cannot consume the final Settings receipt.
        try receive(reply)
        try expect(app.isPending(id) && settings.pendingActionByChannel[target] == intent)
        reply[payload] = "Preview"
        try receive(reply)
        try expect(app.isPending(id) && settings.pendingActionByChannel[target] == intent)
        if intent == .pair { try expect(settings.pairCodeByChannel[target]?.code == "Preview") }
        else { try expect(settings.testResultByChannel[target]?.outcome == .rejected) }
        reply["op"] = "settings"
        reply["request_id"] = 9
        try receive(reply)
        try expect(app.isPending(id))
        reply["request_id"] = id
        try receive(reply)
        try expect(!app.isPending(id) && settings.pendingActionByChannel[target] == nil)
    }

    let stage: [String: Any] = ["install_ownership": "standalone_managed", "state": "available", "current_version": "0.39.0",
        "latest_version": "0.39.1", "major_jump": false, "progress": "staged"]
    try expect(app.edit(.composer, text: "Unsaved"))
    try receive(["op": "state", "update": stage.merging(["restart_status": "awaiting_confirmation", "restart_request": "restart"]) { _, new in new }])
    guard let review = app.confirmation else { throw TestFailure(description: "Unsaved draft must require review") }
    app.resolveConfirmation(review.id, accepted: true)
    try receive(["op": "state", "request_id": "restart", "source_op": "confirm_staged_restart", "committed": true, "ok": true,
                 "update": stage.merging(["restart_status": "confirmed"]) { _, new in new }])
    clock += 600
    app.expireRestart()
    try expect(app.draftEditFenceActive && !app.edit(.composer, text: "New"))
    try receive(["op": "state", "update": stage.merging(["restart_status": "recovered", "progress": "idle"]) { _, new in new }])
    try expect(!app.draftEditFenceActive && app.drafts[.composer]?.text.wrappedValue == "Unsaved")
}

@MainActor
private func shortcutReadback() throws {
    let chord = try GlobalHotKey.Binding(keyCode: 10, modifiers: 2048, keyLabel: "É")
    let preference = GlobalHotKey.Preference.custom(chord)
    guard let fields = preference.wireValue as? [String: Any] else { throw TestFailure(description: "Custom shortcut must carry chord coordinates") }
    let readback = try decode(GlobalHotKey.Preference.self, fields)
    try expect(readback == preference && readback.title == "⌥É" && readback.binding?.keyCode == 10 && readback.binding?.modifiers == 2048)
    let stored = try JSONDecoder().decode(GlobalHotKey.Binding.self, from: JSONEncoder().encode(chord))
    try expect(stored == chord)
    let legacy = try decode(GlobalHotKey.Preference.self, ["key_code": 10, "modifiers": 2048])
    try expect(legacy.binding?.keyLabel == nil && legacy.binding?.keyCode == 10 && legacy.binding?.modifiers == 2048)
    for invalid: [String: Any] in [["key_code": 65_536, "modifiers": 2048], ["key_code": 10, "modifiers": 0],
                                 ["key_code": 10, "modifiers": 256, "key_label": "K"],
                                 ["key_code": 10, "modifiers": 2048, "key_label": NSNull()]] {
        try expect((try? decode(GlobalHotKey.Preference.self, invalid)) == nil)
    }
}

@MainActor
private func firstRunAgentApps() throws {
    let name = "cito-first-run-tests-\(UUID().uuidString)"
    guard let defaults = UserDefaults(suiteName: name) else {
        throw TestFailure(description: "First-run test preferences unavailable")
    }
    defer { defaults.removePersistentDomain(forName: name) }
    func inspect(_ shell: AppShell, status: String, configured: Bool?) throws {
        var row: [String: Any] = ["id": "agent", "display_name": "Agent", "tier": "stable",
                                  "status": status, "detail": "", "paths": []]
        row["configured"] = configured
        let settings: [String: Any] = ["apps": [row], "hubs": [], "launch_at_login": false,
            "host_hub": ["enabled": false, "running": false, "port": 4291, "endpoint_url": "", "token": "", "invite_command": ""]]
        shell.store.receive(try decode(IncomingFrame.Envelope.self, ["op": "settings", "settings": settings]))
    }
    _ = NSApplication.shared
    let shell = AppShell(store: AppStore(writer: { _, _, _ in }))
    let window = shell.window(for: .settings)
    shell.store.loadLocalPreferences(defaults)
    let originalPolicy = NSApp.activationPolicy()
    defer { window.close(); NSApp.setActivationPolicy(originalPolicy) }
    try inspect(shell, status: "checking", configured: nil)
    try expect(!window.isVisible)
    try inspect(shell, status: "error", configured: nil)
    try expect(!window.isVisible)
    try inspect(shell, status: "not_configured", configured: false)
    try expect(window.isVisible && shell.store.settings.tab == .apps)
    window.close()
    try inspect(shell, status: "not_configured", configured: false)
    try expect(!window.isVisible)

    let next = makeShell()
    next.store.loadLocalPreferences(defaults)
    try inspect(next, status: "not_configured", configured: false)
    try expect(!next.window(for: .settings).isVisible)
    let configured = makeShell()
    try inspect(configured, status: "repair_needed", configured: false)
    try inspect(configured, status: "not_configured", configured: false)
    try expect(!configured.window(for: .settings).isVisible, "Repair-needed is already configured; disconnect isn't first launch")
    let navigated = makeShell()
    navigated.store.settings.open(tab: .hubs)
    try inspect(navigated, status: "not_configured", configured: false)
    try expect(!navigated.window(for: .settings).isVisible && navigated.store.settings.tab == .hubs)
}

@MainActor
func appShellWindowServerActivation() throws {
    let lockPath = "/tmp/cito-native-test-desktop-\(geteuid()).lock"
    let lock = open(lockPath, O_CREAT | O_RDWR | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC, 0o600)
    try expect(lock >= 0, "Cannot open the cross-process desktop test lock")
    defer { close(lock) }
    try expect(flock(lock, LOCK_EX | LOCK_NB) == 0, "Desktop test lock is unavailable; yielding the desktop")
    var held = stat(), current = stat()
    try expect(fstat(lock, &held) == 0 && lstat(lockPath, &current) == 0 &&
               held.st_mode & S_IFMT == S_IFREG && held.st_dev == current.st_dev && held.st_ino == current.st_ino,
               "The desktop lock path changed; yielding the desktop")
    try requireUnlockedDesktop()
    let app = NSApplication.shared
    var result: Result<Void, Error>?
    Task { @MainActor in
        do {
            // Preserve the shell case's cold WindowServer startup assumptions.
            try await verifyAppShellWindowServerActivation(app)
            // Keep the named-pasteboard case under the same desktop lock.
            try requireUnlockedDesktop()
            try await readerSelectionCopyGate()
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

private func requireUnlockedDesktop() throws {
    guard let session = CGSessionCopyCurrentDictionary() as? [String: Any],
          session[kCGSessionOnConsoleKey as String] as? Bool == true,
          session[kCGSessionLoginDoneKey as String] as? Bool == true,
          session["CGSSessionScreenIsLocked"] as? Bool != true else {
        throw TestFailure(description: "Desktop is locked or unavailable; yielding the desktop")
    }
}

@MainActor
private func verifyAppShellWindowServerActivation(_ app: NSApplication) async throws {
    let originalPolicy = app.activationPolicy()
    let caller = NSWorkspace.shared.frontmostApplication
    let ownPID = ProcessInfo.processInfo.processIdentifier
    var writes = 0
    let shell = AppShell(store: AppStore(writer: { _, _, _ in writes += 1 }))
    // Exercise the quit fence without letting the store's quit timeout exit the test process.
    shell.store.onExit = { _ in }
    let panel = shell.window(for: .directory)
    let inbox = shell.window(for: .inbox)
    let settings = shell.window(for: .settings)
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
    let willShow = center.addObserver(forName: NSPopover.willShowNotification, object: nil, queue: .main) { note in
        MainActor.assumeIsolated { observed.initialPopoverSize = (note.object as? NSPopover)?.contentSize }
    }
    let shown = center.addObserver(forName: NSPopover.didShowNotification, object: nil, queue: .main) { note in
        MainActor.assumeIsolated { observed.popover = note.object as? NSPopover }
    }
    let closed = center.addObserver(forName: NSPopover.didCloseNotification, object: nil, queue: .main) { _ in
        MainActor.assumeIsolated { observed.closed += 1 }
    }
    let restoredInbox = center.addObserver(forName: NSWindow.didDeminiaturizeNotification, object: inbox, queue: .main) { _ in
        MainActor.assumeIsolated { observed.inboxRestorations += 1 }
    }
    defer {
        [key, willShow, shown, closed, restoredInbox].forEach(center.removeObserver)
        observed.popover?.close()
        for surface in [ConfirmationRequest.Surface.directory, .inbox, .settings] {
            shell.window(for: surface).close()
        }
        normal.close()
        app.setActivationPolicy(originalPolicy)
        if (try? requireUnlockedDesktop()) != nil, NSWorkspace.shared.frontmostApplication?.processIdentifier == ownPID,
           let caller, caller.processIdentifier != ownPID {
            caller.activate(options: [.activateIgnoringOtherApps])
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
    func wait(_ message: @autoclosure () -> String, timeout: Duration = .seconds(3), until condition: () throws -> Bool) async throws {
        let clock = ContinuousClock()
        let deadline = clock.now + timeout
        while true {
            try requireUnlockedDesktop()
            if let front = NSWorkspace.shared.frontmostApplication?.processIdentifier,
               front != ownPID, front != caller?.processIdentifier {
                throw TestFailure(description: "Another app took the foreground; yielding the desktop")
            }
            if try condition() { return }
            if clock.now >= deadline { break }
            try await Task.sleep(for: .milliseconds(10))
        }
        throw TestFailure(description: "\(message()); app active: \(app.isActive), key: \(app.keyWindow?.title ?? "none")")
    }
    func waitForKey(_ window: NSWindow, after transition: String = "opening") async throws {
        try await wait("Expected new key focus for \(window.title) after \(transition)") {
            app.isActive && app.keyWindow === window && window.isKeyWindow && observed.keys.contains(ObjectIdentifier(window))
        }
    }

    // Run before the other scenarios can leave a window visible or animating.
    do {
        let store = shell.store
        let native = StatusItemObservation()
        defer { native.restore() }
        // Observe emitted values and render them directly. The launch-installed
        // AppShell subscription is intentionally not part of this test.
        var presentations: [StatusItemPresentation] = []
        let status = store.$statusItemPresentation.dropFirst().sink { presentation in
            presentations.append(presentation)
            CitoStatusIcon.apply(presentation, to: native.item, dockTile: app.dockTile)
        }
        var samples: [Date] = []
        let clock = store.$approvalClock.dropFirst().sink { samples.append($0) }
        defer { status.cancel(); clock.cancel() }
        store.receive(try decode(IncomingFrame.Envelope.self, [
            "op": "state", "hubs": [storeHub("work")], "listeners": [], "unread_count": 0,
            "pending_approvals": [storeApproval(id: "offer", hub: "work", expiresAt: Date() + 5)]
        ]))
        guard let offer = store.pendingApprovals.first, let warning = presentations.last else {
            throw TestFailure(description: "The approval fixture must publish a pending offer")
        }
        let expiry = offer.settlement.expiresAt
        try expect(warning.visualState == .warning && warning.tooltip.contains("1 approval pending"))
        try native.expectPresentation(warning)

        shell.show(.directory)
        try await waitForKey(panel)
        try await wait("Directory must be visible to the WindowServer before closing") { panel.occlusionState.contains(.visible) }
        let visibleSamples = samples.count
        try await wait("A visible Directory must publish a countdown tick") { samples.count > visibleSamples }
        try expect(app.activationPolicy() == .regular && panel.occlusionState.contains(.visible))
        panel.close()
        await nextTurn()
        let windows = [panel, inbox, settings, normal]
        func allHidden() -> Bool {
            windows.allSatisfy { !$0.isVisible && !$0.isMiniaturized && $0.attachedSheet == nil } && observed.popover?.isShown != true
        }
        try await wait("Closing Directory must hide the last surface and restore accessory policy; " +
                       "visible: \(windows.filter(\.isVisible).map(\.title)), " +
                       "minimized: \(windows.filter(\.isMiniaturized).map(\.title)), policy: \(app.activationPolicy())") {
            allHidden() && app.activationPolicy() == .accessory && app.keyWindow == nil
        }
        let hiddenAt = Date()
        let hiddenSamples = samples.count, hiddenPresentations = presentations.count, hiddenWrites = writes
        let foreground = NSWorkspace.shared.frontmostApplication?.processIdentifier
        let wasActive = app.isActive
        observed.keys.removeAll()
        try expect(expiry.timeIntervalSince(hiddenAt) > 2 && presentations.last == warning,
                   "Directory must close with more than two seconds of pending approval time remaining")
        try await wait("A hidden approval must expire without a fresh snapshot", timeout: .seconds(6)) {
            try expect(allHidden() && app.keyWindow == nil && observed.keys.isEmpty &&
                       (!app.isActive || wasActive) && NSWorkspace.shared.frontmostApplication?.processIdentifier == foreground,
                       "An approval expiry must not show or focus a surface or change the foreground app")
            try expect(writes == hiddenWrites, "Hidden expiry must not send any request")
            let newSamples = samples.dropFirst(hiddenSamples)
            try expect(newSamples.count <= 1 && newSamples.allSatisfy { $0 >= expiry },
                       "Hidden countdown published before expiry or more than once: \(newSamples.map { $0.timeIntervalSince(expiry) }) seconds relative to expiry")
            return presentations.count > hiddenPresentations
        }
        guard let settled = presentations.last, let expiredAt = samples.last else {
            throw TestFailure(description: "No published clock or presentation at hidden expiry")
        }
        try expect(samples.count == hiddenSamples + 1 && presentations.count == hiddenPresentations + 1 &&
                   settled.visualState == .idle && !settled.tooltip.contains("approval") && store.pendingApprovals.isEmpty &&
                   store.approvals.offers == [offer], "The clock alone must settle the published warning; the offer stays in the snapshot")
        try native.expectPresentation(settled)
        print(String(format: "PASS native close → hidden approval expiry: %.3f s hidden, clock %.3f s after expiry, one hidden clock sample, no writes or focus change",
                     expiredAt.timeIntervalSince(hiddenAt), expiredAt.timeIntervalSince(expiry)))
    }

    // Anchor the production transient popover to a fixture in this process,
    // not to the desktop's system status bar (which may be hidden or full).
    normal.center()
    normal.orderFrontRegardless()
    let anchor = NSView(frame: .init(x: 20, y: 210, width: 24, height: 20))
    normal.contentView?.addSubview(anchor)
    do {
        let frame = try JSONDecoder().decode(IncomingFrame.Envelope.self, from: Data("""
            {"op":"state","status":"ready","hubs":[{"name":"work","url":"https://hub.example.com","enabled":true,
             "is_default":true,"status":"connected","auth_mode":"none"}],"listeners":[],"fleet":[{
             "hub":"work","listener_id":"review","scoped_id":"work:review","host_id":"desktop","host_name":"Desktop","harness":"agent",
             "session_id":"review","listen_mode":"manual","display_address":"@alice/review","availability":"ACTIVE",
             "attachments":[],"is_local":true,"is_self_principal":true,"can_pin":false,"can_rename":false,"can_stop":false,
             "can_set_scope":false,"can_message":true}]}
            """.utf8))
        shell.store.receive(frame)
        let menu = shell.store.menu
        try expect(menu.expandedDevices.contains(.thisMac), "A local row must be expanded before the resize test")
        if !menu.availableExpanded { menu.toggleAvailable() }
        shell.togglePopover(relativeTo: anchor)
        guard let initial = observed.initialPopoverSize else { throw TestFailure(description: "No Frame-0 popover size") }
        try await wait("The sized popover did not open") { observed.popover?.isShown == true }
        guard let popover = observed.popover, let screen = normal.screen,
              let host = popover.contentViewController as? NSHostingController<MenuPopoverView> else {
            throw TestFailure(description: "No hosted popover or anchor screen")
        }
        let visibleHeight = screen.visibleFrame.height
        try expect(initial.height < visibleHeight - 28 - 80 && initial == popover.contentSize,
                   "The first frame must already use the sparse fitted height (initial: \(initial), current: \(popover.contentSize), visible height: \(visibleHeight))")
        func checkImmediateHeight() throws -> CGFloat {
            // Flush the native layout in this turn; do not spin the run loop or wait on a timer.
            host.view.layoutSubtreeIfNeeded()
            let fitted = AppShell.popoverContentSize(host, visibleHeight: visibleHeight)
            try expect(popover.contentSize == fitted && abs(host.view.bounds.height - fitted.height) <= 1,
                       "The popover and hosted content must settle in the same layout pass (\(popover.contentSize), \(host.view.bounds.size), \(fitted))")
            return fitted.height
        }
        try expect(try checkImmediateHeight() == initial.height)
        menu.toggleDevice(.thisMac)
        let foldedHost = try checkImmediateHeight()
        try expect(abs(initial.height - foldedHost - 38) <= 1, "Collapsing a one-row host removes one 38pt row")
        menu.toggleAvailable()
        try expect(try checkImmediateHeight() < foldedHost, "Available on This Mac collapses immediately")
        menu.toggleDevice(.thisMac)
        menu.toggleAvailable()
        try expect(try checkImmediateHeight() == initial.height, "Re-expansion restores the original content height")
        popover.close()
    }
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
        if surface == .settings {
            shell.openHowCitoWorks()
            guard let guide = target.attachedSheet else { throw TestFailure(description: "Overview must be modal to Settings") }
            defer { if guide.sheetParent === target { target.endSheet(guide) } }
            try await waitForKey(guide)
            try expect(!shell.windowShouldClose(target))
            try expect(!guide.preventsApplicationTerminationWhenModal, "The attached Guide must allow native Quit")
            target.endSheet(guide)
            await nextTurn()
            try await waitForKey(target, after: "overview dismissal")
        }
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

    panel.close()
    shell.show(.settings)
    shell.show(.inbox)
    try await waitForKey(inbox)
    inbox.miniaturize(nil)
    try await wait("Inbox must be minimized") { inbox.isMiniaturized }
    observed.keys.removeAll()
    func reopenWhileDismissing(_ guide: NSWindow, expire: Bool) throws {
        settings.endSheet(guide)
        let deadline = DispatchTime.now() + (expire ? .milliseconds(100) : .seconds(3))
        shell.store.onReopen(deadline)
        try expect(DispatchTime.now() < deadline && inbox.isMiniaturized,
                   "Reopen must be live at admission and must not immediately restore Inbox during sheet dismissal")
        // No event-loop turn can run the deferred dismissal callback until
        // after the negative case has crossed its actual monotonic deadline.
        var now = DispatchTime.now()
        while expire && now < deadline {
            Thread.sleep(forTimeInterval: Double(deadline.uptimeNanoseconds - now.uptimeNanoseconds) / 1e9)
            now = .now()
        }
    }
    for expire in [true, false] {
        try expect(inbox.isMiniaturized, "Inbox must remain minimized until a still-live Reopen is released")
        shell.show(.settings)
        // Miniaturizing Inbox can already have handed key focus to Settings.
        try await wait("Settings must be key before opening Overview") { app.isActive && settings.isKeyWindow }
        shell.openHowCitoWorks()
        guard let guide = settings.attachedSheet else { throw TestFailure(description: "Overview must attach before testing deferred Reopen") }
        defer { if guide.sheetParent === settings { settings.endSheet(guide) } }
        try await waitForKey(guide)
        observed.keys.removeAll()
        try reopenWhileDismissing(guide, expire: expire)
        await nextTurn()
        if expire {
            try await waitForKey(settings, after: "dismissing Overview with an expired Reopen")
            try expect(inbox.isMiniaturized && !observed.keys.contains(ObjectIdentifier(inbox)),
                       "An expired deferred Reopen must not restore Inbox or make it key")
        } else {
            try await waitForKey(inbox, after: "dismissing Overview with a still-live Reopen")
            try expect(!inbox.isMiniaturized)
        }
    }
    print("PASS sheet-deferred Reopen expiry and live control")

    shell.show(.settings)
    try await waitForKey(settings)
    observed.keys.removeAll()
    // The mounted Settings view handles this navigation and invokes the same
    // sheet-opening action as the footer. This does not synthesize a click.
    let preferenceTab = shell.store.settings.tab
    shell.store.settings.open(tab: .updates)
    try await wait("Updates did not attach its sheet to Settings") { settings.attachedSheet != nil }
    guard let updates = settings.attachedSheet else { throw TestFailure(description: "Software Update sheet disappeared") }
    do {
        defer { if updates.sheetParent === settings { settings.endSheet(updates) } }
        try await waitForKey(updates, after: "navigating to Updates")
        try expect(updates.contentViewController is NSHostingController<UpdateSheetView> &&
                   shell.store.settings.tab == preferenceTab && shell.store.settings.diagnosticOwner.sheet == .updates &&
                   !shell.windowShouldClose(settings))
        observed.keys.removeAll()
        settings.endSheet(updates)
        try await wait("Dismissing Software Update did not settle its Settings diagnostic owner") {
            settings.attachedSheet == nil && shell.store.settings.diagnosticOwner.sheet == nil
        }
        try await waitForKey(settings, after: "dismissing Software Update")
    }
    print("PASS mounted Settings Updates navigation and native dismissal")

    try await wait("The earlier Inbox restore must finish before minimizing it again") { observed.inboxRestorations == 1 }
    shell.show(.inbox)
    try await waitForKey(inbox)
    inbox.miniaturize(nil)
    try await wait("Inbox must be minimized") { inbox.isMiniaturized }
    observed.keys.removeAll()
    _ = shell.applicationShouldHandleReopen(app, hasVisibleWindows: true)
    try await waitForKey(inbox, after: "reopen of minimized Inbox")
    try expect(!inbox.isMiniaturized)
    try await wait("Inbox deminiaturization must settle before the Quit focus test") { observed.inboxRestorations == 2 }
    inbox.close()
    await nextTurn()

    shell.show(.directory)
    normal.makeKeyAndOrderFront(nil)
    normal.makeMain()
    try expect(app.keyWindow === normal && normal.isKeyWindow, "The fixture must have key focus before Quit")
    observed.keys.removeAll()
    try expect(shell.applicationShouldTerminate(app) == .terminateLater)
    await nextTurn()
    try expect(panel.isVisible && normal.isKeyWindow && !observed.keys.contains(ObjectIdentifier(panel)),
               "Do not take key focus during termination; Directory visible: \(panel.isVisible), fixture key: \(normal.isKeyWindow), Directory became key: \(observed.keys.contains(ObjectIdentifier(panel)))")
}

@MainActor
private final class ActivationEvents {
    var keys: [ObjectIdentifier] = []
    var popover: NSPopover?
    var initialPopoverSize: NSSize?
    var closed = 0
    var inboxRestorations = 0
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
    let size = AppShell.popoverContentSize(host, visibleHeight: 388)
    try expect(size.width == 360 && size.height <= 360)
    window.setContentSize(size)
    host.view.layoutSubtreeIfNeeded()
    try expect(AppShell.popoverContentSize(host, visibleHeight: 388) == size, "First measure must match the mounted content")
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
        try expect(size.height < 280, "Frame 0 must fit a sparse popover well below the screen cap, got \(size)")
        let scroll = scrolls[0]
        guard let document = scroll.documentView else { throw TestFailure(description: "Sparse fleet has no scroll document") }
        try expect(document.bounds.height <= scroll.contentView.bounds.height + 1, "Sparse fleet must not need to scroll")
    }
}

@MainActor
private func unmanagedUpdateDetail() throws {
    let shell = makeShell()
    let update = UpdateSheetView(store: shell.store.settings, app: shell.store, close: {})
    let fallback = "This copy cannot install updates automatically. Download the latest release from GitHub Releases."
    let reasons: [(String?, String)] = [
        ("unsigned_or_dev_build", "This development or test copy isn’t signed for automatic updates. Install an official release or use Homebrew to update automatically."),
        ("outside_applications", "Move Cito.app to Applications to enable automatic updates."),
        (nil, fallback), ("future_reason", fallback)
    ]
    for (reason, detail) in reasons {
        var payload: [String: Any] = ["current_version": "0.34.1", "state": "unmanaged", "install_ownership": "unmanaged",
                                      "progress": "idle", "major_jump": false]
        payload["unmanaged_reason"] = reason
        let data = try JSONSerialization.data(withJSONObject: ["op": "state", "status": "ready", "hubs": [], "listeners": [], "update": payload])
        shell.store.receive(try JSONDecoder().decode(IncomingFrame.Envelope.self, from: data))
        try expect(shell.store.update != nil && shell.store.update?.unmanagedReason == reason, "Unmanaged update fixture must reach the store")
        try expect(update.ownershipDetail == detail && update.installCandidate == nil, "Unexpected unmanaged update action: \(update.ownershipDetail)")
    }
}

@MainActor
private func howCitoWorksFit() throws {
    let shell = makeShell()
    for appearance in [NSAppearance.Name.aqua, .darkAqua] {
        let sheet = shell.makeHowCitoWorksSheet()
        sheet.appearance = NSAppearance(named: appearance)
        guard let host = sheet.contentViewController as? NSHostingController<HowCitoWorksView> else {
            throw TestFailure(description: "Missing overview host")
        }
        let fit = host.sizeThatFits(in: .init(width: 520, height: 400))
        try expect((180...400).contains(fit.height), "The complete guide should fit a compact screen: \(fit)")
        try expectContentSize(sheet, width: 520, height: ceil(fit.height))
        try expect(scrollViews(host.view).isEmpty, "The overview is a single screen, not a scroll view")
    }
}

@MainActor
private func scrollViews(_ view: NSView) -> [NSScrollView] {
    if let scroll = view as? NSScrollView { return [scroll] }
    return view.subviews.flatMap(scrollViews)
}

@MainActor
private struct StatusItemObservation {
    private let bar = NSStatusBar.system
    private let dockTile = NSApplication.shared.dockTile
    private let originalBadge: String?
    let item: NSStatusItem

    init() {
        originalBadge = dockTile.badgeLabel
        item = bar.statusItem(withLength: 0)
        item.isVisible = false
    }

    func restore() {
        dockTile.badgeLabel = originalBadge
        bar.removeStatusItem(item)
    }

    func expectPresentation(_ presentation: StatusItemPresentation) throws {
        guard let button = item.button else { throw TestFailure(description: "Missing native status button") }
        let badge = presentation.badgeText
        try expect(dockTile.badgeLabel == presentation.dockBadgeLabel && button.attributedTitle.string == (badge.map { " \($0)" } ?? ""))
        try expect(button.image === CitoStatusIcon.image(presentation.visualState) && button.toolTip == presentation.tooltip)
        try expect(button.accessibilityLabel() == presentation.accessibilityLabel)
        try expect(button.imagePosition == (badge == nil ? .imageOnly : .imageLeading))
    }
}

@MainActor
private func statusItemBadge() throws {
    let app = NSApplication.shared
    let native = StatusItemObservation()
    defer { native.restore() }
    let item = native.item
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
        try native.expectPresentation(presentation)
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
