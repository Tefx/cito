import AppKit

struct MenuState {
    var isOpen = false
    var dirty = true
    var rebuildDeferred = false
    var frozenFleetOrder: [Companion.FleetRoute]?
    var inspectedOtherHub: String?
    var iconVersions: [String: PluginIconVersion] = [:]
    // Only navigation with a still-current destination can survive a deferred rebuild.
    fileprivate var navigationTargets: [ObjectIdentifier: (Companion) -> Bool] = [:]
}

struct MenuRenameDraft {
    let key: String
    let initialTitle: String
    var text: String
    let hub: Hub
    let listener: Listener
    let binding: LocalBinding?
}

final class StatusPopover: NSPopover, NSMenuDelegate {
    private(set) weak var trackingMenu: NSMenu?
    var onMenuTrackingEnd: (() -> Void)?

    func menuWillOpen(_ menu: NSMenu) { trackingMenu = menu }
    func menuDidClose(_ menu: NSMenu) {
        guard trackingMenu === menu else { return }
        trackingMenu = nil
        // AppKit may deliver the selected command after menuDidClose.
        RunLoop.main.perform(inModes: [.common, .eventTracking]) { [weak self] in
            self?.onMenuTrackingEnd?()
        }
    }

    let rows = FlippedView()
    private let scroll = NSScrollView()

    override init() {
        super.init()
        behavior = .transient
        animates = false
        scroll.drawsBackground = false
        scroll.scrollerStyle = .overlay
        scroll.documentView = rows
        let controller = NSViewController()
        controller.view = scroll
        contentViewController = controller
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    func reveal(_ view: NSView) {
        view.scrollToVisible(view.bounds)
        rows.scrollToVisible(rows.convert(view.bounds, from: view))
    }

    func layoutRows(maxHeight: CGFloat) {
        var y: CGFloat = 4
        for row in rows.subviews {
            row.frame.origin = NSPoint(x: 0, y: y)
            y += row.frame.height
        }
        let size = NSSize(width: CitoMetrics.menuWidth, height: min(y + 4, maxHeight))
        rows.frame.size = NSSize(width: size.width, height: y + 4)
        scroll.hasVerticalScroller = rows.frame.height > size.height
        contentSize = size
        scroll.frame.size = size
        scroll.reflectScrolledClipView(scroll.contentView)
        rows.window?.recalculateKeyViewLoop()
    }
}

private final class MenuAutoListenButton: NSButton {
    var toggle: (() -> Void)?
    @objc func toggleDisplayedValue() { toggle?() }
}

private extension NSTextField {
    func showMenuOverflow(_ fullText: String? = nil) {
        let fullText = fullText ?? stringValue
        toolTip = fullText != stringValue || requiredSingleLineWidth > bounds.width ? fullText : nil
    }
}

extension Companion: NSPopoverDelegate {
    @objc func toggleStatusPopover(_ button: NSButton) {
        if menuPopover.isShown { closeStatusPopover(); return }
        guard button.window != nil else { return }
        menuState.isOpen = true
        let map = harnessMap
        menuState.frozenFleetOrder = hubs.flatMap { hub in
            menuFleet(for: hub.name, localSessionIDs: menuLocalSessionIDs(for: hub.name), harnesses: map).map(FleetRoute.init)
        }
        rebuild()
        if !headless { NSApp.activate(ignoringOtherApps: true) }
        menuPopover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        emit(["op": "open_menu"], userInitiated: false)
    }

    func popoverDidShow(_ notification: Notification) {
        guard let window = menuPopover.rows.window else { return }
        window.autorecalculatesKeyViewLoop = true
        window.recalculateKeyViewLoop()
        window.makeKey()
        if let field = renameField, field.isEditable {
            menuPopover.reveal(field)
            window.makeFirstResponder(field)
        } else if let first: MenuControl = findView(in: menuPopover.rows, id: "open_activity") {
            window.makeFirstResponder(first)
        }
    }

    func closeStatusPopover() { menuPopover.close() }

    func handlePopoverKey(_ key: String, in window: NSWindow?) -> Bool {
        switch key {
        case "command-k": openDirectoryShortcut()
        case "command-1":
            guard confirmationSheet == nil else { return true }
            closeStatusPopover()
            openDirectoryPanel(mode: .directory)
        case "command-2": openMenuInbox()
        case "command-comma": openSettingsShortcut()
        case "command-q": NSApp.terminate(nil)
        case "command-[", "command-]":
            if renamingSessionKey == nil, showsMenuHubControls, hubs.count > 1,
               let index = hubs.firstIndex(where: { $0.name == effectiveTargetHub }) {
                let step = key == "command-[" ? -1 : 1
                selectMenuHub(hubs[(index + hubs.count + step) % hubs.count].name)
            }
        case "escape":
            guard !(window?.firstResponder is NSTextView) else { return false }
            if renamingSessionKey != nil {
                guard !draftEditFenceActive else { return true }
                cancelSessionRename()
                rebuild()
            } else { closeStatusPopover() }
        default: return false
        }
        return true
    }

    private var mountedMenuEntrances: NSView? {
        menuPopover.rows.subviews.first { $0.identifier?.rawValue == "directory_row" }
    }

    private func menuControls(in view: NSView) -> [MenuControl] {
        if let control = view as? MenuControl { return [control] }
        return view.subviews.flatMap(menuControls(in:))
    }

    private var hoveredMenuControl: MenuControl? {
        guard let control = MenuControl.activeHovered,
              control.isDescendant(of: menuPopover.rows) else { return nil }
        return control
    }

    func uniqueSessionCount(for hub: String = "") -> Int {
        Dictionary(grouping: listeners.filter { $0.harness != "human" && (hub.isEmpty || $0.hub == hub) }, by: \.harness)
            .values.reduce(0) { $0 + Set($1.map { OpaqueString(wrappedValue: $0.session_id) }).count }
    }

    #if CITO_HEADLESS_ORACLE
    func statusColor(_ status: String) -> NSColor { HubReadiness(status: status).color }
    #endif
    var effectiveTargetHub: String {
        if !selectedTargetHub.isEmpty && hubs.contains(where: { $0.name == selectedTargetHub }) {
            return selectedTargetHub
        }
        return resolvedDefaultHub(requireEnabled: true, requireConnected: true)
            ?? hubs.first(where: { $0.readiness == .connected })?.name
            ?? hubs.first?.name ?? ""
    }

    private var showsMenuHubControls: Bool {
        hubs.count != 1 || hubs.contains { !($0.is_builtin == true && $0.readiness == .connected && $0.diagnostic == nil) }
    }

    private func needsAttention(_ hub: Hub) -> Bool {
        (hub.readiness != .connected && hub.readiness != .connecting) || hub.diagnostic != nil
    }

    private func drawerStatus(_ hub: Hub) -> String {
        let readiness = hub.readiness
        if readiness.requiresAuthentication || readiness == .disabled { return readiness.detail }
        return hub.diagnostic ?? readiness.label
    }

    private func showsAttentionDrawer(_ hub: Hub) -> Bool {
        needsAttention(hub) && !dismissedAttentionHubs.contains(hub.name)
    }

    private func menuLocalListeners(for hub: String) -> [String: Listener] {
        Dictionary(listeners.lazy.filter { $0.hub == hub }.map { ($0.listener_id, $0) },
                   uniquingKeysWith: { first, _ in first })
    }

    func menuLocalSessionIDs(for hub: String) -> [String: String] {
        // The field-editor delegate resolves the local Listener key, which can omit
        // the default Hub. Copy history uses the fully scoped FleetEntry route.
        menuLocalListeners(for: hub).mapValues(\.scoped_id)
    }

    private func menuFleet(for hub: String, localSessionIDs: [String: String], harnesses: [String: HarnessMeta]) -> [FleetEntry] {
        // Directory samples may still advertise this Mac immediately after a local
        // stop. Local listener membership owns that route; remote routes use Fleet.
        fleet.filter {
            $0.hub == hub && $0.harness != "human" && $0.is_self_principal &&
                (!$0.is_local || localSessionIDs[$0.listener_id] != nil)
        }
            .map { entry in
                (entry: entry, key: (entry.listen_mode == "manual" ? 0 : 1, entry.mru_rank ?? Int.max,
                 harnesses[entry.harness]?.order ?? Int.max,
                 menuFleetTitle(entry, harnesses: harnesses).lowercased(), entry.listener_id, entry.host_id))
            }
            .sorted { $0.key < $1.key }
            .map(\.entry)
    }

    func menuFleetTitle(_ entry: FleetEntry, harnesses: [String: HarnessMeta]) -> String {
        let app = harnesses[entry.harness]?.display_name ?? entry.harness
        return normalizedSessionTitle(entry.title ?? app, displayTitle: entry.display_title,
            useAppTitle: entry.use_app_title, appName: app)
    }

    private func menuRecoveryDiagnostic(for hub: Hub) -> Diagnostic? {
        guard hub.name == effectiveTargetHub, showsAttentionDrawer(hub),
              let notice = visibleMenuBanner, !notice.advisory, let owner = notice.owner,
              let target = owner.control, target.hub == hub.name, target.authority == ControlAuthority(hub),
              target.op == "hub_action" else { return nil }
        // Only a mounted recovery action may present a receipt inline. Hub
        // readiness text itself has no receipt owner, regardless of its wording.
        switch target.object {
        case .reconnect where showsMenuReconnect(hub): return notice
        case .signIn where hub.authenticationAction != nil && hub.readiness != .connected: return notice
        default: return nil
        }
    }

    func menuProjectionRepresents(_ diagnostic: Diagnostic) -> Bool {
        guard !diagnostic.advisory, let hub = hubs.first(where: { $0.name == effectiveTargetHub }) else { return false }
        return diagnostic.isRepresented(by: menuRecoveryDiagnostic(for: hub)?.owner)
    }

    private func showsMenuReconnect(_ hub: Hub) -> Bool {
        !hubSignInPending(hub.name) && hub.readiness != .disabled && !hub.readiness.requiresAuthentication
    }

    private func settleMenuTracking() {
        guard menuState.isOpen, menuState.dirty, hoveredMenuControl == nil, menuPopover.trackingMenu == nil else { return }
        rebuild(preservingEditor: true)
    }

    private func canUseMountedMenuAction(_ view: NSView) -> Bool {
        guard view.isDescendant(of: menuPopover.rows) else { return false }
        if let current = menuState.navigationTargets[ObjectIdentifier(view)] { return current(self) }
        guard menuState.isOpen && menuState.dirty else { return true }
        settleMenuTracking()
        return false
    }

    func invalidateMenuAuthority(_ hub: String) {
        let keyMatches: (String) -> Bool = { $0.hasSuffix(":" + hub) || $0.hasSuffix(":") }
        menuScrollOffsets = menuScrollOffsets.filter { !keyMatches($0.key) }
        menuScrollAnchors = menuScrollAnchors.filter { !keyMatches($0.key) }
        collapsedGroups = collapsedGroups.filter { !$0.hasPrefix(hub + ":") }
        dismissedAttentionHubs.remove(hub)
        menuState.frozenFleetOrder?.removeAll { $0.scopedID.hasPrefix(hub + ":") }
        if renderedScrollHub.isEmpty || renderedScrollHub == hub {
            discardMountedMenuScroll = true
            cancelSessionRename()
            inspectingSelectedHubAccount = false
            menuHostFilter = nil
        }
        menuState.dirty = true
    }

    private func isCurrentMenuHub(_ displayed: Hub, selected: Bool = true) -> Bool {
        guard !selected || effectiveTargetHub == displayed.name,
              let live = hubs.first(where: { $0.name == displayed.name }) else { return false }
        return displayed.enabled == live.enabled && displayed.action_authority == live.action_authority &&
            displayed.sharesChannelAuthority(with: live)
    }

    private func emitMenuAction(_ fields: [String: Any], on hub: Hub, binding: LocalBinding? = nil) {
        guard isCurrentMenuHub(hub, selected: fields["op"] as? String != "hub_action") else { return }
        var action = fields
        action["hub"] = hub.name
        action["expected_authority"] = hub.action_authority?.wireValue
        action["expected_binding"] = binding?.wireValue
        if fields["op"] as? String == "hub_action" { action["expected_profile_generation"] = hub.profile_generation }
        emit(action, from: .menu)
    }

    private func makeMenuDiagnosticRow(_ notice: Diagnostic, inline: Bool = false) -> NSView {
        let message: String
        if inline {
            let operation = notice.owner?.control?.object == .signIn ? "Sign-in failed" : "Connection attempt failed"
            message = "\(operation): \(notice.message)"
        } else { message = notice.message }
        let label = NSTextField(wrappingLabelWithString: message)
        label.font = .systemFont(ofSize: CitoMetrics.supportingText)
        label.textColor = notice.advisory ? CitoPalette.Status.warning.textColor : CitoPalette.Status.danger.textColor
        let inset = CitoMetrics.menuInset
        let dismissWidth: CGFloat = 26, dismissHeight: CGFloat = 22
        let dismissX = CitoMetrics.menuWidth - inset - dismissWidth
        let labelWidth = dismissX - CitoMetrics.gap - inset
        let labelHeight = label.measuredHeight(forWidth: labelWidth)
        let rowHeight = max(labelHeight, dismissHeight) + CitoMetrics.relatedGap
        let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: rowHeight))
        row.appearance = testAppearance
        label.frame = NSRect(x: inset, y: (rowHeight - labelHeight) / 2, width: labelWidth, height: labelHeight)
        row.addSubview(label)
        let dismiss = MenuControl("", frame: NSRect(x: dismissX, y: (rowHeight - dismissHeight) / 2, width: dismissWidth, height: dismissHeight), symbol: "xmark")
        dismiss.identifier = NSUserInterfaceItemIdentifier("dismiss_menu_error")
        dismiss.style = .subtleHeader
        dismiss.toolTip = "Dismiss notice"; dismiss.setAccessibilityLabel("Dismiss notice")
        dismiss.pressed = { [weak self] in self?.menuBannerError = nil; self?.rebuild(preservingEditor: true, allowMovingTrackedActions: true) }
        row.addSubview(dismiss)
        return row
    }

    func popoverWillClose(_ notification: Notification) {
        guard menuState.isOpen else { return }
        menuState.isOpen = false
        menuState.frozenFleetOrder = nil
        menuState.inspectedOtherHub = nil
        if inspectingSelectedHubAccount {
            inspectingSelectedHubAccount = false
            menuState.dirty = true
        }
        if renamingSessionKey != nil {
            if draftRestartRequest != nil || deferredUpdatePresentation != nil || draftEditFenceActive || mountedUpdates?.isConfirmingInstall == true {
                if let field = renameField { syncLiveDraftEditors(only: field) }
            } else {
                cancelSessionRename()
                menuState.dirty = true
            }
        }
        menuControls(in: menuPopover.rows).forEach { $0.invalidatePress() }
        MenuControl.clearHoverWhere { $0.isDescendant(of: self.menuPopover.rows) }
        emit(["op": "close_menu"], userInitiated: false)
    }

    func updateStatusItem() {
        let warning = hubs.contains(where: needsAttention)
        let count = uniqueSessionCount()
        let icon: StatusIconState = warning ? .warning : (count > 0 || unreadCount > 0) ? .active : .idle
        let listening = hubs.contains { $0.enabled && $0.human_paused != true && $0.human_availability == "ACTIVE" }
        let paused = hubs.contains { $0.enabled && $0.human_paused == true }
        let detail = [warning ? "Hub connection needs attention" : nil,
                      paused ? (listening ? "Inbox paused on some Hubs" : "Inbox paused") : nil,
                      listening ? "Personal inbox active" : nil,
                      count > 0 ? "\(count) session\(count == 1 ? "" : "s") listening"
                        : !warning && !paused && !listening ? "Not listening" : nil,
                      unreadCount > 0 ? "\(unreadCount) unread" : nil,
                      "\(networkOnlineCount) online across Hubs"]
            .compactMap { $0 }.joined(separator: " · ")
        let tooltip = "Cito · " + detail
        guard lastStatusPresentation?.icon != icon || lastStatusPresentation?.unread != unreadCount || lastStatusPresentation?.tooltip != tooltip,
              let button = status?.button ?? headlessStatusButton else { return }
        if !headless && lastStatusPresentation?.unread != unreadCount {
            NSApp.dockTile.badgeLabel = unreadCount > 99 ? "99+" : unreadCount > 0 ? String(unreadCount) : nil
        }
        formatStatusButton(button, unreadCount: unreadCount, image: Self.statusIcons[icon])
        button.toolTip = tooltip
        button.setAccessibilityLabel(tooltip)
        lastStatusPresentation = (icon, unreadCount, tooltip)
        statusUpdateCount += 1
    }
    func cancelSessionRename() {
        sessionRenameDraft = nil
        renameField?.window?.makeFirstResponder(nil)
        renameField?.removeFromSuperview()
        renameField = nil
        menuState.rebuildDeferred = false
    }

    func isCurrentMenuRename(_ draft: MenuRenameDraft) -> Bool {
        isCurrentMenuHub(draft.hub) && listeners.contains {
            $0.hub == draft.hub.name && $0.listener_id == draft.listener.listener_id && $0.can_rename == true &&
                $0.local_binding == draft.binding && $0.harness == draft.listener.harness &&
                $0.session_id.utf8.elementsEqual(draft.listener.session_id.utf8)
        }
    }

    func submitMenuRename(_ draft: MenuRenameDraft, title: String) {
        guard isCurrentMenuRename(draft) else { return }
        var action: [String: Any] = ["op":"rename_session", "harness":draft.listener.harness,
            "session_id":draft.listener.session_id, "title":title]
        // Legacy daemons without a binding accept the session coordinate alone.
        if let binding = draft.binding { action["listener_id"] = binding.listener_id }
        emitMenuAction(action, on: draft.hub, binding: draft.binding)
    }

    private enum SessionScope: String, CaseIterable {
        case personal = "self", workspace
        var title: String { self == .personal ? "Only Me" : "Everyone" }
        var help: String {
            switch self {
            case .personal: return "Only your sessions and devices on this Hub can find and message this session."
            case .workspace: return "Anyone connected to this Hub can find and message this session."
            }
        }
    }

    private func mountSessionActions(in row: NSView, listener: FleetEntry, hub: Hub?, local: Listener?,
                                     id: String, title: String, device: String, pinned: Bool,
                                     canPin: Bool, canSetScope: Bool) -> NSView {
        let menu = NSMenu()
        let name = "Manage \(title) on \(device)"
        let picker = InventoryPicker(frame: NSRect(x: 0, y: 0, width: 38, height: 22),
            id: "more:\(id)", label: name, choices: [], selected: "") { [weak menu] command in
            guard let item = menu?.items.first(where: { $0.identifier?.rawValue == command }),
                  item.isEnabled, let action = item.action else { return }
            NSApp.sendAction(action, to: item.target, from: item)
        }
        picker.pullsDown = true
        picker.menu = menu
        menu.delegate = menuPopover
        let heading = NSMenuItem(title: "…", action: nil, keyEquivalent: "")
        let scope = listener.scope.flatMap(SessionScope.init(rawValue:)) ?? .personal
        heading.toolTip = canSetScope ? "\(name) · Scope: \(scope.title)" : name
        menu.addItem(heading)
        picker.select(heading)
        func command(_ title: String, _ key: String, enabled: Bool = true,
                     checked: Bool = false, help: String? = nil, run: @escaping (Companion) -> Void) {
            menu.addCommand(title, id: key, enabled: enabled, state: checked ? .on : .off, help: help) { [weak self, weak picker] in
                guard let self, let picker else { return }
                picker.select(heading)
                guard self.canUseMountedMenuAction(picker) else { return }
                run(self)
            }
        }
        func localTargetIsCurrent(_ owner: Companion) -> Bool {
            guard let hub, let local, owner.isCurrentMenuHub(hub) else { return false }
            return owner.listeners.contains {
                $0.hub == hub.name && $0.listener_id == local.listener_id && $0.local_binding == local.local_binding
            }
        }
        func submit(_ fields: [String: Any], by owner: Companion) {
            guard let hub, localTargetIsCurrent(owner) else { return }
            owner.emitMenuAction(fields, on: hub, binding: local?.local_binding)
        }
        command("Copy Address", "copy", help: listener.display_address) { owner in
            if owner.copyText(listener.display_address) { owner.recordDirectoryReference(scopedID: listener.scoped_id) }
        }
        if listener.is_local && listener.can_rename {
            let binding = listener.local_binding ?? local?.local_binding
            let complete = (hub?.action_authority != nil) == (binding != nil)
            command("Rename", "rename", enabled: complete && !draftEditFenceActive && renamingSessionKey != id) { owner in
                guard complete, localTargetIsCurrent(owner), let hub, let local, !owner.draftEditFenceActive else { return }
                let initial = listener.title ?? title
                let draft = MenuRenameDraft(key: id, initialTitle: initial, text: initial, hub: hub, listener: local, binding: binding)
                guard owner.isCurrentMenuRename(draft) else { return }
                owner.cancelSessionRename()
                owner.sessionRenameDraft = draft
                owner.rebuild(revealSession: id)
            }
        }
        if canPin {
            let lifetime = harnessMap[listener.harness]?.idle_timeout_ms != nil
                ? "Unpinned sessions auto-retire after the idle timeout."
                : "Unpinned sessions stay listening while their endpoint is available; no idle timeout applies."
            command(pinned ? "Unpin" : "Pin", "pin", help: lifetime + " Pinned sessions stay listening when Auto-Listen is turned off.") { owner in
                submit(["op":"set_listen_mode", "listener_id":listener.listener_id,
                        "listen_mode":pinned ? "auto" : "manual"], by: owner)
            }
        }
        if canSetScope {
            func scopePending(_ owner: Companion) -> Bool {
                owner.pendingControls.values.contains {
                    $0.op == "set_scope" && $0.hub == listener.hub &&
                        $0.bannerOwner.control?.object == .listener(listener.listener_id)
                }
            }
            let pending = scopePending(self)
            for choice in SessionScope.allCases {
                command("Scope: \(choice.title)", choice.rawValue, enabled: !pending, checked: choice == scope, help: choice.help) { owner in
                    guard choice != scope, !scopePending(owner) else { return }
                    submit(["op":"set_scope", "listener_id":listener.listener_id, "scope":choice.rawValue], by: owner)
                }
            }
        }
        if listener.is_local && listener.can_stop, let sessionID = listener.session_id {
            command("Stop", "stop", help: "Stop only this session and keep it stopped. Auto-Listen on \(listener.hub) stays unchanged.") { owner in
                var action: [String: Any] = ["op":"unlisten_session", "harness":listener.harness, "session_id":sessionID]
                if local?.local_binding != nil { action["listener_id"] = listener.listener_id }
                submit(action, by: owner)
            }
        }
        row.addSubview(picker)
        return picker
    }

    private func bindChannelsNavigation(_ control: MenuControl, to hub: Hub?) {
        menuState.navigationTargets[ObjectIdentifier(control)] = { owner in
            hub.map { owner.isCurrentMenuHub($0) } ?? owner.effectiveTargetHub.isEmpty
        }
        control.pressed = { [weak self] in self?.configureHumanChannels(on: hub?.name ?? "") }
    }

    private func makeSessionMessageControl(_ listener: FleetEntry, hub: Hub?, id: String, height: CGFloat) -> MenuControl {
        let message = MenuControl("Message", frame: NSRect(x: 0, y: 0, width: 0, height: height), paddingX: 3)
        message.identifier = NSUserInterfaceItemIdentifier("message:\(id)")
        message.style = .subtleHeader
        message.isEnabled = !draftEditFenceActive && listener.can_message
        message.toolTip = listener.can_message ? "Message this session" : "Restore access to \(listener.hub) to message this session"
        if let hub, listener.can_message {
            let destination = listener.withoutRecency
            menuState.navigationTargets[ObjectIdentifier(message)] = { owner in
                owner.isCurrentMenuHub(hub) && owner.fleet.contains { $0.withoutRecency == destination }
            }
        }
        message.pressed = { [weak self] in
            guard let self, !self.draftEditFenceActive, self.confirmationSheet == nil, listener.can_message else { return }
            self.closeStatusPopover()
            self.openDirectoryPanel()
            self.openComposer(target: listener.scoped_id, hub: listener.hub, displayTarget: listener.display_address)
        }
        return message
    }

    private func captureScrollOffsets() {
        for case let scroll as NSScrollView in menuPopover.rows.subviews {
            if let id = scroll.identifier?.rawValue,
               ["active_scroll", "available_scroll"].contains(id) {
                let key = "\(id):\(renderedScrollHub)"
                let offset = scroll.contentView.bounds.origin
                menuScrollOffsets[key] = offset
                let top = scroll.documentView?.subviews.first(where: { $0.frame.maxY > offset.y })
                menuScrollAnchors[key] = top.flatMap { row in
                    row.identifier.map { ($0.rawValue, offset.y - row.frame.minY) }
                }
            }
        }
    }

    private func makeMenuEntrances() -> NSView {
        let height = CitoMetrics.majorSectionGap + CitoMetrics.relatedGap
        let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: height))
        let entries: [(String, String, String, () -> Void)] = [
            ("open_activity", "Inbox", "tray", { [weak self] in self?.openMenuInbox() }),
            ("open_directory", "Quick Search", "magnifyingglass", { [weak self] in
                guard let self, self.confirmationSheet == nil else { return }
                self.closeStatusPopover()
                self.openDirectoryPanel(focusSearch: true)
            }),
            ("open_settings", "Settings", "gearshape", { [weak self] in self?.openSettingsShortcut() })
        ]
        let font = NSFont.systemFont(ofSize: CitoMetrics.rowText, weight: .medium)
        let unreadBadge = NSTextField(labelWithString: "99+")
        unreadBadge.identifier = NSUserInterfaceItemIdentifier("activity_unread_badge")
        unreadBadge.font = .monospacedDigitSystemFont(ofSize: CitoMetrics.supportingText, weight: .semibold)
        unreadBadge.textColor = CitoPalette.infoText
        unreadBadge.alignment = .center
        unreadBadge.maximumNumberOfLines = 1
        unreadBadge.setAccessibilityElement(false)
        unreadBadge.sizeToFit()
        unreadBadge.frame.size.width = ceil(unreadBadge.requiredSingleLineWidth) + 4
        let minimums = entries.map { id, title, symbol, _ in
            MenuControl.intrinsicWidth(title, font: font, leadingSymbol: symbol)
                + (id == "open_activity" ? unreadBadge.frame.width + CitoMetrics.gap : 0)
        }
        let slack = (CitoMetrics.menuRailWidth - 2 * CitoMetrics.gap - minimums.reduce(0, +)) / CGFloat(entries.count)
        var x = CitoMetrics.menuInset
        for (index, entry) in entries.enumerated() {
            let (id, title, symbol, action) = entry
            let width = minimums[index] + slack
            let button = MenuControl(title, frame: NSRect(x: x, y: CitoMetrics.inlineGap, width: width, height: CitoMetrics.majorSectionGap),
                                     leadingSymbol: symbol, inlineBadge: id == "open_activity" ? unreadBadge : nil)
            x += width + CitoMetrics.gap
            button.identifier = NSUserInterfaceItemIdentifier(id)
            button.label.font = font
            button.label.alignment = .left
            button.label.identifier = NSUserInterfaceItemIdentifier("\(id)_title")
            button.style = .subtleHeader
            button.pressed = action
            row.addSubview(button)
            if id == "open_settings" { button.setHelp("Settings (⌘, in Cito)") }
        }
        row.addSubview(separator(NSRect(x: CitoMetrics.menuInset, y: 0, width: CitoMetrics.menuRailWidth, height: 1)))
        return row
    }

    private func selectMenuHub(_ name: String) {
        guard name != effectiveTargetHub, hubs.contains(where: { $0.name == name }) else { return }
        selectedTargetHub = name
        rebuild(allowMovingTrackedActions: true)
    }

    // State inputs to mounted controls, not the complete Hub or Settings DTOs.
    // Badge and StatusItem counters update in place outside this projection.
    struct MenuInputs: Equatable {
        struct Drawer: Equatable {
            let name: String
            let profileGeneration: String?
            let authority: ControlAuthority
            let readiness: HubReadiness
            let authentication: HubReadiness.Recovery?
            let diagnostic: String?
        }
        struct Selection: Equatable {
            let hub: Drawer
            let account: String?
            let workspace: Bool
            let autoListen: Bool
            let available: Int
            let reloadNotice: String?
            let active, offline: Int?
            let listening, paused, inboxCurrent: Bool
            let inboxID: String?
            let revision: Int?
            let device: ThisMacHuman?
        }
        let selected: Selection?
        let choices: [InventoryPicker.Choice]
        // The picker captures every destination, including collapsed Hub drawers.
        let pickerAuthorities: [ControlAuthority]
        let attention: [String]
        let expanded: Drawer?
        let listeners: [Listener]
        let fleet: [FleetEntry]
        struct MenuCandidate: Equatable {
            let harness, cwd: String
            @OpaqueString var session_id: String
            var controlID: String { "\(harness):" + OpaqueString(wrappedValue: session_id).controlComponent }
            let title, branch: String?
            let endpoint_pid: Int?
            let needs_reload: Bool
            let reload_hint, reload_command: String?

            init?(_ row: Candidate, on hub: String) {
                guard hub.isEmpty || row.listening_hubs?.contains(hub) != true else { return nil }
                harness = row.harness
                _session_id = .init(wrappedValue: row.session_id)
                cwd = row.cwd
                title = row.generic_title == true || row.title_fallback_hubs?.contains(hub) == true ? nil : row.title
                branch = row.branch
                endpoint_pid = row.endpoint_pid
                needs_reload = row.needs_reload == true
                reload_hint = needs_reload ? row.reload_hint : nil
                reload_command = needs_reload ? row.reload_command : nil
            }

            func reloadCommand(in harnesses: [String: HarnessMeta]) -> String? {
                let command = harnesses[harness]?.reload_command
                // Never offer a conflicting legacy command from a mixed-generation frame.
                if let reload_command, let command, reload_command != command { return nil }
                return command ?? reload_command
            }
        }
        let candidates: [MenuCandidate]
        let discovery: [DiscoveryState]
        let harnesses: [HarnessMeta]
        let configured: Bool
    }

    var menuInputs: MenuInputs {
        let target = effectiveTargetHub
        func drawer(_ hub: Hub) -> MenuInputs.Drawer {
            .init(name: hub.name, profileGeneration: hub.profile_generation, authority: ControlAuthority(hub), readiness: hub.readiness,
                  authentication: hub.authenticationAction, diagnostic: hub.error)
        }
        let map = harnessMap
        let candidates = visibleMenuCandidates(for: target, harnesses: map)
        let selected = hubs.first { $0.name == target }.map { hub in
            let paused = hub.human_paused == true
            let summary = menuAvailability(for: hub, preview: candidates, harnesses: map)
            return MenuInputs.Selection(hub: drawer(hub), account: hub.user,
                workspace: hub.auth_mode == "oidc" && hub.supports_workspace_scope == true, autoListen: hub.auto_listen == true,
                available: summary.total, reloadNotice: summary.notice, active: hub.fleet_active_count, offline: hub.fleet_offline_count,
                listening: hub.human_availability == "ACTIVE", paused: paused, inboxCurrent: paused && hub.human_state_status == "current",
                inboxID: paused ? hub.human_listener_id : nil, revision: paused ? hub.human_control_revision : nil, device: hub.this_mac_human)
        }
        let attention = hubs.filter(needsAttention)
        return .init(selected: selected, choices: showsMenuHubControls ? menuHubChoices() : [],
            pickerAuthorities: hubs.count > 1 ? hubs.map(ControlAuthority.init) : [],
            attention: attention.map(\.name), expanded: attention.first { $0.name == menuState.inspectedOtherHub }.map(drawer),
            listeners: listeners.filter { $0.hub == target && $0.harness != "human" },
            fleet: fleet.filter { $0.hub == target && $0.is_self_principal && $0.harness != "human" }
                .map { menuState.isOpen ? $0.withoutRecency : $0 },
            candidates: candidates,
            discovery: discovery.filter { $0.status == "scanning" || $0.status == "error" },
            harnesses: harnesses, configured: settings?.apps.contains(where: \.isConfigured) == true)
    }

    private func menuAvailability(for hub: Hub, preview: [MenuInputs.MenuCandidate],
                                  harnesses: [String: HarnessMeta]) -> (total: Int, notice: String?) {
        // Legacy frames without totals describe their entire inventory inline.
        // For a bounded union, only the preview can justify a specific command.
        let rows = hub.available_count == nil || hub.needs_reload_count == nil
            ? available.compactMap { MenuInputs.MenuCandidate($0, on: hub.name) } : preview
        let total = hub.available_count ?? rows.count
        guard hub.readiness == .connected, hub.auto_listen == true else { return (total, nil) }
        let pending = rows.filter(\.needs_reload)
        let count = hub.needs_reload_count ?? pending.count
        guard count > 0 else { return (total, nil) }
        let sessions = count == 1 ? "1 session" : "\(count) sessions"
        let instruction: String
        if pending.count == count, let command = pending.first?.reloadCommand(in: harnesses),
           pending.allSatisfy({ $0.reloadCommand(in: harnesses) == command }) {
            instruction = "Run \(command) in \(sessions)"
        } else {
            instruction = "Reload \(sessions)"
        }
        return (total, "\(instruction) to finish connecting with Auto-Listen.")
    }

    private func visibleMenuCandidates(for target: String, harnesses: [String: HarnessMeta]) -> [MenuInputs.MenuCandidate] {
        // The daemon sends a union of Hub previews. Only the selected Hub's
        // round-robin slice owns mounted controls and participates in their diff.
        let eligible = available.compactMap { MenuInputs.MenuCandidate($0, on: target) }
        let groups = Dictionary(grouping: eligible, by: \.harness)
        let ordered = groups.keys.sorted {
            (harnesses[$0]?.order ?? Int.max, $0) < (harnesses[$1]?.order ?? Int.max, $1)
        }
        return Array((0..<8).lazy.flatMap { index in
            ordered.compactMap { harness -> MenuInputs.MenuCandidate? in
                guard let group = groups[harness], group.indices.contains(index) else { return nil }
                return group[index]
            }
        }.prefix(8))
    }

    private func menuHubChoices() -> [InventoryPicker.Choice] {
        hubs.map { hub in
            let singleLocal = hubs.count == 1 && hub.is_builtin == true
            let status = hub.readiness.label
            let title = singleLocal ? (hub.readiness == .connected ? hub.user ?? status : status) : hub.name
            return .init(hub.name, title, help: "\(hub.name) · \(status)")
        }
    }

    private func configureMenuUnreadBadge(in button: MenuControl) {
        button.inlineBadge?.stringValue = unreadCount > 99 ? "99+" : unreadCount > 0 ? String(unreadCount) : ""
        button.inlineBadge?.isHidden = unreadCount <= 0
        button.setHelp(hubs.count > 1 ? "Inbox across All Hubs (⌘2 in the Cito menu)" : "Inbox (⌘2 in the Cito menu)")
        button.setAccessibilityLabel("Inbox, \(unreadCount) unread")
    }

    func refreshMenuActivity() {
        updateStatusItem()
        if menuState.isOpen { refreshMenuUnreadBadge() }
        else { menuState.dirty = true }
    }

    private func refreshMenuUnreadBadge() {
        guard let row = mountedMenuEntrances,
              let button: MenuControl = findView(in: row, id: "open_activity") else { return }
        configureMenuUnreadBadge(in: button)
    }

    func refreshMenuDirectoryShortcut() {
        guard let row = mountedMenuEntrances,
              let control: MenuControl = findView(in: row, id: "open_directory") else { return }
        configureDirectoryShortcutHelp(in: control)
    }

    private func configureDirectoryShortcutHelp(in control: MenuControl) {
        let global = activeGlobalHotKeyBinding.map { "\($0.title) anywhere" } ?? "Global shortcut off"
        control.setHelp("Quick Search (⌘K in Cito · \(global))")
    }

    private var menuIconVersions: [String: PluginIconVersion] {
        let paths = Set(harnesses.compactMap(\.icon_path))
        return paths.reduce(into: [:]) { $0[$1] = PluginIconVersion(path: $1) }
    }

    var menuIconsChanged: Bool { menuState.isOpen && menuState.iconVersions != menuIconVersions }

    func rebuild(preservingEditor: Bool = false, scrollerStyle: NSScroller.Style? = nil,
                 revealSession: String? = nil, allowMovingTrackedActions: Bool = false) {
        updateStatusItem()
        menuState.dirty = true
        // A healthy frame re-arms attention even if no frame can render yet.
        let attentionHubs = hubs.filter(needsAttention)
        dismissedAttentionHubs.formIntersection(attentionHubs.map(\.name))
        if !attentionHubs.contains(where: { $0.name == menuState.inspectedOtherHub }) {
            menuState.inspectedOtherHub = nil
        }
        let targetHub = effectiveTargetHub
        if let draft = sessionRenameDraft, !isCurrentMenuRename(draft) {
            // An editor belongs to the binding it opened on, even if a replacement
            // session reuses that row's identifier while hover defers the rebuild.
            cancelSessionRename()
        }
        // Preserve the hit target, not its authority to dispatch old actions.
        if menuState.isOpen && preservingEditor && !allowMovingTrackedActions,
           hoveredMenuControl != nil || menuPopover.trackingMenu != nil {
            if let control = hoveredMenuControl, mountedMenuEntrances.map({ control.isDescendant(of: $0) }) != true,
               menuState.navigationTargets[ObjectIdentifier(control)]?(self) != true {
                control.invalidatePress()
            }
            refreshMenuUnreadBadge()
            refreshMenuDirectoryShortcut()
            return
        }
        let sameHub = targetHub == renderedScrollHub
        if !sameHub {
            inspectingSelectedHubAccount = false
            menuHostFilter = nil
        }
        guard menuState.isOpen || renderingForInspection else { return }
        menuState.iconVersions = menuIconVersions
        menuState.navigationTargets.removeAll(keepingCapacity: true)
        let map = harnessMap
        let localListeners = menuLocalListeners(for: targetHub)
        let localSessionIDs = localListeners.mapValues(\.scoped_id)
        let sortedFleet = menuFleet(for: targetHub, localSessionIDs: localSessionIDs, harnesses: map)
        let localFleet = sortedFleet.filter(\.is_local)
        func fleetCounts(_ entries: [FleetEntry]) -> (active: Int, offline: Int) {
            var active = 0, offline = 0
            for entry in entries {
                switch entry.availability {
                case "ACTIVE": active += 1
                case "DISCONNECTED_RETAINED": offline += 1
                default: break
                }
            }
            return (active, offline)
        }
        func fleetCountSuffix(_ counts: (active: Int, offline: Int)) -> String {
            let (active, offline) = counts
            return (active > 0 || offline > 0 ? " · \(active)" : "") + (offline > 0 ? " · \(offline) Offline" : "")
        }
        let renderedCounts = fleetCounts(sortedFleet)
        let humanHub = hubs.first { $0.name == targetHub }
        let hubCounts = (active: humanHub?.fleet_active_count ?? renderedCounts.active,
                         offline: humanHub?.fleet_offline_count ?? renderedCounts.offline)
        func rowID(_ entry: FleetEntry) -> String {
            if entry.is_local { return localSessionIDs[entry.listener_id] ?? entry.scoped_id }
            return "\(entry.host_id):\(entry.scoped_id)"
        }
        if let key = renamingSessionKey, !localFleet.contains(where: { $0.can_rename && rowID($0) == key }) {
            cancelSessionRename()
        }
        // Keep the focused field's entire mounted ancestry, not just the NSTextField.
        // Moving the field across a clip view would end IME editing.
        let root = menuPopover.rows
        let focusedID = (root.window?.firstResponder as? NSControl)?.identifier?.rawValue
        let editingField = preservingEditor && renameField?.currentEditor() != nil ? renameField : nil
        let editingRow = editingField?.superview
        let retainedRoot = editingField.flatMap { field in root.subviews.first { field.isDescendant(of: $0) } }
        let retainedScroll = retainedRoot as? NSScrollView
        menuState.rebuildDeferred = retainedRoot != nil
        menuState.dirty = false
        MenuControl.clearHoverWhere { $0.isDescendant(of: root) }
        if retainedRoot == nil { rebuildCount += 1 }
        let existingRenameField = renamingSessionKey == nil ? nil : renameField
        let renameEditor = existingRenameField?.currentEditor() as? NSTextView
        let renameSelection = renameEditor?.selectedRange()
        if discardMountedMenuScroll { discardMountedMenuScroll = false } else { captureScrollOffsets() }
        // The entrance actions are independent of Hub and Fleet revisions, even
        // when a delivery also changes a listener or settles menu tracking.
        let entrances = mountedMenuEntrances
        for row in root.subviews where row !== retainedRoot && row !== entrances { row.removeFromSuperview() }
        var previousRoot: NSView?
        func insert(_ row: NSView) {
            if row !== retainedRoot && row !== entrances {
                if let previousRoot { root.addSubview(row, positioned: .above, relativeTo: previousRoot) }
                else if let first = entrances ?? retainedRoot { root.addSubview(row, positioned: .below, relativeTo: first) }
                else { root.addSubview(row) }
            }
            previousRoot = row
        }
        renderedScrollHub = targetHub
        func host(_ view: NSView, id: String) {
            view.identifier = NSUserInterfaceItemIdentifier(id)
            insert(view)
        }
        func makeMenuScroll(height: CGFloat, retaining mounted: NSScrollView? = nil) -> NSScrollView {
            let scroll = mounted ?? NSScrollView()
            scroll.frame.size = NSSize(width: CitoMetrics.menuWidth, height: height)
            scroll.drawsBackground = false
            scroll.hasVerticalScroller = true
            // Mount and tile before measuring rows, including a retained rename editor.
            insert(scroll)
            let style = scrollerStyle ?? testScrollerStyleOverride ?? NSScroller.preferredScrollerStyle
            if scroll.scrollerStyle != style { scroll.scrollerStyle = style }
            scroll.tile()
            scroll.layoutSubtreeIfNeeded()
            return scroll
        }
        func hostRows(_ rows: [(id: String, view: NSView)], in scroll: NSScrollView?, id: String) {
            guard let scroll else {
                for (id, row) in rows { host(row, id: id) }
                return
            }
            let height = rows.reduce(CGFloat(0)) { $0 + $1.view.frame.height }
            let frame = NSRect(x: 0, y: 0, width: scroll.contentSize.width, height: height)
            let doc: NSView
            if scroll === retainedScroll, let mounted = scroll.documentView, let editingRow {
                doc = mounted
                for row in doc.subviews where row !== editingRow { row.removeFromSuperview() }
                doc.frame = frame
            } else { doc = FlippedView(frame: frame) }
            // AppKit can retile the clip view again when the popover enters its window.
            doc.autoresizingMask = [.width]
            var y: CGFloat = 0
            var previous: NSView?
            for (id, row) in rows {
                row.identifier = NSUserInterfaceItemIdentifier(id)
                row.autoresizingMask.insert(.width)
                row.frame.origin.y = y
                if row.superview !== doc {
                    if let previous { doc.addSubview(row, positioned: .above, relativeTo: previous) }
                    else if scroll === retainedScroll { doc.addSubview(row, positioned: .below, relativeTo: editingRow) }
                    else { doc.addSubview(row) }
                }
                previous = row
                y += row.frame.height
            }
            scroll.identifier = NSUserInterfaceItemIdentifier(id)
            if scroll.documentView !== doc { scroll.documentView = doc }
            scroll.layoutSubtreeIfNeeded()
            let key = "\(id):\(targetHub)"
            if let offset = menuScrollOffsets[key] {
                let anchoredY = menuScrollAnchors[key].flatMap { anchor in doc.subviews.first { $0.identifier?.rawValue == anchor.rowId }.map { $0.frame.minY + anchor.deltaY } } ?? offset.y
                scroll.contentView.scroll(to:NSPoint(x:max(0,min(offset.x,doc.frame.width-scroll.contentSize.width)),y:max(0,min(anchoredY,doc.frame.height-scroll.contentSize.height))))
                scroll.reflectScrolledClipView(scroll.contentView)
            }
        }
        let header = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 40))
        let brand = textLabel("Cito", .zero, size: CitoMetrics.primaryText, weight: .semibold)
        brand.frame.size.width = ceil(brand.requiredSingleLineWidth)
        brand.frame.origin = NSPoint(x: CitoMetrics.menuInset, y: floor((header.bounds.height - brand.frame.height) / 2))
        header.addSubview(brand)
        let subtitleX = brand.frame.maxX + CitoMetrics.relatedGap
        let targetReadiness = humanHub?.readiness ?? .offline(nil)
        let compactHeader = hubs.count > 1 && targetReadiness == .connected && humanHub?.human_paused != true && humanHub?.error == nil
        let subWidth: CGFloat
        if compactHeader {
            subWidth = 0
        } else {
            let subtitleText: String
            if targetReadiness != .connected { subtitleText = targetReadiness.availabilityLabel }
            else if humanHub?.human_paused == true { subtitleText = "Inbox paused" }
            else if humanHub?.error != nil { subtitleText = "Hub needs attention" }
            else if hubCounts.active > 0 { subtitleText = "Sessions listening" }
            else if humanHub?.human_availability == "ACTIVE" { subtitleText = "Personal inbox active" }
            else { subtitleText = "Not listening" }
            let limit: CGFloat = showsMenuHubControls ? 140 : CitoMetrics.menuWidth - CitoMetrics.menuInset - subtitleX
            let font = NSFont.systemFont(ofSize: CitoMetrics.supportingBodyText)
            subWidth = min(limit, measureTextWidth(subtitleText, font: font) + CitoMetrics.relatedGap)
            let height = measureWrappedHeight(subtitleText, width: subWidth, font: font)
            let label = textLabel(subtitleText, NSRect(x: subtitleX, y: floor((header.bounds.height - height) / 2), width: subWidth, height: height),
                                  size: CitoMetrics.supportingBodyText, color: CitoPalette.secondaryText)
            label.identifier = NSUserInterfaceItemIdentifier("header_subtitle")
            label.maximumNumberOfLines = 0; label.lineBreakMode = .byWordWrapping
            header.addSubview(label)
        }
        host(header, id: "header")
        let showHubControls = showsMenuHubControls
        func hubSettingsDestination(_ hub: Hub) -> HubReadiness.Recovery {
            hub.readiness.recovery == .editHub ? .editHub : .hubSettings
        }
        for hub in hubs where showHubControls {
            let attention = showsAttentionDrawer(hub)
            let current = hub.name == targetHub
            let account = current && inspectingSelectedHubAccount && !needsAttention(hub)
            guard attention || account else { continue }
            if !current {
                let expanded = menuState.inspectedOtherHub == hub.name
                let disclosure = MenuControl("\(hub.name) · \(hub.readiness.label)",
                    frame: NSRect(x: CitoMetrics.menuInset, y: 2, width: CitoMetrics.menuRailWidth, height: 24),
                    leadingSymbol: expanded ? "chevron.down" : "chevron.right", color: CitoPalette.Status.warning.textColor)
                disclosure.identifier = NSUserInterfaceItemIdentifier("other_hub_attention:\(hub.name)")
                disclosure.label.alignment = .left
                disclosure.style = .subtleHeader
                disclosure.setHelp("\(expanded ? "Hide" : "Show") recovery for \(hub.name)")
                menuState.navigationTargets[ObjectIdentifier(disclosure)] = { owner in
                    owner.effectiveTargetHub != hub.name && owner.isCurrentMenuHub(hub, selected: false) &&
                        (owner.menuState.inspectedOtherHub == hub.name) == expanded &&
                        owner.hubs.contains { $0.name == hub.name && owner.showsAttentionDrawer($0) }
                }
                disclosure.pressed = { [weak self] in
                    guard let self else { return }
                    menuState.inspectedOtherHub = expanded ? nil : hub.name
                    rebuild(preservingEditor: true, allowMovingTrackedActions: true)
                }
                let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 28))
                row.addSubview(disclosure)
                host(row, id: "other_hub_row:\(hub.name)")
                guard expanded else { continue }
            }
            let drawer = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 32))
            var controls: [NSView] = []
            func button(_ title: String, _ id: String, symbol: String? = nil, run: @escaping () -> Void) -> MenuControl {
                let control = MenuControl(title, frame: NSRect(x: 0, y: 0, width: symbol == nil ? 0 : 22, height: 22), symbol: symbol)
                control.identifier = NSUserInterfaceItemIdentifier("\(id):\(hub.name)")
                control.pressed = run
                drawer.addSubview(control); controls.append(control)
                return control
            }
            let readiness = hub.readiness
            let signingIn = hubSignInPending(hub.name)
            if attention && showsMenuReconnect(hub) {
                button(readiness == .connected ? "Reconnect" : "Connect", "reconnect") { [weak self] in
                    self?.emitMenuAction(["op": "hub_action", "action": "reconnect"], on: hub)
                }.style = .prominent
            }
            let buttonFrame = NSRect(x: 0, y: 0, width: 0, height: 22)
            if let authentication = hub.authenticationAction, readiness != .connected || account || signingIn {
                let login = makeHubRecoveryControl(hub: hub.name, recovery: authentication, id: "login:\(hub.name)", frame: buttonFrame, from: .menu,
                    displayedHub: hub, isCurrent: { [weak self] in self?.isCurrentMenuHub(hub, selected: false) == true })
                if !signingIn && readiness.requiresAuthentication { login.style = .prominent }
                drawer.addSubview(login); controls.append(login)
            }
            let settingsAction = hubSettingsDestination(hub)
            let settings = makeHubRecoveryControl(hub: hub.name, recovery: settingsAction, id: "open_hub_settings:\(hub.name)", frame: buttonFrame, from: .menu,
                isCurrent: { [weak self] in self?.isCurrentMenuHub(hub, selected: false) == true })
            menuState.navigationTargets[ObjectIdentifier(settings)] = { owner in
                guard owner.showsMenuHubControls, owner.isCurrentMenuHub(hub, selected: current),
                      let live = owner.hubs.first(where: { $0.name == hub.name }),
                      hubSettingsDestination(live) == settingsAction else { return false }
                if !current {
                    return owner.effectiveTargetHub != hub.name && owner.menuState.inspectedOtherHub == hub.name && owner.showsAttentionDrawer(live)
                }
                return owner.showsAttentionDrawer(live) || (owner.inspectingSelectedHubAccount && !owner.needsAttention(live))
            }
            drawer.addSubview(settings); controls.append(settings)
            if attention {
                button("Dismiss attention for \(hub.name)", "dismiss_hub_attention", symbol: "xmark") { [weak self] in
                    guard let self else { return }
                    self.dismissedAttentionHubs.insert(hub.name)
                    self.rebuild(preservingEditor: true, allowMovingTrackedActions: true)
                }.style = .subtleHeader
            }
            let identity = hub.user.flatMap { $0.trimmedWhitespace.isEmpty ? nil : "@\($0)" }
            let accountLabel = hub.auth_mode == "oidc" ? "Signed in as" : "Handle:"
            let statusText = account ? (identity.map { "\(accountLabel) \($0)" } ?? "No account")
                : "\(hub.name) · \(drawerStatus(hub))"
            let detail = textLabel(statusText, NSRect(x: 12, y: 8, width: 0, height: 16),
                color: attention ? .labelColor : CitoPalette.secondaryText)
            detail.maximumNumberOfLines = 1
            detail.lineBreakMode = .byTruncatingMiddle
            if account { detail.identifier = NSUserInterfaceItemIdentifier("menu_account_status") }
            drawer.addSubview(detail)
            layoutBar(in: drawer, y: 5, height: 22, spacing: 4, flexible: detail, trailing: controls)
            if hub.error != nil || detail.requiredSingleLineWidth > detail.bounds.width {
                if attention { detail.identifier = NSUserInterfaceItemIdentifier("hub_error:\(hub.name)") }
                detail.maximumNumberOfLines = 0; detail.lineBreakMode = .byWordWrapping
                let width = CitoMetrics.menuRailWidth
                let height = measureWrappedHeight(statusText, width: width, font: detail.font ?? .systemFont(ofSize: 11))
                detail.frame = NSRect(x: 12, y: 32, width: width, height: height)
                drawer.frame.size.height = height + 40
            }
            host(drawer, id: "\(account ? "account_drawer" : "drawer"):\(hub.name)")
            if let notice = menuRecoveryDiagnostic(for: hub) {
                host(makeMenuDiagnosticRow(notice, inline: true), id: "menu_recovery_error:\(hub.name)")
            }
        }
        if showHubControls, let hub = humanHub {
            let details = MenuControl("Hub Options", frame: NSRect(x: 0, y: 0, width: 22, height: 22), symbol: "ellipsis.circle")
            details.identifier = NSUserInterfaceItemIdentifier("menu_hub_options")
            let help = "\(hub.name) · \(hub.readiness.label) · Inspect account and Hub options"
            details.setAccessibilityLabel(help)
            details.toolTip = help
            let opensAttention = needsAttention(hub)
            menuState.navigationTargets[ObjectIdentifier(details)] = { owner in
                owner.showsMenuHubControls && owner.isCurrentMenuHub(hub) && owner.hubs.contains {
                    $0.name == hub.name && owner.needsAttention($0) == opensAttention
                }
            }
            details.pressed = { [weak self] in
                guard let self else { return }
                if opensAttention {
                    if dismissedAttentionHubs.remove(hub.name) == nil { dismissedAttentionHubs.insert(hub.name) }
                } else { inspectingSelectedHubAccount.toggle() }
                rebuild(preservingEditor: true, allowMovingTrackedActions: true)
            }
            let x = subtitleX + (subWidth > 0 ? subWidth + CitoMetrics.inlineGap : 0)
            let width = CitoMetrics.menuWidth - CitoMetrics.menuInset - x - 26
            let picker = InventoryPicker(frame: NSRect(x: x, y: 8, width: width, height: 24),
                id: "menu_hub_picker", label: "Menu Hub", choices: menuHubChoices(), selected: targetHub) { [weak self, weak header] in
                guard let self, let header, let picker: InventoryPicker = findView(in: header, id: "menu_hub_picker") else { return }
                guard canUseMountedMenuAction(picker) else {
                    picker.select(picker.itemArray.first { $0.identifier?.rawValue == targetHub })
                    return
                }
                selectMenuHub($0)
            }
            picker.menu?.delegate = menuPopover
            picker.isEnabled = hubs.count > 1
            menuState.navigationTargets[ObjectIdentifier(picker)] = { [weak picker, displayedHubs = hubs] owner in
                guard owner.hubs.count > 1, owner.isCurrentMenuHub(hub),
                      let name = picker?.selectedItem?.identifier?.rawValue,
                      let destination = displayedHubs.first(where: { $0.name == name }) else { return false }
                return owner.isCurrentMenuHub(destination, selected: false)
            }
            header.addSubview(picker)
            header.addSubview(details)
            layoutBar(in: header, y: 8, height: 24, trailing: [details])
        }
        var activeRows: [(id: String, view: NSView)] = []
        let targetHubObj = humanHub
        let hubConnected = targetReadiness == .connected
        let visibleAvailable = visibleMenuCandidates(for: targetHub, harnesses: map)
        let summary = targetHubObj.map { menuAvailability(for: $0, preview: visibleAvailable, harnesses: map) }
        let availableTotal = summary?.total ?? visibleAvailable.count
        func candidateIsOpen(_ candidate: MenuInputs.MenuCandidate) -> Bool {
            candidate.endpoint_pid != nil || map[candidate.harness]?.pid_bound == false
        }
        func candidateCanListen(_ candidate: MenuInputs.MenuCandidate) -> Bool {
            hubConnected && !candidate.needs_reload && candidateIsOpen(candidate)
        }
        let showAvailable = !visibleAvailable.isEmpty || !targetHub.isEmpty
        let revealAvailable = sortedFleet.isEmpty && !visibleAvailable.isEmpty
        let availableExpanded = revealAvailable || !availableCollapsed
        func currentAvailability(_ owner: Companion) -> (rows: [MenuInputs.MenuCandidate], emptyFleet: Bool, expanded: Bool)? {
            guard targetHubObj.map({ owner.isCurrentMenuHub($0) }) ?? owner.effectiveTargetHub.isEmpty else { return nil }
            let map = owner.harnessMap
            let rows = owner.visibleMenuCandidates(for: targetHub, harnesses: map)
            let empty = owner.menuFleet(for: targetHub, localSessionIDs: owner.menuLocalSessionIDs(for: targetHub), harnesses: map).isEmpty
            return (rows, empty, (empty && !rows.isEmpty) || !owner.availableCollapsed)
        }
        let autoListen = targetHubObj?.auto_listen == true
        host(entrances ?? makeMenuEntrances(), id: "directory_row")
        refreshMenuUnreadBadge()
        refreshMenuDirectoryShortcut()
        if let hub = targetHubObj, hub.human_paused == true {
            let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 30))
            let notice = textLabel("Inbox paused", NSRect(x: 0, y: 0, width: 0, height: 16), color: CitoPalette.secondaryText)
            notice.identifier = NSUserInterfaceItemIdentifier("inbox_paused_notice")
            let resume = MenuControl("Resume", frame: NSRect(x: 0, y: 0, width: 0, height: 22))
            resume.identifier = NSUserInterfaceItemIdentifier("resume_inbox")
            resume.toolTip = "Resume your shared inbox on \(hub.name)"
            resume.isEnabled = hubConnected && hub.human_state_status == "current" &&
                hub.principal_id?.isEmpty == false && hub.human_control_revision != nil
            if isPending("human_inbox_update", hub: hub.name, target: "paused") { resume.setPending("Resuming…") }
            resume.pressed = { [weak self] in
                guard let self, let current = self.hubs.first(where: { $0.name == hub.name }),
                      current.readiness == .connected, current.human_listener_id == hub.human_listener_id,
                      current.human_state_status == "current", current.human_paused == true, let principal = hub.principal_id, !principal.isEmpty,
                      let revision = hub.human_control_revision, current.human_control_revision == revision else { return }
                var action: [String: Any] = ["op":"human_inbox_update", "principal_id":principal,
                                             "expected_control_revision":revision, "paused":false]
                action["expected_node_id"] = hub.human_listener_id
                self.emitMenuAction(action, on: hub)
            }
            let channels = MenuControl("Channels", frame: NSRect(x: 0, y: 0, width: 0, height: 22))
            channels.identifier = NSUserInterfaceItemIdentifier("paused_inbox_channels")
            bindChannelsNavigation(channels, to: hub)
            row.addSubview(notice); row.addSubview(resume); row.addSubview(channels)
            layoutBar(in: row, y: 4, height: 22, flexible: notice, trailing: [resume, channels])
            host(row, id: "inbox_notice_row")
        }
        if let hub = targetHubObj { host(makeMenuDeviceRow(hub), id: "menu_device_row") }
        let positions = Dictionary(uniqueKeysWithValues: (menuState.frozenFleetOrder ?? []).enumerated().map { ($0.element, $0.offset) })
        // Stable sorting leaves routes that arrived during tracking at the end of their group.
        let orderedFleet = sortedFleet.sorted { positions[FleetRoute($0), default: Int.max] < positions[FleetRoute($1), default: Int.max] }
        let grouped = Dictionary(grouping: orderedFleet, by: \.host_id)
        let hosts = grouped.compactMap { id, entries in
            entries.first.map { entry in
                let name = cleanHostDisplay(entry.host_name)
                return (id: id, title: entry.is_local ? "This Mac" : (name.isEmpty ? "Remote Host" : name), local: entry.is_local, entries: entries)
            }
        }.sorted { ($0.local ? 0 : 1, $0.title.lowercased(), $0.id) < ($1.local ? 0 : 1, $1.title.lowercased(), $1.id) }
        let showHostFilter = hosts.count > 1
        if !showHostFilter || !hosts.contains(where: { $0.id == menuHostFilter }) { menuHostFilter = nil }
        let visibleHosts = hosts.filter { menuHostFilter == nil || $0.id == menuHostFilter }
        let agentHeader = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 0))
        // Hub totals cover All Devices; a device filter counts only that device's routes.
        let counts = menuHostFilter == nil ? hubCounts : fleetCounts(visibleHosts.flatMap(\.entries))
        let sectionTitle = "LISTENING SESSIONS" + fleetCountSuffix(counts)
        let listeningLabel = textLabel(sectionTitle, NSRect(x: CitoMetrics.menuInset, y: CitoMetrics.inlineGap,
                                                            width: CitoMetrics.menuRailWidth, height: 0),
                                       size: CitoMetrics.sectionFont.pointSize, weight: .semibold, color: CitoPalette.secondaryText)
        agentHeader.frame.size.height = listeningLabel.frame.maxY + CitoMetrics.sectionGap
        agentHeader.addSubview(listeningLabel)
        host(agentHeader,id:"listening_sessions_header")
        let allHostsTitle = "All Devices"
        let byName = Dictionary(grouping: hosts, by: { $0.title.lowercased() })
        var usedNames = Set(byName.keys)
        usedNames.insert(allHostsTitle.lowercased())
        var nextOrdinal: [String: Int] = [:]
        let hostLabels = hosts.map { entry in
            let name = entry.title.lowercased()
            // Reserve every literal name before allocating suffixes, including names below this group.
            guard !entry.local, name == allHostsTitle.lowercased() || byName[name, default: []].count > 1 else {
                if entry.local { nextOrdinal[name] = 2 }
                return (entry.id, entry.title)
            }
            var ordinal = nextOrdinal[name, default: 1]
            while true {
                let title = "\(entry.title) (\(ordinal))"
                ordinal += 1
                if usedNames.insert(title.lowercased()).inserted {
                    nextOrdinal[name] = ordinal
                    return (entry.id, title)
                }
            }
        }
        let labels = Dictionary(uniqueKeysWithValues: hostLabels)
        if showHostFilter {
            let filter = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 30))
            let choices: [InventoryPicker.Choice] = [.init("", "All Devices")] + hostLabels.map { .init($0.0, $0.1) }
            let picker = InventoryPicker(frame: NSRect(x: CitoMetrics.menuInset, y: 3, width: CitoMetrics.menuRailWidth, height: 24),
                id: "fleet_device_picker", label: "Device", choices: choices, selected: menuHostFilter ?? "") { [weak self, weak filter] id in
                guard let self, let filter, let picker: InventoryPicker = findView(in: filter, id: "fleet_device_picker") else { return }
                guard canUseMountedMenuAction(picker) else {
                    picker.select(picker.itemArray.first { $0.identifier?.rawValue == (self.menuHostFilter ?? "") })
                    return
                }
                let hostID = id.isEmpty ? nil : id
                guard menuHostFilter != hostID else { return }
                menuHostFilter = hostID
                if let hostID, let key = renamingSessionKey,
                   !localFleet.contains(where: { $0.host_id == hostID && rowID($0) == key }) {
                    cancelSessionRename()
                }
                captureScrollOffsets()
                discardMountedMenuScroll = true
                menuScrollOffsets.removeValue(forKey: "active_scroll:\(targetHub)")
                menuScrollAnchors.removeValue(forKey: "active_scroll:\(targetHub)")
                rebuild(preservingEditor: true, allowMovingTrackedActions: true)
            }
            picker.menu?.delegate = menuPopover
            filter.addSubview(picker)
            host(filter, id: "fleet_host_filter")
        }
        let rowHeight = CitoMetrics.sessionCardHeight + CitoMetrics.sessionRowGap
        let viewportBudget = showAvailable && availableExpanded ? 4 * rowHeight : CitoMetrics.sessionViewportHeight
        let workspaceSupported = targetHubObj?.auth_mode == "oidc" && targetHubObj?.supports_workspace_scope == true
        let scopeAvailable = workspaceSupported && targetReadiness != .disabled && !targetReadiness.requiresAuthentication
        let visibleFleet = orderedFleet.filter { menuHostFilter == nil || menuHostFilter == $0.host_id }
        func height(_ entry: FleetEntry) -> CGFloat { rowHeight + (rowID(entry) == renamingSessionKey ? 8 : 0) }
        let heights = visibleFleet.map(height)
        var viewportHeight: CGFloat = 0
        for height in heights {
            guard viewportHeight + height <= viewportBudget else { break }
            viewportHeight += height
        }
        // End the resting viewport on a mounted session boundary.
        // Switch between inline and scrolled containment only after editing ends.
        let needsScroll = retainedRoot == nil ? heights.reduce(0, +) > viewportHeight : retainedScroll != nil
        let activeScroll = needsScroll ? makeMenuScroll(height: viewportHeight, retaining: retainedScroll) : nil
        let activeWidth = activeScroll?.contentSize.width ?? CitoMetrics.menuWidth
        // Reserve the system's legacy scrollbar before sizing rows. On SDKs
        // where legacy chrome takes 17pt instead of 15pt, give back the extra
        // margin rather than clipping fixed-size labels or controls.
        let railWidth: CGFloat = activeScroll?.scrollerStyle == .legacy ? 287 : 302
        let railInset = max(CitoMetrics.menuInset, (activeWidth - railWidth) / 2)
        func appendSession(_ listener: FleetEntry) {
            let id = rowID(listener)
            let pinned = autoListen && listener.listen_mode == "manual"
            let workspace = workspaceSupported && listener.scope == "workspace"
            let row = id == renamingSessionKey ? editingRow ?? NSView() : NSView()
            row.frame.size = NSSize(width: activeWidth, height: height(listener))
            for view in row.subviews where view !== editingField { view.removeFromSuperview() }
            activeRows.append((id: "session:\(id)", view: row))
            let titleX = railInset + 32
            let badge = makeHarnessBadge(NSRect(x: railInset, y: 11, width: 24, height: 24),
                radius: 6, iconInset: 5, harness: listener.harness, harnesses: map)
            badge.identifier = NSUserInterfaceItemIdentifier("session_badge:\(id)")
            row.addSubview(badge)
            let title = menuFleetTitle(listener, harnesses: map)
            let device = labels[listener.host_id] ?? (listener.is_local ? "This Mac" : "Remote Host")
            let message = makeSessionMessageControl(listener, hub: targetHubObj, id: id, height: 22)
            row.addSubview(message)
            let more = mountSessionActions(in: row, listener: listener, hub: targetHubObj, local: localListeners[listener.listener_id],
                id: id, title: title, device: device, pinned: pinned,
                canPin: listener.is_local && autoListen && listener.can_pin,
                canSetScope: listener.is_local && scopeAvailable && listener.can_set_scope)
            layoutBar(in: row, insetRight: railInset, y: 12, height: 22, trailing: [message, more])
            let textWidth = message.frame.minX - CitoMetrics.gap - titleX
            let cwd = listener.cwd.map { compactHomePath($0) } ?? ""
            let branch = sessionBranchSuffix(listener.branch)
            let about = listener.display_about ?? ""
            let offline = listener.availability == "DISCONNECTED_RETAINED"
            let identity = offline ? "\(device) · Offline" : device
            let location = cwd.isEmpty ? listener.branch.flatMap { branch.isEmpty ? nil : $0 } ?? "" : cwd + branch
            let detail = [identity, location, about].filter { !$0.isEmpty }.joined(separator: " — ")
            let fullLocation = listener.cwd.map { $0 + branch } ?? location
            let fullDetail = [identity, fullLocation, about].filter { !$0.isEmpty }.joined(separator: " — ")
            let path = textLabel(detail, NSRect(x: titleX, y: CitoMetrics.inlineGap, width: textWidth, height: 0),
                size: CitoMetrics.supportingText, color: CitoPalette.Status.neutral.textColor)
            let titleY = path.frame.maxY + CitoMetrics.inlineGap
            path.autoresizingMask.insert(.width)
            path.identifier = NSUserInterfaceItemIdentifier("session_detail:\(id)")
            path.showMenuOverflow(fullDetail)
            row.addSubview(path)

            if let draft = sessionRenameDraft, draft.key == id {
                let field: NSTextField
                if let existingRenameField {
                    field = existingRenameField
                } else {
                    field = EntryField(string: draft.text)
                    field.focusRingType = .none
                    field.bezelStyle = .roundedBezel
                    field.cell?.usesSingleLineMode = true
                    field.autoresizingMask.insert(.width)
                    field.identifier = NSUserInterfaceItemIdentifier("rename_field:\(id)")
                    field.setAccessibilityLabel("Conversation title")
                    field.delegate = self
                    field.font = .systemFont(ofSize: CitoMetrics.rowText)
                    field.setEntryPlaceholder("Conversation title")
                }
                field.frame = NSRect(x: titleX, y: titleY, width: textWidth, height: max(field.measuredIntrinsicHeight, CitoMetrics.majorSectionGap))
                field.isEditable = !draftEditFenceActive
                field.isSelectable = !draftEditFenceActive
                if field.superview !== row {
                    if field.stringValue != draft.text { field.stringValue = draft.text }
                    row.addSubview(field)
                }
                renameField = field
                if retainedRoot == nil && (existingRenameField == nil || renameSelection != nil) {
                    RunLoop.main.perform(inModes: [.common, .eventTracking]) { [weak self, weak field] in
                        guard let self, !self.draftEditFenceActive, let field, self.renameField === field, field.currentEditor() == nil else { return }
                        self.menuPopover.reveal(field)
                        field.window?.makeFirstResponder(field)
                        if let selection = renameSelection { (field.currentEditor() as? NSTextView)?.setSelectedRange(selection) }
                        else { field.selectText(nil) }
                    }
                }
            } else {
                let indicators: [(kind: String, symbol: String, label: String, tint: NSColor)] =
                    (pinned ? [("pinned", "pin.fill", "Pinned", CitoPalette.secondaryText)] : []) +
                    (workspace ? [("workspace", "person.2.fill", "Visible to everyone", CitoPalette.infoText)] : [])
                let titleFont = CitoMetrics.sectionFont
                let titleWidth = min(textWidth - CGFloat(indicators.count) * 14, measureTextWidth(title, font: titleFont) + CitoMetrics.inlineGap)
                let label = textLabel(title, NSRect(x: titleX, y: titleY, width: titleWidth, height: 0),
                    size: CitoMetrics.rowText, weight: .semibold)
                label.identifier = NSUserInterfaceItemIdentifier("session_title:\(id)")
                // The static text already exposes the authored title as its AXValue.
                label.setAccessibilityLabel(map[listener.harness]?.display_name ?? "Agent")
                label.showMenuOverflow()
                row.addSubview(label)
                for (index, indicator) in indicators.enumerated() {
                    let icon = NSImageView(frame: NSRect(x: label.frame.maxX + 4 + CGFloat(index) * 14,
                        y: floor(label.frame.midY - 5), width: 10, height: 10))
                    icon.identifier = NSUserInterfaceItemIdentifier("session_\(indicator.kind):\(id)")
                    icon.image = NSImage(systemSymbolName: indicator.symbol, accessibilityDescription: indicator.label)
                    icon.contentTintColor = indicator.tint
                    icon.toolTip = indicator.label
                    row.addSubview(icon)
                }
            }
        }
        visibleFleet.forEach(appendSession)
        hostRows(activeRows, in: activeScroll, id: "active_scroll")
        if activeScroll == nil {
            // All rows are visible again; a later scroll starts without a stale anchor.
            let key = "active_scroll:\(targetHub)"
            menuScrollOffsets.removeValue(forKey: key)
            menuScrollAnchors.removeValue(forKey: key)
        }
        if let revealSession, let activeScroll,
           let row = activeRows.first(where: { $0.id == "session:\(revealSession)" })?.view {
            // Restore the existing anchor first, then expose the entire changed row.
            let clip = activeScroll.contentView
            let viewport = clip.bounds
            let y = min(max(viewport.minY, row.frame.maxY - viewport.height), row.frame.minY)
            clip.scroll(to: NSPoint(x: viewport.minX, y: y))
            activeScroll.reflectScrolledClipView(clip)
        }
        if revealAvailable {
            let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 28))
            let guidance: String
            if visibleAvailable.contains(where: candidateCanListen) { guidance = "Choose + Listen below to connect a session." }
            else if !hubConnected { guidance = "Restore Hub access to start listening." }
            else if visibleAvailable.contains(where: { $0.needs_reload == true }) { guidance = "Reload a session below to enable Listen." }
            else { guidance = "Open a session in its app to enable Listen." }
            row.addSubview(textLabel(guidance, NSRect(x: 16, y: 6, width: CitoMetrics.menuWidth - 32, height: 16),
                                     color: CitoPalette.Status.neutral.textColor))
            host(row, id: "empty_listen_guidance")
        } else if sortedFleet.isEmpty {
                let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 92))
                let card = roundedView(NSRect(x: CitoMetrics.menuInset, y: 3, width: CitoMetrics.menuRailWidth, height: 86), radius: 10, color: CitoPalette.channelCardFill)
                let icon = NSImageView(frame: NSRect(x: 12, y: 22, width: 24, height: 24))
                icon.image = NSImage(systemSymbolName: "waveform.slash", accessibilityDescription: "No active listeners")
                icon.contentTintColor = CitoPalette.secondaryText; card.addSubview(icon)
                let textWidth = card.bounds.width - 52
                let title = textLabel("No agent sessions listening", NSRect(x: 44, y: 0, width: textWidth, height: 0),
                                      size: CitoMetrics.rowText, weight: .semibold)
                let subtitle: String
                if !hubConnected { subtitle = "Restore Hub access to start listening." }
                else if settings?.apps.contains(where: { $0.isConfigured }) == false { subtitle = "Connect your coding apps in Settings to start" }
                else { subtitle = "Open a coding session in your app or configure Human Channels" }
                let emptyHint = NSTextField(wrappingLabelWithString: subtitle)
                emptyHint.font = .systemFont(ofSize: CitoMetrics.supportingBodyText)
                emptyHint.textColor = CitoPalette.secondaryText
                emptyHint.frame = NSRect(x: 44, y: 30 + CitoMetrics.relatedGap, width: textWidth,
                                        height: emptyHint.measuredHeight(forWidth: textWidth))
                title.frame.origin.y = emptyHint.frame.maxY + CitoMetrics.inlineGap
                card.frame.size.height = title.frame.maxY + CitoMetrics.groupGap
                row.frame.size.height = card.frame.maxY + CitoMetrics.inlineGap
                card.addSubview(title)
                card.addSubview(emptyHint)
                let apps = MenuControl("Set Up Agent Apps…", frame:NSRect(x:0,y:8,width:0,height:22), paddingX: 7)
                apps.identifier=NSUserInterfaceItemIdentifier("empty_open_setup")
                menuState.navigationTargets[ObjectIdentifier(apps)] = { owner in
                    guard let live = currentAvailability(owner) else { return false }
                    return live.emptyFleet && live.rows.isEmpty
                }
                apps.pressed={ [weak self] in self?.closeStatusPopover(); self?.openSettingsPanel(tab: .apps) }
                card.addSubview(apps)
                let channels = MenuControl("Human Channels…", frame:NSRect(x:0,y:8,width:0,height:22), paddingX: 7)
                channels.identifier=NSUserInterfaceItemIdentifier("empty_open_channels")
                bindChannelsNavigation(channels, to: targetHubObj)
                card.addSubview(channels)
                layoutBar(in: card, insetLeft: 44, y: 8, height: 22, leading: [apps, channels])
                row.addSubview(card); host(row, id: "empty")
        }
        // Sessions available to listen from this Mac on the selected Hub.
        if showAvailable {
            let availHeader = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth,
                                                  height: CitoMetrics.majorSectionGap + CitoMetrics.sectionGap))
            availHeader.addSubview(separator(NSRect(x: CitoMetrics.menuInset, y: CitoMetrics.majorSectionGap + CitoMetrics.relatedGap,
                                                   width: CitoMetrics.menuRailWidth, height: 1)))
            let toggleAvailable = MenuControl("AVAILABLE ON THIS MAC · \(availableTotal)",
                frame: NSRect(x: 0, y: 0, width: 0, height: 22),
                leadingSymbol: availableExpanded ? "chevron.down" : "chevron.right", color: CitoPalette.secondaryText, radius: 6)
            toggleAvailable.identifier = NSUserInterfaceItemIdentifier("toggle_available")
            toggleAvailable.style = .subtleHeader
            toggleAvailable.label.font = CitoMetrics.sectionFont
            toggleAvailable.label.alignment = .left
            toggleAvailable.isEnabled = !revealAvailable
            menuState.navigationTargets[ObjectIdentifier(toggleAvailable)] = { owner in
                guard let live = currentAvailability(owner), live.expanded == availableExpanded else { return false }
                return !targetHub.isEmpty && (!live.emptyFleet || live.rows.isEmpty)
            }
            toggleAvailable.pressed = { [weak self] in
                guard let self = self else { return }
                self.availableCollapsed.toggle()
                self.rebuild(preservingEditor: true, allowMovingTrackedActions: true)
            }
            let autoTitle = autoListen ? "Auto-Listen: On" : "Auto-Listen: Off"
            let auto = MenuAutoListenButton(checkboxWithTitle: "Auto-Listen: Off", target: nil,
                                            action: #selector(MenuAutoListenButton.toggleDisplayedValue))
            auto.target = auto
            auto.controlSize = .small
            auto.font = .systemFont(ofSize: CitoMetrics.supportingText)
            auto.sizeToFit()
            let offWidth = auto.frame.width
            auto.title = "Auto-Listen: On"
            auto.sizeToFit()
            auto.frame.size.width = max(offWidth, auto.frame.width)
            auto.title = autoTitle
            auto.state = autoListen ? .on : .off
            auto.identifier = NSUserInterfaceItemIdentifier("toggle_auto_listen")
            auto.toolTip = "Automatically listen to eligible sessions on \(targetHub). Turning Auto-Listen off stops unpinned auto-listened sessions and keeps pinned sessions listening."
            auto.isEnabled = targetHubObj != nil
            auto.toggle = { [weak self, weak auto] in
                guard let self, let auto else { return }
                auto.state = autoListen ? .on : .off
                guard let hub = targetHubObj, canUseMountedMenuAction(auto) else { return }
                let priorBanner = visibleMenuBanner
                emitMenuAction(["op": "set_auto_listen", "enabled": !autoListen], on: hub)
                if visibleMenuBanner != priorBanner { rebuild(preservingEditor: true) }
            }
            availHeader.addSubview(toggleAvailable)
            availHeader.addSubview(auto)
            layoutBar(in: availHeader, y: CitoMetrics.inlineGap, height: 22, leading: [toggleAvailable], trailing: [auto])
            host(availHeader, id: "available_header")
            let discoveryBusy = discovery.contains { $0.status == "scanning" || $0.status == "error" }
            for item in discovery where item.status == "scanning" || item.status == "error" {
                let visual = resolveHarnessVisual(item.harness,harnesses:map)
                let text = item.status == "scanning" ? "\(visual.name) · Scanning sessions…" : "\(visual.name) · " + (item.error ?? "Session discovery failed. Try refreshing.")
                let label = textLabel(text,NSRect(x:46,y:4,width:CitoMetrics.menuWidth - 58,height:26),size:CitoMetrics.supportingText,color:item.status == "error" ? CitoPalette.dangerText : CitoPalette.secondaryText)
                label.maximumNumberOfLines = 0; label.lineBreakMode = .byWordWrapping; label.cell?.wraps = true
                label.frame.size.height = max(26, measureWrappedHeight(text, width: label.bounds.width, font: label.font!))
                let row = NSView(frame:NSRect(x:0,y:0,width:CitoMetrics.menuWidth,height:label.frame.height + 8))
                row.addSubview(label); host(row,id:"discovery:\(item.harness)")
            }
            if availableExpanded && !discoveryBusy && visibleAvailable.isEmpty && !localFleet.isEmpty {
                let message = autoListen ? "Auto-Listen is on — open sessions connect automatically" : "All sessions listening on \(targetHub)"
                let width = CitoMetrics.menuWidth - 48
                let font = NSFont.systemFont(ofSize: 11.5)
                let height = max(16, measureWrappedHeight(message, width: width, font: font))
                let emptyTarget = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: height + 12))
                let label = textLabel(message, NSRect(x: 24, y: 6, width: width, height: height), size: 11.5, color: CitoPalette.secondaryText)
                label.maximumNumberOfLines = 0; label.lineBreakMode = .byWordWrapping
                emptyTarget.addSubview(label)
                host(emptyTarget, id: "available_empty_target")
            }
            if let notice = summary?.notice {
                let caption = NSTextField(wrappingLabelWithString: notice)
                caption.font = .systemFont(ofSize: CitoMetrics.supportingText)
                caption.textColor = CitoPalette.secondaryText
                let width = CitoMetrics.menuWidth - 2 * CitoMetrics.majorSectionGap
                caption.frame = NSRect(x: CitoMetrics.majorSectionGap, y: CitoMetrics.inlineGap, width: width,
                                       height: caption.measuredHeight(forWidth: width))
                let feedback = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: caption.frame.maxY + CitoMetrics.relatedGap))
                feedback.addSubview(caption)
                host(feedback, id: "auto_listen_reload_status")
            }
        }
        if availableExpanded && !visibleAvailable.isEmpty {
            let groupsByHarness = Dictionary(grouping: visibleAvailable, by: \.harness)
            let orderedHarnesses = groupsByHarness.keys.sorted { a, b in
                let va = resolveHarnessVisual(a, harnesses: map)
                let vb = resolveHarnessVisual(b, harnesses: map)
                return va.order != vb.order ? va.order < vb.order : a < b
            }
            let groups = orderedHarnesses.map { harness in
                let key = "\(targetHub):\(harness)"
                return (harness: harness, items: groupsByHarness[harness]!, key: key, isCollapsed: collapsedGroups.contains(key),
                    visual: resolveHarnessVisual(harness, harnesses: map))
            }
            let groupHeight: CGFloat = 28
            let candidateBaseHeight: CGFloat = 44
            let maxAvailableHeight: CGFloat = 200
            let actionPadding: CGFloat = 7.5
            let reloadFont = NSFont.systemFont(ofSize: CitoMetrics.supportingText)
            let commands = visibleAvailable.filter(\.needs_reload).compactMap { $0.reloadCommand(in: map) }
            let listenTitles: [(String, String?)] = [("Listen", "plus"), ("Listening…", nil)]
            let copiedWidth = MenuControl.intrinsicWidth("✓ Copied", font: reloadFont, paddingX: actionPadding)
            let reloadWidth = min(CitoMetrics.menuWidth / 3, max(copiedWidth, commands.map {
                MenuControl.intrinsicWidth($0, font: reloadFont, leadingSymbol: "doc.on.doc", paddingX: actionPadding)
            }.max() ?? 0))
            // A text-only pending label fits the same slot with less inset than
            // the resting action, which also carries an icon.
            let listenPadding: CGFloat = 1
            let listenWidth = max(MenuControl.intrinsicWidth("Listen", leadingSymbol: "plus", paddingX: actionPadding),
                listenTitles.map { MenuControl.intrinsicWidth($0.0, leadingSymbol: $0.1, paddingX: listenPadding) }.max() ?? 0)
            let textInset = CitoMetrics.menuInset + max(reloadWidth, listenWidth) + 54
            func candidateHint(_ candidate: MenuInputs.MenuCandidate, harnessName: String) -> String? {
                guard candidate.needs_reload else { return nil }
                if let hint = candidate.reload_hint { return hint }
                if let command = candidate.reloadCommand(in: map) { return "Run \(command) in \(harnessName) to enable 1-click listen" }
                return "Reload \(harnessName) to enable 1-click listen"
            }
            func reloadHintHeight(_ hint: String?, textWidth: CGFloat) -> CGFloat {
                hint.map { max(14, measureWrappedHeight($0, width: textWidth, font: reloadFont)) } ?? 0
            }
            // Measure the inline stack first. Only an overflowing stack reserves room for a scroller.
            var inlineHeight = CGFloat(groups.count) * groupHeight
            for group in groups where !group.isCollapsed {
                inlineHeight += group.items.reduce(CGFloat(0)) { height, candidate in
                    height + candidateBaseHeight + reloadHintHeight(candidateHint(candidate, harnessName: group.visual.name),
                        textWidth: CitoMetrics.menuWidth - textInset)
                }
            }
            let scroll = inlineHeight > maxAvailableHeight ? makeMenuScroll(height: maxAvailableHeight) : nil
            let candidateWidth = scroll?.contentSize.width ?? CitoMetrics.menuWidth
            let actionRight = candidateWidth - CitoMetrics.menuInset
            let textWidth = candidateWidth - textInset
            var availableRows: [(id: String, view: NSView)] = []
            for (harness, items, groupKey, isCollapsed, visual) in groups {
                let openCount = items.filter { $0.needs_reload == true || candidateIsOpen($0) }.count
                let noun = openCount == items.count ? "open" : openCount == 0 ? "recent" : "sessions"
                let groupTitle = "\(visual.name) · \(items.count) \(noun)"
                let groupRow = NSView(frame: NSRect(x: 0, y: 0, width: candidateWidth, height: groupHeight))
                let groupControl = MenuControl(groupTitle, frame: NSRect(x: CitoMetrics.menuInset, y: 2, width: candidateWidth - 2 * CitoMetrics.menuInset, height: 24), radius: 6)
                groupControl.autoresizingMask.insert(.width)
                groupControl.identifier = NSUserInterfaceItemIdentifier("toggle_group:\(harness)")
                groupControl.setAccessibilityLabel(visual.tier == "experimental" ? "\(groupTitle) (Experimental)" : groupTitle)
                groupControl.style = .subtleHeader
                groupControl.symbolName = isCollapsed ? "chevron.right" : "chevron.down"
                let chev = NSImageView(frame: NSRect(x: 2, y: 8, width: 8, height: 8))
                chev.image = NSImage(systemSymbolName: isCollapsed ? "chevron.right" : "chevron.down", accessibilityDescription: nil)
                chev.contentTintColor = CitoPalette.secondaryText
                groupControl.addSubview(chev)
                groupControl.accessorySymbolView = chev
                let badge = makeHarnessBadge(NSRect(x: 14, y: 3, width: 18, height: 18),
                    radius: 5, iconInset: 3, harness: harness, harnesses: map)
                badge.toolTip = nil
                for child in badge.subviews { child.toolTip = nil }
                groupControl.addSubview(badge)
                groupControl.label.font = .systemFont(ofSize: CitoMetrics.supportingBodyText, weight: .semibold)
                groupControl.label.alignment = .left
                groupControl.label.autoresizingMask.insert(.width)
                groupControl.label.lineBreakMode = .byTruncatingMiddle
                let labelHeight = groupControl.label.measuredIntrinsicHeight
                groupControl.label.frame = NSRect(x: 34, y: floor((groupControl.bounds.height - labelHeight) / 2),
                                                  width: groupControl.bounds.width - 46, height: labelHeight)
                if visual.tier == "experimental" || groupControl.label.requiredSingleLineWidth > groupControl.label.bounds.width {
                    groupControl.toolTip = groupControl.accessibilityLabel()
                }
                menuState.navigationTargets[ObjectIdentifier(groupControl)] = { owner in
                    guard let live = currentAvailability(owner), live.expanded else { return false }
                    return owner.collapsedGroups.contains(groupKey) == isCollapsed && live.rows.contains { $0.harness == harness }
                }
                groupControl.pressed = { [weak self] in
                    guard let self = self else { return }
                    if self.collapsedGroups.contains(groupKey) { self.collapsedGroups.remove(groupKey) }
                    else { self.collapsedGroups.insert(groupKey) }
                    self.rebuild(preservingEditor: true, allowMovingTrackedActions: true)
                }
                groupRow.addSubview(groupControl)
                availableRows.append((id: "group:\(harness)", view: groupRow))
                if !isCollapsed {
                    for c in items {
                        let hintText = candidateHint(c, harnessName: visual.name)
                        let hintHeight = reloadHintHeight(hintText, textWidth: textWidth)
                        let rowHeight = candidateBaseHeight + hintHeight
                        let row = NSView(frame: NSRect(x: 0, y: 0, width: candidateWidth, height: rowHeight))
                        let shortCwd = compactHomePath(c.cwd)
                        let branchSuffix = sessionBranchSuffix(c.branch)
                        let candidateTitle = c.title ?? visual.name
                        let detailY = hintText == nil ? CitoMetrics.inlineGap : hintHeight + CitoMetrics.relatedGap
                        let location = textLabel(shortCwd + branchSuffix, NSRect(x: 46, y: detailY, width: textWidth, height: 0),
                                                 size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
                        let info = textLabel(candidateTitle, NSRect(x: 46, y: location.frame.maxY + CitoMetrics.inlineGap, width: textWidth, height: 0),
                                             size: CitoMetrics.rowText, weight: .medium)
                        location.autoresizingMask.insert(.width)
                        info.autoresizingMask.insert(.width)
                        location.lineBreakMode = .byTruncatingMiddle
                        location.identifier = NSUserInterfaceItemIdentifier("candidate_cwd:\(c.controlID)")
                        row.addSubview(location)
                        info.identifier=NSUserInterfaceItemIdentifier("candidate_title:\(c.controlID)")
                        row.addSubview(info)
                        availableRows.append((id: "candidate:\(c.controlID)", view: row))
                        if let hintText {
                            let hint = textLabel(hintText, NSRect(x: 46, y: CitoMetrics.inlineGap, width: textWidth, height: hintHeight),
                                                 size: CitoMetrics.supportingText, color: CitoPalette.warningText)
                            hint.autoresizingMask.insert(.width)
                            hint.maximumNumberOfLines = 0; hint.lineBreakMode = .byWordWrapping; hint.cell?.wraps = true
                            info.showMenuOverflow()
                            location.showMenuOverflow(c.cwd + branchSuffix)
                            hint.identifier=NSUserInterfaceItemIdentifier("candidate_hint:\(c.controlID)")
                            row.addSubview(hint)
                            guard let command = c.reloadCommand(in: map) else { continue }
                            let reload = MenuControl(command, frame: NSRect(x: actionRight - reloadWidth, y: floor((rowHeight-22)/2), width: reloadWidth, height: 22), leadingSymbol: "doc.on.doc", paddingX: actionPadding)
                            reload.autoresizingMask.insert(.minXMargin)
                            reload.reservedTitles = [(command, "doc.on.doc"), ("✓ Copied", nil)]
                            reload.label.font = reloadFont; reload.layoutContents()
                            let reloadID = "reload:\(c.controlID)"
                            let copyKey = TransientFeedbackStore.Key(.menuCopy, reloadID, authority: targetHub)
                            reload.identifier = NSUserInterfaceItemIdentifier(reloadID)
                            reload.toolTip = "Copy \(command) to paste in \(visual.name)"
                            reload.showFeedback(key: copyKey)
                            reload.pressed = { [weak self, weak reload] in
                                guard let self else { return }
                                self.copyText(command, control: reload, key: copyKey)
                                self.emit(["op":"refresh_available"])
                            }
                            row.addSubview(reload)
                            continue
                        }
                        let listenBtn = MenuControl("Listen", frame: NSRect(x: actionRight - listenWidth, y: floor((rowHeight-22)/2), width: listenWidth, height: 22), leadingSymbol: "plus", paddingX: listenPadding)
                        listenBtn.reservedTitles = listenTitles
                        listenBtn.autoresizingMask.insert(.minXMargin)
                        listenBtn.identifier = NSUserInterfaceItemIdentifier("listen:\(c.controlID)")
                        listenBtn.isEnabled = candidateCanListen(c)
                        if targetReadiness.requiresAuthentication {
                            listenBtn.toolTip = targetReadiness.detail
                        } else if !hubConnected {
                            listenBtn.toolTip = "Connect to the Hub to listen"
                        } else if !candidateIsOpen(c) {
                            listenBtn.toolTip = "Open this session to listen"
                        } else {
                            listenBtn.toolTip = "Start listening in \(candidateTitle)"
                        }
                        if isPending("listen_session", hub: targetHub, target: "\(c.harness):\(c.session_id)") { listenBtn.setPending("Listening…") }
                        info.showMenuOverflow()
                        location.showMenuOverflow(c.cwd + branchSuffix)
                        let listenRun = { [weak self, weak listenBtn] in
                            guard let self, let hub = targetHubObj, isCurrentMenuHub(hub),
                                  visibleMenuCandidates(for: targetHub, harnesses: harnessMap).contains(c) else { return }
                            listenBtn?.setPending("Listening…")
                            var action: [String: Any] = ["op": "listen_session", "harness": c.harness, "session_id": c.session_id, "cwd": c.cwd]
                            if let pid = c.endpoint_pid { action["endpoint_pid"] = pid }
                            emitMenuAction(action, on: hub)
                        }
                        listenBtn.pressed = listenRun; row.addSubview(listenBtn)
                    }
                }
            }
            hostRows(availableRows, in: scroll, id: "available_scroll")
            if availableTotal > visibleAvailable.count {
                let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 28))
                // Directory's unfiltered local query for the selected Hub is capped at 50.
                let directoryLimit = 50
                let title = availableTotal > directoryLimit
                    ? "Browse in Directory… (up to \(directoryLimit) of \(availableTotal))"
                    : "Show all \(availableTotal) in Directory…"
                let all = MenuControl(title, frame: NSRect(x: 0, y: 0, width: 0, height: 22))
                all.identifier = NSUserInterfaceItemIdentifier("show_all_available")
                menuState.navigationTargets[ObjectIdentifier(all)] = { owner in
                    guard let live = currentAvailability(owner), live.expanded, !live.rows.isEmpty,
                          let hub = owner.hubs.first(where: { $0.name == targetHub }) else { return false }
                    return owner.menuAvailability(for: hub, preview: live.rows, harnesses: owner.harnessMap).total > live.rows.count
                }
                all.pressed = { [weak self] in
                    guard let self else { return }
                    closeStatusPopover()
                    self.openAvailableDirectory(hub: targetHub)
                }
                row.addSubview(all)
                layoutBar(in: row, y: 3, height: 22, leading: [all])
                host(row, id: "available_more_row")
            }
        }
        if let candidate = UpdateCandidate(updateState) {
            let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 32))
            let text = "Update Available (\(candidate.versionLabel))"
            let label = textLabel(text, NSRect(x: 0, y: 0, width: 0, height: 16), weight: .semibold)
            label.identifier = NSUserInterfaceItemIdentifier("menu_update_label")
            let action = MenuControl(candidate.installsFromMenu ? "Update & Restart" : "Update…",
                                     frame: NSRect(x: 0, y: 0, width: 0, height: 24))
            action.identifier = NSUserInterfaceItemIdentifier("menu_update_action")
            action.style = .prominent
            action.isEnabled = !candidate.installsFromMenu || !updateBusy
            action.pressed = { [weak self] in
                self?.runMenuUpdate(candidate)
                self?.closeStatusPopover()
            }
            row.addSubview(label)
            row.addSubview(action)
            layoutBar(in: row, y: 4, height: 24, flexible: label, trailing: [action])
            label.showMenuOverflow()
            host(row, id: "menu_update_row")
        }
        let footer = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 36))
        if let hub = targetHubObj, !localFleet.isEmpty || autoListen {
            let title = "Stop This Mac · \(targetHub)"
            let stopAll = MenuControl(title, frame: NSRect(x: 12, y: 6, width: 0, height: 24), leadingSymbol: "stop.fill")
            stopAll.identifier = NSUserInterfaceItemIdentifier("stop_all")
            stopAll.maximumWidth = 166
            stopAll.label.lineBreakMode = .byTruncatingMiddle
            stopAll.reservedTitles = [(title, "stop.fill"), ("Stopping…", nil)]
            stopAll.style = .destructiveHover
            stopAll.toolTip = "Stop this Mac's agent sessions on \(targetHub) and turn off Auto-Listen. The inbox and other devices are unchanged."
            if isPending("unlisten_all", hub: targetHub) { stopAll.setPending("Stopping…") }
            stopAll.pressed = { [weak self] in self?.emitMenuAction(["op": "unlisten_all"], on: hub) }
            footer.addSubview(stopAll)
        }
        let quit = MenuControl("Quit Cito ⌘Q", frame: NSRect(x: 262, y: 6, width: 106, height: 24))
        quit.identifier = NSUserInterfaceItemIdentifier("quit")
        quit.style = .subtleHeader
        quit.pressed = { NSApp.terminate(nil) }
        let management = footer.subviews
        footer.addSubview(quit)
        layoutBar(in: footer, y: 6, height: 24, leading: management, trailing: [quit])
        host(footer, id: "footer")
        if let notice = visibleMenuBanner, !menuProjectionRepresents(notice) {
            let row = makeMenuDiagnosticRow(notice)
            row.identifier = NSUserInterfaceItemIdentifier("menu_error_row")
            root.addSubview(row, positioned: .above, relativeTo: header)
        }
        menuPopover.onMenuTrackingEnd = { [weak self] in self?.settleMenuTracking() }
        for row in root.subviews {
            for control in menuControls(in: row) {
                control.onHoverExit = { [weak self] _ in self?.settleMenuTracking() }
                guard row !== mountedMenuEntrances else { continue }
                if !control.label.isHidden, control.toolTip == control.label.stringValue,
                   control.label.requiredSingleLineWidth <= control.label.bounds.width {
                    control.toolTip = nil
                }
                guard let action = control.pressed else { continue }
                control.pressed = { [weak self, weak control] in
                    guard let self, let control, self.canUseMountedMenuAction(control) else { return }
                    action()
                }
            }
        }
        let screen = status?.button?.window?.screen ?? NSScreen.main
        menuPopover.layoutRows(maxHeight: (screen?.visibleFrame.height ?? 720) - 40)
        if let focusedID, let control: NSControl = findView(in: root, id: focusedID), control.canBecomeKeyView {
            root.window?.makeFirstResponder(control)
        }
    }
    private func makeMenuDeviceRow(_ hub: Hub) -> NSView {
        let inset = CitoMetrics.menuInset
        let gap = CitoMetrics.inlineGap
        let title: String
        switch hub.this_mac_human?.state {
        case .attached: title = "This Mac · Inbox attached"
        case .detached: title = "This Mac · Inbox detached"
        case .unknown, nil: title = "This Mac · Inbox attachment unavailable"
        }
        let label = textLabel(title, NSRect(x: inset, y: 0, width: CitoMetrics.menuRailWidth, height: 0),
                              size: CitoMetrics.rowText, weight: .semibold)
        label.identifier = NSUserInterfaceItemIdentifier("menu_device_status")
        let controlFrame = NSRect(x: 0, y: 0, width: 0, height: CitoMetrics.majorSectionGap)
        let channels = MenuControl("Human Channels…", frame: controlFrame, paddingX: gap)
        channels.identifier = NSUserInterfaceItemIdentifier("menu_human_channels")
        channels.style = .subtleHeader
        bindChannelsNavigation(channels, to: hub)
        var controls = [channels]
        if let device = hub.this_mac_human, device.state != .unknown {
            let attach = device.state == .detached
            let title = attach ? "Attach This Mac" : "Detach This Mac from Inbox"
            let symbol = attach ? nil : "rectangle.portrait.and.arrow.right"
            let pending = "Inbox change pending…"
            let button = MenuControl(title, frame: controlFrame, leadingSymbol: symbol, paddingX: gap)
            button.identifier = NSUserInterfaceItemIdentifier(attach ? "attach_inbox_device" : "detach_inbox_device")
            button.style = .subtleHeader
            button.toolTip = attach ? "Receive this Hub's Inbox on this Mac."
                : "Detach only this Mac's inbox from \(hub.name). Agent sessions, other devices, and channels stay attached."
            button.reservedTitles = [(title, symbol), (pending, nil)]
            button.isEnabled = hub.enabled && hub.action_authority != nil && (attach ? device.can_attach : device.can_detach)
            if isPending("set_human_device", hub: hub.name) { button.setPending(pending) }
            button.pressed = { [weak self] in
                guard let self, isCurrentMenuHub(hub) else { return }
                setHumanDevice(attach: attach, on: hub, from: .menu)
            }
            controls.insert(button, at: 0)
        }
        let height = gap * 2 + controlFrame.height + label.frame.height + CitoMetrics.relatedGap
        let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: height))
        label.frame.origin.y = height - gap - label.frame.height
        row.addSubview(label)
        controls.forEach(row.addSubview)
        layoutBar(in: row, y: gap, height: controlFrame.height, leading: Array(controls.dropLast()), trailing: [channels])
        return row
    }

    @objc func openDirectoryShortcut() {
        closeStatusPopover()
        if directoryVisible && (directoryPanel?.isKeyWindow == true || headless) { focusDirectorySearch() }
        else if confirmationSheet == nil { openDirectoryPanel() }
    }
    @objc func openMenuInbox() {
        guard confirmationSheet == nil else { return }
        closeStatusPopover()
        openDirectoryPanel(mode: .activity, firstActivityPage: true) { scope in
            let constrained = !scope.activity.hub.isEmpty || !scope.activity.query.trimmedWhitespace.isEmpty
            if unreadCount > 0, activityResultsUsable ? activityUnreadCount == 0 : constrained {
                scope.activity = .init()
                scope.activeActivityFilter = .unread
            }
        }
    }
    @objc func openSettingsShortcut() { closeStatusPopover(); openSettingsPanel() }
}
