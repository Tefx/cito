import AppKit

struct MenuState {
    var isOpen = false
    var dirty = true
    var rebuildDeferred = false
    var frozenFleetOrder: [Companion.FleetRoute]?
    var inspectedOtherHub: String?
    var iconVersions: [String: PluginIconVersion] = [:]
    fileprivate var deviceExpansion: [String: Bool] = [:]
    fileprivate var selectedApproval: ManagementApproval.ID?
    // Only navigation with a still-current destination can survive a deferred rebuild.
    fileprivate var navigationTargets: [ObjectIdentifier: (Companion) -> Bool] = [:]
}

struct MenuRenameDraft {
    let key: String
    let initialTitle: String
    var text: String
    let hub: Hub
    let target: SessionActionBuilder.Target
    let local: Listener?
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
    fileprivate let scroll = NSScrollView()
    // Rows can be retiled without a rebuild. Reserve enough height for wrapped
    // text in either scroller style; actual widths follow the clip view.
    fileprivate static let legacyGutter = NSScroller.scrollerWidth(for: .regular, scrollerStyle: .legacy)

    override init() {
        super.init()
        behavior = .transient
        animates = false
        scroll.drawsBackground = false
        scroll.scrollerStyle = .overlay
        rows.autoresizingMask = [.width]
        scroll.documentView = rows
        scroll.identifier = NSUserInterfaceItemIdentifier("menu_scroll")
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
        scroll.hasVerticalScroller = y + 4 > size.height
        contentSize = size
        scroll.frame.size = size
        scroll.tile()
        // Legacy scrollers occupy part of the popover. Follow the clip view
        // through both overflow changes and live scroller-style changes.
        rows.frame.size = NSSize(width: scroll.contentSize.width, height: y + 4)
        for row in rows.subviews {
            row.frame.size.width = rows.bounds.width
            row.autoresizingMask = [.width]
        }
        scroll.reflectScrolledClipView(scroll.contentView)
        rows.window?.recalculateKeyViewLoop()
    }
}

private extension Candidate {
    var controlID: String { "\(harness):" + OpaqueString(wrappedValue: session_id).controlComponent }

    func reloadCommand(in harnesses: [String: HarnessMeta]) -> String? {
        let command = harnesses[harness]?.reload_command
        // Never offer a conflicting legacy command from a mixed-generation frame.
        if let reload_command, let command, reload_command != command { return nil }
        return command ?? reload_command
    }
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
        NotificationCenter.default.addObserver(self, selector: #selector(menuManagementDidChange(_:)),
                                               name: Self.managementDidChange, object: self)
        let map = harnessMap
        menuState.frozenFleetOrder = hubs.flatMap { hub in
            menuFleet(for: hub.name, harnesses: map).map(FleetRoute.init)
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
            if renamingSessionKey == nil, hubs.count > 1,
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

    // Kept for the existing inspection consumer; Fleet actions use Fleet identity.
    func menuLocalSessionIDs(for hub: String) -> [String: String] {
        Dictionary(listeners.lazy.filter { $0.hub == hub }.map { ($0.listener_id, $0.scoped_id) },
                   uniquingKeysWith: { first, _ in first })
    }

    private func menuFleet(for hub: String, harnesses: [String: HarnessMeta]) -> [FleetEntry] {
        fleet.filter { $0.hub == hub && $0.harness != "human" && $0.is_self_principal }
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
        menuScrollOffsets.removeValue(forKey: hub)
        menuScrollAnchors.removeValue(forKey: hub)
        collapsedGroups = collapsedGroups.filter { !$0.hasPrefix(hub + ":") }
        dismissedAttentionHubs.remove(hub)
        menuState.frozenFleetOrder?.removeAll { $0.scopedID.hasPrefix(hub + ":") }
        if renderedScrollHub.isEmpty || renderedScrollHub == hub {
            discardMountedMenuScroll = true
            cancelSessionRename()
            inspectingSelectedHubAccount = false
            menuHostFilter = nil
            menuState.deviceExpansion.removeAll()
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
        let dismiss = MenuControl("", frame: NSRect(x: 0, y: 0, width: 26, height: 22), symbol: "xmark")
        let labelWidth = CitoMetrics.menuRailWidth - CitoMetrics.gap - dismiss.frame.width
        let labelHeight = label.measuredHeight(forWidth: labelWidth - StatusPopover.legacyGutter)
        let rowHeight = max(labelHeight, dismiss.frame.height) + CitoMetrics.relatedGap
        let row = WidthRelayoutView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: rowHeight))
        row.appearance = testAppearance
        row.addSubview(label)
        dismiss.identifier = NSUserInterfaceItemIdentifier("dismiss_menu_error")
        dismiss.style = .subtleHeader
        dismiss.toolTip = "Dismiss notice"; dismiss.setAccessibilityLabel("Dismiss notice")
        dismiss.pressed = { [weak self] in self?.menuBannerError = nil; self?.rebuild(preservingEditor: true, allowMovingTrackedActions: true) }
        row.addSubview(dismiss)
        row.layoutForWidth = { row in
            layoutBar(in: row, y: 0, height: rowHeight, flexible: label, trailing: [dismiss])
        }
        return row
    }

    func popoverWillClose(_ notification: Notification) {
        guard menuState.isOpen else { return }
        menuState.isOpen = false
        menuState.frozenFleetOrder = nil
        menuState.deviceExpansion.removeAll()
        menuState.inspectedOtherHub = nil
        NotificationCenter.default.removeObserver(self, name: Self.managementDidChange, object: self)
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

    private func menuSession(_ id: SessionActionBuilder.Target.ID, on hub: Hub) -> FleetEntry? {
        guard isCurrentMenuHub(hub) else { return nil }
        return fleet.first { row in
            row.hub == id.hub && row.is_self_principal && row.harness != "human" &&
                SessionActionBuilder.Target(menu: row, hub: hub).id == id
        }
    }

    func isCurrentMenuRename(_ draft: MenuRenameDraft) -> Bool {
        guard let row = menuSession(draft.target.id, on: draft.hub), row.can_rename,
              row.local_binding == draft.target.binding else { return false }
        guard let local = draft.local else { return !row.is_local }
        return row.is_local && row.session_id.map { $0.utf8.elementsEqual(local.session_id.utf8) } == true
    }

    func submitMenuRename(_ draft: MenuRenameDraft, title: String) {
        guard isCurrentMenuRename(draft) else { return }
        if let local = draft.local {
            var action: [String: Any] = ["op":"rename_session", "harness":local.harness,
                "session_id":local.session_id, "title":title]
            if draft.target.binding != nil { action["listener_id"] = local.listener_id }
            emitMenuAction(action, on: draft.hub, binding: draft.target.binding)
        } else if let authority = draft.target.authority {
            emitControl(.node(listenerID: draft.target.id.listenerID, action: .rename(title: title)), authority: authority, from: .menu)
        }
    }

    private func sessionActionEnabled(_ action: SessionActionBuilder.Action, target: SessionActionBuilder.Target,
                                      row: FleetEntry, rowID: String) -> Bool {
        switch action {
        case .message: return !draftEditFenceActive && confirmationSheet == nil
        case .copyAddress: return true
        case .rename where draftEditFenceActive || renamingSessionKey == rowID: return false
        default: break
        }
        let authority = target.authority
        if row.is_local {
            guard (authority != nil) == (target.binding != nil) else { return false }
            if case .visibility = action {
                return !isPending("set_scope", hub: row.hub, target: row.listener_id)
            }
            return true
        }
        guard let authority, authority.instance != nil else { return false }
        let subject: ManagementSubject
        if case .attachment = action, let host = target.id.host { subject = .attachment(.init(wrappedValue: target.id.listenerID), host) }
        else { subject = .node(.init(wrappedValue: target.id.listenerID)) }
        return !isManagementPending(.control, authority: authority, subject: subject)
    }

    private func performSessionAction(_ action: SessionActionBuilder.Action, target: SessionActionBuilder.Target,
                                      row: FleetEntry, hub: Hub, id: String, title: String) {
        switch action {
        case .message:
            closeStatusPopover()
            openDirectoryPanel()
            openComposer(target: target.id.scopedID, hub: target.id.hub, displayTarget: target.copyAddress.wrappedValue)
        case .copyAddress(let address):
            if copyText(address.wrappedValue) { recordDirectoryReference(scopedID: target.id.scopedID) }
        case .rename:
            let local = row.is_local ? listeners.first {
                $0.hub == row.hub && $0.listener_id.utf8.elementsEqual(row.listener_id.utf8) && $0.local_binding == target.binding
            } : nil
            let initial = row.title ?? title
            let draft = MenuRenameDraft(key: id, initialTitle: initial, text: initial, hub: hub, target: target, local: local)
            guard isCurrentMenuRename(draft) else { return }
            cancelSessionRename()
            sessionRenameDraft = draft
            rebuild(revealSession: id)
        case .visibility(let scope) where row.is_local:
            emitMenuAction(["op":"set_scope", "listener_id":target.id.listenerID, "scope":scope.rawValue],
                           on: hub, binding: target.binding)
        case .attachment(let action) where row.is_local:
            // Preserve local stop and policy behavior when the Hub is unreachable.
            if action == .stop, let sessionID = row.session_id {
                var fields: [String: Any] = ["op":"unlisten_session", "harness":row.harness, "session_id":sessionID]
                if target.binding != nil { fields["listener_id"] = target.id.listenerID }
                emitMenuAction(fields, on: hub, binding: target.binding)
            } else if action != .stop {
                emitMenuAction(["op":"set_listen_mode", "listener_id":target.id.listenerID,
                                "listen_mode":action == .pin ? "manual" : "auto"], on: hub, binding: target.binding)
            }
        case .visibility, .attachment:
            guard let command = action.controlCommand(for: target), let authority = target.authority else { return }
            emitControl(command, authority: authority, expectedBinding: target.binding.map(ControlBindingExpectation.bound), from: .menu)
        }
    }

    private func makeSessionActions(_ row: FleetEntry, hub: Hub, id: String, title: String, device: String) -> [NSControl] {
        let displayed = SessionActionBuilder.Target(menu: row, hub: hub)
        let name = "Manage \(title) on \(device)"
        let current: (SessionActionBuilder.Target.ID) -> SessionActionBuilder.Target? = { [weak self] key in
            guard let self, let live = hubs.first(where: { $0.name == hub.name }),
                  let row = menuSession(key, on: hub) else { return nil }
            return .init(menu: row, hub: live)
        }
        let enabled: (SessionActionBuilder.Action) -> Bool = { [weak self] action in
            self?.sessionActionEnabled(action, target: displayed, row: row, rowID: id) == true
        }
        let run: (SessionActionBuilder.Action, SessionActionBuilder.Target) -> Void = { [weak self] action, target in
            guard let self, let live = menuSession(target.id, on: hub),
                  menuHostFilter == nil || menuHostFilter == live.host_id else { return }
            performSessionAction(action, target: target, row: live, hub: hub, id: id, title: title)
        }
        var controls: [NSControl] = []
        if displayed.canMessage {
            let message = MenuControl("Message", frame: NSRect(x: 0, y: 0, width: 0, height: 22), paddingX: 3)
            message.identifier = NSUserInterfaceItemIdentifier("message:\(id)")
            message.style = .subtleHeader
            message.isEnabled = enabled(.message)
            menuState.navigationTargets[ObjectIdentifier(message)] = { _ in current(displayed.id) == displayed && enabled(.message) }
            message.pressed = { run(.message, displayed) }
            controls.append(message)
        }
        guard let target = SessionActionBuilder.target(for: .pointer, clicked: displayed, selected: nil),
              let menu = SessionActionBuilder.menu(for: target, current: current, isEnabled: enabled, perform: run) else { return controls }
        // The inline button and keyboard-accessible menu share the same target.
        let heading = NSMenuItem(title: "…", action: nil, keyEquivalent: "")
        heading.toolTip = target.canSetVisibility ? target.visibility.map { "\(name) · Visibility: \($0.title)" } ?? name : name
        menu.insertItem(heading, at: 0)
        menu.delegate = menuPopover
        for item in menu.items {
            switch item.identifier?.rawValue {
            case "copy": item.toolTip = displayed.copyAddress.wrappedValue
            case "stop": item.toolTip = "Stop only this session and keep it stopped. Auto-Listen on \(row.hub) stays unchanged."
            case "pin":
                let lifetime = harnessMap[row.harness]?.idle_timeout_ms != nil
                    ? "Unpinned sessions auto-retire after the idle timeout."
                    : "Unpinned sessions stay listening while their endpoint is available; no idle timeout applies."
                item.toolTip = lifetime + " Pinned sessions stay listening when Auto-Listen is turned off."
            default: break
            }
        }
        let picker = InventoryPicker(frame: NSRect(x: 0, y: 0, width: 38, height: 22),
            id: "more:\(id)", label: name, choices: [], selected: "") { [weak menu] command in
            guard let item = menu?.items.first(where: { $0.identifier?.rawValue == command }),
                  item.isEnabled, let action = item.action else { return }
            NSApp.sendAction(action, to: item.target, from: item)
        }
        picker.pullsDown = true
        picker.menu = menu
        picker.select(heading)
        controls.append(picker)
        return controls
    }

    private func bindChannelsNavigation(_ control: MenuControl, to hub: Hub?) {
        menuState.navigationTargets[ObjectIdentifier(control)] = { owner in
            hub.map { owner.isCurrentMenuHub($0) } ?? owner.effectiveTargetHub.isEmpty
        }
        control.pressed = { [weak self] in self?.configureHumanChannels(on: hub?.name ?? "") }
    }

    private func captureScrollOffsets() {
        let key = renderedScrollHub
        let offset = menuPopover.scroll.contentView.bounds.origin
        menuScrollOffsets[key] = offset
        let top = menuPopover.rows.subviews.first { $0.frame.maxY > offset.y }
        menuScrollAnchors[key] = top.flatMap { row in
            row.identifier.map { ($0.rawValue, offset.y - row.frame.minY) }
        }
    }

    private func makeMenuEntrances() -> NSView {
        let height = CitoMetrics.majorSectionGap + CitoMetrics.relatedGap
        let row = WidthRelayoutView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: height))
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
        let buttons = entries.map { id, title, symbol, action in
            let button = MenuControl(title, frame: .zero, leadingSymbol: symbol, inlineBadge: id == "open_activity" ? unreadBadge : nil)
            button.identifier = NSUserInterfaceItemIdentifier(id)
            button.label.font = font
            button.label.alignment = .left
            button.label.identifier = NSUserInterfaceItemIdentifier("\(id)_title")
            button.style = .subtleHeader
            button.pressed = action
            row.addSubview(button)
            if id == "open_settings" { button.setHelp("Settings (⌘, in Cito)") }
            return button
        }
        let divider = separator(.zero)
        row.addSubview(divider)
        row.layoutForWidth = { row in
            let width = row.bounds.width - 2 * CitoMetrics.menuInset
            divider.frame = NSRect(x: CitoMetrics.menuInset, y: 0, width: width, height: 1)
            let slack = (width - 2 * CitoMetrics.gap - minimums.reduce(0, +)) / CGFloat(buttons.count)
            var x = CitoMetrics.menuInset
            for (button, minimum) in zip(buttons, minimums) {
                button.frame = NSRect(x: x, y: CitoMetrics.inlineGap, width: minimum + slack, height: CitoMetrics.majorSectionGap)
                x = button.frame.maxX + CitoMetrics.gap
            }
        }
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
            let autoListen: Bool?
            let available: Int
            let reloadNotice: String?
            let active, offline: Int?
            let listening, paused, inboxCurrent: Bool
            let inboxID: String?
            let revision: Int?
            let device: ThisMacHuman?
            let attachments: [ChannelAttachment]?
        }
        let selected: Selection?
        let choices: [InventoryPicker.Choice]
        // The picker captures every destination, including collapsed Hub drawers.
        let pickerAuthorities: [ControlAuthority]
        let attention: [String]
        let expanded: Drawer?
        let listeners: [Listener]
        let fleet: [FleetEntry]
        let candidates: [Candidate]
        let approvals: [MenuApproval]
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
        let candidates = menuCandidates(for: target, harnesses: map)
        let selected = hubs.first { $0.name == target }.map { hub in
            let paused = hub.human_paused == true
            let summary = menuAvailability(for: hub, preview: candidates, harnesses: map)
            return MenuInputs.Selection(hub: drawer(hub), account: hub.user,
                workspace: hub.supportsSessionVisibility, autoListen: hub.auto_listen,
                available: summary.total, reloadNotice: summary.notice, active: hub.fleet_active_count, offline: hub.fleet_offline_count,
                listening: hub.human_availability == "ACTIVE", paused: paused, inboxCurrent: paused && hub.human_state_status == "current",
                inboxID: paused ? hub.human_listener_id : nil, revision: paused ? hub.human_control_revision : nil,
                device: hub.this_mac_human, attachments: hub.attachments)
        }
        let attention = hubs.filter(needsAttention)
        return .init(selected: selected, choices: menuHubChoices(),
            pickerAuthorities: hubs.count > 1 ? hubs.map(ControlAuthority.init) : [],
            attention: attention.map(\.name), expanded: attention.first { $0.name == menuState.inspectedOtherHub }.map(drawer),
            listeners: listeners.filter { $0.hub == target && $0.harness != "human" },
            fleet: fleet.filter { $0.hub == target && $0.is_self_principal }
                .map { menuState.isOpen ? $0.withoutRecency : $0 },
            candidates: candidates, approvals: menuApprovals,
            discovery: discovery.filter { $0.status == "scanning" || $0.status == "error" },
            harnesses: harnesses, configured: settings?.apps.contains(where: \.isConfigured) == true)
    }

    private func menuAvailability(for hub: Hub, preview: [Candidate],
                                  harnesses: [String: HarnessMeta]) -> (total: Int, notice: String?) {
        // Legacy frames without totals describe their entire inventory inline.
        // For a bounded union, only the preview can justify a specific command.
        let rows = hub.available_count == nil || hub.needs_reload_count == nil
            ? available.filter { $0.listening_hubs?.contains(hub.name) != true } : preview
        let total = hub.available_count ?? rows.count
        guard hub.readiness == .connected, hub.auto_listen == true else { return (total, nil) }
        let pending = rows.filter { $0.needs_reload == true }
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

    private func menuCandidates(for target: String, harnesses: [String: HarnessMeta]) -> [Candidate] {
        // The producer sends a union, not a per-Hub list. Scope the preview
        // before applying the per-Hub display limit.
        let eligible = available.filter { target.isEmpty || $0.listening_hubs?.contains(target) != true }
        let groups = Dictionary(grouping: eligible, by: \.harness)
        let ordered = groups.keys.sorted {
            (harnesses[$0]?.order ?? Int.max, $0) < (harnesses[$1]?.order ?? Int.max, $1)
        }
        return Array((0..<8).lazy.flatMap { index in
            ordered.compactMap { harness -> Candidate? in
                guard let group = groups[harness], group.indices.contains(index) else { return nil }
                return group[index]
            }
        }.prefix(8)).map { candidate in
            // Both render equality and the mounted Listen action compare the selected Hub's slice.
            var row = candidate
            row.listening_hubs = nil
            row.generic_title = candidate.generic_title == true || candidate.title_fallback_hubs?.contains(target) == true
            row.title_fallback_hubs = nil
            return row
        }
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
            menuState.deviceExpansion.removeAll()
        }
        guard menuState.isOpen || renderingForInspection else { return }
        menuState.iconVersions = menuIconVersions
        menuState.navigationTargets.removeAll(keepingCapacity: true)
        let map = harnessMap
        let sortedFleet = menuFleet(for: targetHub, harnesses: map)
        let localSessionIDs = menuLocalSessionIDs(for: targetHub)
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
        if let key = renamingSessionKey, !sortedFleet.contains(where: { $0.can_rename && rowID($0) == key }) {
            cancelSessionRename()
        }
        // Keep the focused field's entire mounted ancestry, not just the NSTextField.
        // Moving the field across a clip view would end IME editing.
        let root = menuPopover.rows
        let focusedID = (root.window?.firstResponder as? NSControl)?.identifier?.rawValue
        let editingField = preservingEditor && renameField?.currentEditor() != nil ? renameField : nil
        let editingRow = editingField?.superview as? WidthRelayoutView
        let retainedRoot = editingField.flatMap { field in root.subviews.first { field.isDescendant(of: $0) } }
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
            let limit: CGFloat = hubs.count > 1 ? 140 : CitoMetrics.menuWidth - CitoMetrics.menuInset - subtitleX - 26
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
        func hubSettingsDestination(_ hub: Hub) -> HubReadiness.Recovery {
            hub.readiness.recovery == .editHub ? .editHub : .hubSettings
        }
        for hub in hubs {
            let attention = showsAttentionDrawer(hub)
            let current = hub.name == targetHub
            let account = current && inspectingSelectedHubAccount && !needsAttention(hub)
            guard attention || account else { continue }
            if !current {
                let expanded = menuState.inspectedOtherHub == hub.name
                let disclosure = MenuControl("\(hub.name) · \(hub.readiness.label)",
                    frame: NSRect(x: CitoMetrics.menuInset, y: 2, width: CitoMetrics.menuRailWidth, height: 24),
                    leadingSymbol: expanded ? "chevron.down" : "chevron.right", color: CitoPalette.Status.warning.textColor)
                disclosure.autoresizingMask = [.width]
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
                guard owner.isCurrentMenuHub(hub, selected: current),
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
            if hub.error != nil || detail.requiredSingleLineWidth > detail.bounds.width - StatusPopover.legacyGutter {
                if attention { detail.identifier = NSUserInterfaceItemIdentifier("hub_error:\(hub.name)") }
                detail.maximumNumberOfLines = 0; detail.lineBreakMode = .byWordWrapping
                let width = CitoMetrics.menuRailWidth
                let height = measureWrappedHeight(statusText, width: width - StatusPopover.legacyGutter, font: detail.font ?? .systemFont(ofSize: 11))
                detail.frame = NSRect(x: 12, y: 32, width: width, height: height)
                drawer.frame.size.height = height + 40
            }
            host(drawer, id: "\(account ? "account_drawer" : "drawer"):\(hub.name)")
            if let notice = menuRecoveryDiagnostic(for: hub) {
                host(makeMenuDiagnosticRow(notice, inline: true), id: "menu_recovery_error:\(hub.name)")
            }
        }
        if let hub = humanHub {
            let details = MenuControl("Hub Options", frame: NSRect(x: 0, y: 0, width: 22, height: 22), symbol: "ellipsis.circle")
            details.identifier = NSUserInterfaceItemIdentifier("menu_hub_options")
            let help = "\(hub.name) · \(hub.readiness.label) · Inspect account and Hub options"
            details.setAccessibilityLabel(help)
            details.toolTip = help
            let opensAttention = needsAttention(hub)
            menuState.navigationTargets[ObjectIdentifier(details)] = { owner in
                owner.isCurrentMenuHub(hub) && owner.hubs.contains {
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
            picker.autoresizingMask = [.width]
            picker.menu?.delegate = menuPopover
            picker.isEnabled = hubs.count > 1
            menuState.navigationTargets[ObjectIdentifier(picker)] = { [weak picker, displayedHubs = hubs] owner in
                guard owner.hubs.count > 1, owner.isCurrentMenuHub(hub),
                      let name = picker?.selectedItem?.identifier?.rawValue,
                      let destination = displayedHubs.first(where: { $0.name == name }) else { return false }
                return owner.isCurrentMenuHub(destination, selected: false)
            }
            if hubs.count > 1 || hub.is_builtin != true || needsAttention(hub) { header.addSubview(picker) }
            header.addSubview(details)
            layoutBar(in: header, y: 8, height: 24, trailing: [details])
        }
        let targetHubObj = humanHub
        let hubConnected = targetReadiness == .connected
        let visibleAvailable = menuCandidates(for: targetHub, harnesses: map)
        let summary = targetHubObj.map { menuAvailability(for: $0, preview: visibleAvailable, harnesses: map) }
        let availableTotal = summary?.total ?? visibleAvailable.count
        func candidateIsOpen(_ candidate: Candidate) -> Bool {
            candidate.endpoint_pid != nil || map[candidate.harness]?.pid_bound == false
        }
        func candidateCanListen(_ candidate: Candidate) -> Bool {
            hubConnected && candidate.needs_reload != true && candidateIsOpen(candidate)
        }
        let showAvailable = !visibleAvailable.isEmpty || !targetHub.isEmpty
        let revealAvailable = sortedFleet.isEmpty && !visibleAvailable.isEmpty
        let availableExpanded = revealAvailable || !availableCollapsed
        func currentAvailability(_ owner: Companion) -> (rows: [Candidate], emptyFleet: Bool, expanded: Bool)? {
            guard targetHubObj.map({ owner.isCurrentMenuHub($0) }) ?? owner.effectiveTargetHub.isEmpty else { return nil }
            let map = owner.harnessMap
            let rows = owner.menuCandidates(for: targetHub, harnesses: map)
            let empty = owner.menuFleet(for: targetHub, harnesses: map).isEmpty
            return (rows, empty, (empty && !rows.isEmpty) || !owner.availableCollapsed)
        }
        let autoListen = targetHubObj?.auto_listen == true
        host(entrances ?? makeMenuEntrances(), id: "directory_row")
        refreshMenuUnreadBadge()
        refreshMenuDirectoryShortcut()
        if let strip = makeApprovalStrip() { host(strip, id: "pending_approval_strip") }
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
        let positions = Dictionary((menuState.frozenFleetOrder ?? []).enumerated().map { ($0.element, $0.offset) },
                                   uniquingKeysWith: { first, _ in first })
        // Stable sorting leaves routes that arrived during tracking at the end of their group.
        let orderedFleet = sortedFleet.sorted { positions[FleetRoute($0), default: Int.max] < positions[FleetRoute($1), default: Int.max] }
        let hosts = humanHub.map { menuDevices(on: $0, sessions: orderedFleet) } ?? []
        let showHostFilter = hosts.count >= 2
        if !showHostFilter || !hosts.contains(where: { $0.id == menuHostFilter }) { menuHostFilter = nil }
        let visibleHosts = hosts.filter { $0.local || menuHostFilter == nil || $0.id == menuHostFilter }
        let agentHeader = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 0))
        // Hub totals cover All Devices; a device filter counts only that device's routes.
        let counts = menuHostFilter == nil ? hubCounts : fleetCounts(hosts.filter { $0.id == menuHostFilter }.flatMap(\.sessions))
        let sectionTitle = "LISTENING SESSIONS" + fleetCountSuffix(counts)
        let listeningLabel = textLabel(sectionTitle, NSRect(x: CitoMetrics.menuInset, y: CitoMetrics.inlineGap,
                                                            width: CitoMetrics.menuRailWidth, height: 0),
                                       size: CitoMetrics.sectionFont.pointSize, weight: .semibold, color: CitoPalette.secondaryText)
        agentHeader.frame.size.height = listeningLabel.frame.maxY + CitoMetrics.sectionGap
        listeningLabel.autoresizingMask = [.width]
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
                   !orderedFleet.contains(where: { $0.host_id == hostID && rowID($0) == key }) {
                    cancelSessionRename()
                }
                rebuild(preservingEditor: true, allowMovingTrackedActions: true)
            }
            picker.menu?.delegate = menuPopover
            picker.scrollReceiver = menuPopover.scroll
            if let hub = humanHub {
                menuState.navigationTargets[ObjectIdentifier(picker)] = { [weak picker] owner in
                    guard owner.isCurrentMenuHub(hub), let id = picker?.selectedItem?.identifier?.rawValue else { return false }
                    let current = owner.menuDevices(on: hub, sessions: owner.menuFleet(for: hub.name, harnesses: owner.harnessMap))
                    return current.count >= 2 && (id.isEmpty || current.contains { $0.id == id })
                }
            }
            picker.autoresizingMask = [.width]
            filter.addSubview(picker)
            host(filter, id: "fleet_host_filter")
        }
        let rowHeight = CitoMetrics.sessionCardHeight + CitoMetrics.sessionRowGap
        let railInset: CGFloat = 19
        func appendSession(_ listener: FleetEntry, device: String, deviceAuto: Bool?, hub: Hub) {
            let id = rowID(listener)
            let pinned = deviceAuto == true && listener.listen_mode == "manual"
            let workspace = listener.scope == SessionVisibility.everyone.rawValue
            let row = (id == renamingSessionKey ? editingRow : nil) ?? WidthRelayoutView()
            row.frame.size = NSSize(width: CitoMetrics.menuWidth, height: rowHeight + (id == renamingSessionKey ? 8 : 0))
            for view in row.subviews where view !== editingField { view.removeFromSuperview() }
            host(row, id: "session:\(id)")
            let titleX = railInset + 32
            let badge = makeHarnessBadge(NSRect(x: railInset, y: 11, width: 24, height: 24),
                radius: 6, iconInset: 5, harness: listener.harness, harnesses: map)
            badge.identifier = NSUserInterfaceItemIdentifier("session_badge:\(id)")
            row.addSubview(badge)
            let title = menuFleetTitle(listener, harnesses: map)
            let actions = makeSessionActions(listener, hub: hub, id: id, title: title, device: device)
            actions.forEach(row.addSubview)
            for case let picker as InventoryPicker in actions { picker.scrollReceiver = menuPopover.scroll }
            layoutBar(in: row, insetRight: railInset, y: 12, height: 22, trailing: actions)
            let actionStart = actions.first?.frame.minX ?? (row.bounds.width - railInset)
            let textWidth = actionStart - CitoMetrics.gap - titleX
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
                let titleWidth = measureTextWidth(title, font: titleFont) + CitoMetrics.inlineGap
                let label = textLabel(title, NSRect(x: titleX, y: titleY, width: textWidth, height: 0),
                    size: CitoMetrics.rowText, weight: .semibold)
                label.identifier = NSUserInterfaceItemIdentifier("session_title:\(id)")
                // The static text already exposes the authored title as its AXValue.
                label.setAccessibilityLabel(map[listener.harness]?.display_name ?? "Agent")
                row.addSubview(label)
                let icons = indicators.map { indicator in
                    let icon = NSImageView(frame: NSRect(x: 0, y: floor(label.frame.midY - 5), width: 10, height: 10))
                    icon.identifier = NSUserInterfaceItemIdentifier("session_\(indicator.kind):\(id)")
                    icon.image = NSImage(systemSymbolName: indicator.symbol, accessibilityDescription: indicator.label)
                    icon.contentTintColor = indicator.tint
                    icon.toolTip = indicator.label
                    row.addSubview(icon)
                    return icon
                }
                row.layoutForWidth = { _ in
                    label.frame.size.width = min(path.frame.width - CGFloat(icons.count) * 14, titleWidth)
                    label.showMenuOverflow()
                    path.showMenuOverflow(fullDetail)
                    for (index, icon) in icons.enumerated() {
                        icon.frame.origin.x = label.frame.maxX + 4 + CGFloat(index) * 14
                    }
                }
            }
        }
        var mountedRename = false
        if let hub = humanHub {
            for device in visibleHosts {
                let filtered = menuHostFilter == device.id
                let showSessions = menuHostFilter == nil || filtered
                let expanded = showSessions && (filtered || (menuState.deviceExpansion[device.id]
                    ?? (device.local || (hosts.count <= 3 && device.online))))
                let name = labels[device.id] ?? device.title
                let header = makeFleetDeviceHeader(device, on: hub, name: name, expanded: expanded,
                    canToggle: showSessions && !filtered && !device.sessions.isEmpty)
                host(header, id: "fleet_device:\(device.id)")
                if device.local { host(makeMenuDeviceRow(hub), id: "menu_device_row") }
                if expanded {
                    for session in device.sessions {
                        if rowID(session) == renamingSessionKey { mountedRename = true }
                        appendSession(session, device: name, deviceAuto: device.autoListen, hub: hub)
                    }
                }
            }
        }
        if !mountedRename && renamingSessionKey != nil {
            cancelSessionRename()
            retainedRoot?.removeFromSuperview()
        }
        if revealAvailable {
            let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 28))
            let guidance: String
            if visibleAvailable.contains(where: candidateCanListen) { guidance = "Choose + Listen below to connect a session." }
            else if !hubConnected { guidance = "Restore Hub access to start listening." }
            else if visibleAvailable.contains(where: { $0.needs_reload == true }) { guidance = "Reload a session below to enable Listen." }
            else { guidance = "Open a session in its app to enable Listen." }
            let label = textLabel(guidance, NSRect(x: 16, y: 6, width: CitoMetrics.menuWidth - 32, height: 16),
                                  color: CitoPalette.Status.neutral.textColor)
            label.autoresizingMask = [.width]
            row.addSubview(label)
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
                                        height: emptyHint.measuredHeight(forWidth: textWidth - StatusPopover.legacyGutter))
                title.frame.origin.y = emptyHint.frame.maxY + CitoMetrics.inlineGap
                card.frame.size.height = title.frame.maxY + CitoMetrics.groupGap
                row.frame.size.height = card.frame.maxY + CitoMetrics.inlineGap
                card.autoresizingMask = [.width]
                title.autoresizingMask = [.width]
                emptyHint.autoresizingMask = [.width]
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
            let divider = separator(NSRect(x: CitoMetrics.menuInset, y: CitoMetrics.majorSectionGap + CitoMetrics.relatedGap,
                                           width: CitoMetrics.menuRailWidth, height: 1))
            divider.autoresizingMask = [.width]
            availHeader.addSubview(divider)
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
            availHeader.addSubview(toggleAvailable)
            layoutBar(in: availHeader, y: CitoMetrics.inlineGap, height: 22, leading: [toggleAvailable])
            host(availHeader, id: "available_header")
            let discoveryBusy = discovery.contains { $0.status == "scanning" || $0.status == "error" }
            for item in discovery where item.status == "scanning" || item.status == "error" {
                let visual = resolveHarnessVisual(item.harness,harnesses:map)
                let text = item.status == "scanning" ? "\(visual.name) · Scanning sessions…" : "\(visual.name) · " + (item.error ?? "Session discovery failed. Try refreshing.")
                let label = textLabel(text,NSRect(x:46,y:4,width:CitoMetrics.menuWidth - 58,height:26),size:CitoMetrics.supportingText,color:item.status == "error" ? CitoPalette.dangerText : CitoPalette.secondaryText)
                label.autoresizingMask = [.width]
                label.maximumNumberOfLines = 0; label.lineBreakMode = .byWordWrapping; label.cell?.wraps = true
                label.frame.size.height = max(26, label.measuredHeight(forWidth: label.bounds.width - StatusPopover.legacyGutter))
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
            let actionPadding: CGFloat = 7.5
            let reloadFont = NSFont.systemFont(ofSize: CitoMetrics.supportingText)
            let commands = visibleAvailable.filter { $0.needs_reload == true }.compactMap { $0.reloadCommand(in: map) }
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
            func candidateHint(_ candidate: Candidate, harnessName: String) -> String? {
                guard candidate.needs_reload == true else { return nil }
                if let hint = candidate.reload_hint { return hint }
                if let command = candidate.reloadCommand(in: map) { return "Run \(command) in \(harnessName) to enable 1-click listen" }
                return "Reload \(harnessName) to enable 1-click listen"
            }
            func reloadHintHeight(_ hint: String?, textWidth: CGFloat) -> CGFloat {
                hint.map { max(14, measureWrappedHeight($0, width: textWidth - StatusPopover.legacyGutter, font: reloadFont)) } ?? 0
            }
            let candidateWidth = CitoMetrics.menuWidth
            let actionRight = candidateWidth - CitoMetrics.menuInset
            let textWidth = candidateWidth - textInset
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
                groupControl.titleInsets = (leading: badge.frame.maxX + 2, trailing: 12)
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
                host(groupRow, id: "group:\(harness)")
                if !isCollapsed {
                    for c in items {
                        let hintText = candidateHint(c, harnessName: visual.name)
                        let hintHeight = reloadHintHeight(hintText, textWidth: textWidth)
                        let rowHeight = candidateBaseHeight + hintHeight
                        let row = NSView(frame: NSRect(x: 0, y: 0, width: candidateWidth, height: rowHeight))
                        let shortCwd = compactHomePath(c.cwd)
                        let branchSuffix = sessionBranchSuffix(c.branch)
                        let candidateTitle = c.generic_title == true ? visual.name : c.title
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
                        host(row, id: "candidate:\(c.controlID)")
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
                                  menuCandidates(for: targetHub, harnesses: harnessMap).contains(c) else { return }
                            listenBtn?.setPending("Listening…")
                            var action: [String: Any] = ["op": "listen_session", "harness": c.harness, "session_id": c.session_id, "cwd": c.cwd]
                            if let pid = c.endpoint_pid { action["endpoint_pid"] = pid }
                            emitMenuAction(action, on: hub)
                        }
                        listenBtn.pressed = listenRun; row.addSubview(listenBtn)
                    }
                }
            }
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

        let quit = MenuControl("Quit Cito ⌘Q", frame: NSRect(x: 262, y: 6, width: 106, height: 24))
        quit.identifier = NSUserInterfaceItemIdentifier("quit")
        quit.style = .subtleHeader
        quit.pressed = { NSApp.terminate(nil) }
        footer.addSubview(quit)
        layoutBar(in: footer, y: 6, height: 24, trailing: [quit])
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
        let scroll = menuPopover.scroll
        let offset = menuScrollOffsets[targetHub]?.y ?? 0
        let y = menuScrollAnchors[targetHub].flatMap { anchor in
            root.subviews.first { $0.identifier?.rawValue == anchor.rowId }.map { $0.frame.minY + anchor.deltaY }
        } ?? offset
        scroll.contentView.scroll(to: scroll.contentView.constrainBoundsRect(NSRect(x: 0, y: y,
            width: scroll.contentSize.width, height: scroll.contentSize.height)).origin)
        scroll.reflectScrolledClipView(scroll.contentView)
        if let revealSession, let row = root.subviews.first(where: { $0.identifier?.rawValue == "session:\(revealSession)" }) {
            menuPopover.reveal(row)
        } else if let focusedID, let control: NSControl = findView(in: root, id: focusedID), control.canBecomeKeyView {
            root.window?.makeFirstResponder(control)
        }
    }
    struct MenuApproval: Equatable {
        let approval: ManagementApproval
        let pending: Bool
    }

    private var menuApprovals: [MenuApproval] {
        pendingApprovals.map { approval in
            let id = approval.settlement.approval_id
            return .init(approval: approval, pending: isManagementPending(.approvalDecide, authority: approval.hub_authority,
                         subject: .approval(.init(wrappedValue: id))))
        }
    }

    @objc private func menuManagementDidChange(_ notification: Notification) {
        rebuild(preservingEditor: true)
    }

    private func canDecideMenuApproval(_ approval: ManagementApproval) -> Bool {
        guard let live = menuApprovals.first(where: { $0.approval.id == approval.id }), live.approval == approval,
              !live.pending, approval.settlement.expiresAt > Date(),
              let hub = managementHub(approval.hub), hub.action_authority == approval.hub_authority else { return false }
        return hub.can_manage_trust == true
    }

    private func makeApprovalStrip() -> NSView? {
        let rows = menuApprovals
        guard let displayed = rows.first(where: { $0.approval.id == menuState.selectedApproval }) ?? rows.first else {
            menuState.selectedApproval = nil
            return nil
        }
        let approval = displayed.approval
        let card = roundedView(NSRect(x: CitoMetrics.menuInset, y: 3, width: CitoMetrics.menuRailWidth, height: 57),
                               radius: 8, color: CitoPalette.warningSurface)
        let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 63))
        card.autoresizingMask = [.width]
        row.addSubview(card)
        let title = rows.count == 1 ? "1 Pending Approval" : "\(rows.count) Pending Approvals"
        let headline = textLabel(title, NSRect(x: 8, y: 33, width: card.bounds.width - 16, height: 0),
                                 size: CitoMetrics.rowText, weight: .semibold)
        headline.autoresizingMask = [.width]
        card.addSubview(headline)
        let review = MenuControl("Review", frame: NSRect(x: 0, y: 0, width: 0, height: 23))
        let deny = MenuControl("Deny", frame: review.frame)
        review.identifier = NSUserInterfaceItemIdentifier("menu_approval_review")
        deny.identifier = NSUserInterfaceItemIdentifier("menu_approval_deny")
        review.style = .prominent
        deny.style = .destructiveHover
        for button in [review, deny] {
            button.isEnabled = canDecideMenuApproval(approval)
            button.setHelp("\(button.label.stringValue) the selected request on \(approval.hub)")
            menuState.navigationTargets[ObjectIdentifier(button)] = { $0.canDecideMenuApproval(approval) }
            card.addSubview(button)
        }
        review.pressed = { [weak self] in self?.reviewMenuApproval(approval) }
        deny.pressed = { [weak self] in
            guard let self, canDecideMenuApproval(approval), decideApproval(approval, decision: .deny, from: .menu) != nil else { return }
            rebuild(preservingEditor: true, allowMovingTrackedActions: true)
        }
        let choices = rows.enumerated().map { index, item in
            InventoryPicker.Choice(String(index), rows.count == 1 ? item.approval.hub : "\(index + 1). \(item.approval.hub)")
        }
        let picker = InventoryPicker(frame: NSRect(x: 0, y: 0, width: 100, height: 23), id: "menu_approval_picker",
            label: "Approval request", choices: choices, selected: String(rows.firstIndex(of: displayed) ?? 0)) { [weak self] value in
            guard let self, let index = Int(value), rows.indices.contains(index),
                  pendingApprovals.contains(rows[index].approval) else { return }
            menuState.selectedApproval = rows[index].approval.id
            rebuild(preservingEditor: true, allowMovingTrackedActions: true)
        }
        picker.isEnabled = rows.count > 1
        picker.menu?.delegate = menuPopover
        picker.scrollReceiver = menuPopover.scroll
        card.addSubview(picker)
        layoutBar(in: card, insetLeft: 8, insetRight: 8, y: 6, height: 23, flexible: picker, trailing: [review, deny])
        return row
    }

    private func reviewMenuApproval(_ approval: ManagementApproval) {
        guard confirmationSheet == nil, canDecideMenuApproval(approval) else { return }
        // The review owns the exact request even if the Inbox has a different
        // filter or the menu reselects its Hub while the popover is closed.
        openMenuInbox()
        guard directoryVisible, let parent = directoryPanel else { return }
        let alert = NSAlert()
        alert.messageText = "Review Management Request"
        let close = alert.addButton(withTitle: "Close")
        close.identifier = NSUserInterfaceItemIdentifier("confirmation_cancel")
        var display = ApprovalCardView.Display()
        let route = fleet.filter { $0.hub == approval.hub && $0.is_self_principal }
        switch approval.target {
        case .node(let id, _), .attachment(let id, _, _):
            if let target = route.first(where: { $0.listener_id.utf8.elementsEqual(id.utf8) }) {
                display.targetName = menuFleetTitle(target, harnesses: harnessMap)
            }
        case .device: break
        }
        switch approval.target {
        case .attachment(_, let host, _), .device(let host, _, _):
            if let target = route.first(where: { $0.host_id.utf8.elementsEqual(host.utf8) }) {
                display.hostName = target.is_local ? "This Mac" : cleanHostDisplay(target.host_name)
            }
        case .node: break
        }
        let card = ApprovalCardView(approval: approval, display: display, width: 390) { [weak self, weak parent] reviewed, decision in
            guard let self, canDecideMenuApproval(reviewed), decideApproval(reviewed, decision: decision, from: .menu) != nil else { return false }
            cancelConfirmationSheet(for: parent)
            return true
        }
        if card.frame.height > 320 {
            let scroll = NSScrollView(frame: NSRect(x: 0, y: 0, width: card.frame.width, height: 320))
            scroll.scrollerStyle = .overlay
            scroll.hasVerticalScroller = true
            scroll.documentView = card
            alert.accessoryView = scroll
        } else { alert.accessoryView = card }
        presentConfirmationSheet(alert, over: parent, binding: .init(isCurrent: { [weak self] in
            self?.canDecideMenuApproval(approval) == true
        }, showStaleNotice: { [weak self] in self?.showStaleMenuManagementNotice() })) { _ in }
    }

    private struct MenuDevice {
        let hostID: String?
        let title: String
        let local: Bool
        let online: Bool
        let sessions: [FleetEntry]
        let autoListen: Bool?
        let status: DeviceControlStatus?
        let canSetAuto: Bool

        var id: String { hostID ?? "this-mac" }
    }

    private func menuDevices(on hub: Hub, sessions: [FleetEntry]) -> [MenuDevice] {
        // Human device routes allow management even with no agent sessions.
        let routes = fleet.filter { $0.hub == hub.name && $0.is_self_principal && $0.harness == "human" }
        let local = sessions.filter(\.is_local)
        let localHost = local.first?.host_id ?? routes.first(where: \.is_local)?.host_id
            ?? hub.attachments?.first(where: { $0.is_local == true })?.host_id
        let thisMac = MenuDevice(hostID: localHost, title: "This Mac", local: true, online: hub.readiness == .connected,
            sessions: local, autoListen: hub.auto_listen, status: nil, canSetAuto: hub.enabled && hub.auto_listen != nil)
        let remote = Dictionary(grouping: (routes + sessions).filter { !$0.is_local && !$0.host_id.isEmpty }) {
            OpaqueString(wrappedValue: $0.host_id)
        }
        return [thisMac] + remote.compactMap { key, rows -> MenuDevice? in
            guard let first = rows.first else { return nil }
            let id = key.wrappedValue
            let status = rows.compactMap(\.device_control).first { $0.host_id.utf8.elementsEqual(id.utf8) }
            let name = cleanHostDisplay(first.host_name)
            return MenuDevice(hostID: id, title: name.isEmpty ? "Remote Device" : name, local: false,
                online: rows.contains { $0.availability == "ACTIVE" }, sessions: rows.filter { $0.harness != "human" },
                autoListen: status?.desired_auto_listen ?? status?.reported_auto_listen, status: status,
                canSetAuto: hub.action_authority?.instance != nil && rows.contains { $0.device_can_manage == true } &&
                    status?.supports_remote_management == true && status?.supports_policy_cas == true)
        }.sorted { ($0.title.lowercased(), $0.id) < ($1.title.lowercased(), $1.id) }
    }

    private func menuStopSnapshot(on hub: Hub, device: MenuDevice) -> DeviceStopSnapshot? {
        guard isCurrentMenuHub(hub), hub.enabled, let authority = hub.action_authority,
              let host = device.hostID, !host.isEmpty else { return nil }
        if !device.local {
            guard device.canSetAuto, device.online, hub.readiness == .connected, authority.hub == hub.name,
                  !isManagementPending(.control, authority: authority, subject: .device(.init(wrappedValue: host))),
                  let status = device.status else { return nil }
            return DeviceStopSnapshot.remote(authority: authority, status: status)
        }
        guard let incarnation = hub.this_mac_human?.binding, let auto = hub.auto_listen else { return nil }
        let local = listeners.filter { $0.hub == hub.name && $0.harness != "human" }
        var affected = Set<DeviceStopSnapshot.Attachment>()
        for row in local {
            guard row.host_id == host, let binding = row.local_binding else { return nil }
            affected.insert(.init(listenerID: row.listener_id, incarnation: .local(binding)))
        }
        guard auto || !affected.isEmpty else { return nil }
        return .init(authority: authority, hostID: host, deviceIncarnation: .local(incarnation), affected: affected,
                     autoListen: .init(enabled: auto, desiredRevision: nil, stopAllRevision: nil))
    }

    private func showStaleMenuManagementNotice() {
        showStandaloneBanner("The request or device changed. Review the current details before trying again.",
                             surface: .menu, op: "review_management", hub: effectiveTargetHub, advisory: true)
        rebuild(preservingEditor: true)
    }

    private func makeFleetDeviceHeader(_ device: MenuDevice, on hub: Hub, name: String, expanded: Bool,
                                       canToggle: Bool) -> NSView {
        let row = WidthRelayoutView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 30))
        let variant = device.local ? "this_mac" : device.id
        let title = textLabel(device.local ? "THIS MAC" : name, NSRect(x: 0, y: 0, width: 0, height: 16),
                              weight: .semibold)
        title.identifier = NSUserInterfaceItemIdentifier("fleet_device_name:\(variant)")
        title.lineBreakMode = .byTruncatingMiddle
        let status = textLabel(device.online ? "Online" : "Offline", NSRect(x: 0, y: 0, width: 0, height: 16),
                               color: CitoPalette.secondaryText)
        status.identifier = NSUserInterfaceItemIdentifier("fleet_device_status:\(variant)")
        status.frame.size.width = ceil(status.requiredSingleLineWidth)
        let count = textLabel(String(device.sessions.count), NSRect(x: 0, y: 0, width: 0, height: 16),
                              color: CitoPalette.secondaryText)
        count.font = .monospacedDigitSystemFont(ofSize: CitoMetrics.supportingText, weight: .medium)
        count.identifier = NSUserInterfaceItemIdentifier("fleet_device_count:\(variant)")
        count.setAccessibilityLabel("\(device.sessions.count) listening sessions")
        count.frame.size.width = max(12, ceil(count.requiredSingleLineWidth))
        let disclosure = MenuControl("", frame: NSRect(x: 0, y: 0, width: 19, height: 22),
                                     symbol: expanded ? "chevron.down" : "chevron.right")
        disclosure.identifier = NSUserInterfaceItemIdentifier("fleet_device_toggle:\(variant)")
        disclosure.style = .subtleHeader
        disclosure.isEnabled = canToggle
        disclosure.setAccessibilityLabel("\(expanded ? "Collapse" : "Expand") \(name)")
        disclosure.pressed = { [weak self] in
            guard let self else { return }
            if expanded, let draft = sessionRenameDraft, draft.target.id.host?.wrappedValue == device.hostID {
                guard !draftEditFenceActive else { return }
                cancelSessionRename()
            }
            menuState.deviceExpansion[device.id] = !expanded
            rebuild(preservingEditor: true, allowMovingTrackedActions: true)
        }
        func currentDevice(_ owner: Companion) -> (Hub, MenuDevice)? {
            guard owner.isCurrentMenuHub(hub), let live = owner.hubs.first(where: { $0.name == hub.name }),
                  let current = owner.menuDevices(on: live, sessions: owner.menuFleet(for: live.name, harnesses: owner.harnessMap))
                    .first(where: { $0.local == device.local && $0.id.utf8.elementsEqual(device.id.utf8) }) else { return nil }
            return (live, current)
        }
        let autoTitle = device.autoListen.map { $0 ? "Auto: On" : "Auto: Off" } ?? "Auto: —"
        let auto = MenuControl(autoTitle, frame: NSRect(x: 0, y: 0, width: 0, height: 22), paddingX: 5)
        auto.identifier = NSUserInterfaceItemIdentifier("fleet_device_auto:\(variant)")
        auto.reservedTitles = [("Auto: On", nil), ("Auto: Off", nil), ("Auto: —", nil)]
        auto.style = .subtleHeader
        auto.setHelp("Toggle Auto-Listen on \(name). Turning it off keeps pinned sessions listening.")
        auto.isEnabled = device.canSetAuto && device.autoListen != nil
        if device.local, isPending("set_auto_listen", hub: hub.name) { auto.isEnabled = false }
        if !device.local, let authority = hub.action_authority, let host = device.hostID,
           isManagementPending(.control, authority: authority, subject: .device(.init(wrappedValue: host))) { auto.isEnabled = false }
        auto.pressed = { [weak self] in
            guard let self, let (live, updated) = currentDevice(self), updated.canSetAuto,
                  let enabled = device.autoListen, updated.autoListen == enabled else { return }
            if device.local {
                guard !isPending("set_auto_listen", hub: live.name) else { return }
                emitMenuAction(["op":"set_auto_listen", "enabled":!enabled], on: live)
            } else if let host = device.hostID, let authority = live.action_authority,
                      let revision = device.status?.desired_revision, updated.status?.desired_revision == revision {
                guard !isManagementPending(.control, authority: authority, subject: .device(.init(wrappedValue: host))) else { return }
                emitControl(.device(hostID: host, action: .setAutoListen(enabled: !enabled)), authority: authority,
                            expectedRevision: revision, from: .menu)
            }
            rebuild(preservingEditor: true, allowMovingTrackedActions: true)
        }
        let snapshot = menuStopSnapshot(on: hub, device: device)
        let menu = NSMenu()
        let heading = NSMenuItem(title: "…", action: nil, keyEquivalent: "")
        heading.toolTip = "Manage \(name)"
        menu.addItem(heading)
        menu.autoenablesItems = false
        menu.delegate = menuPopover
        let options = InventoryPicker(frame: NSRect(x: 0, y: 0, width: 38, height: 22),
            id: "fleet_device_options:\(variant)", label: "Manage \(name)", choices: [], selected: "") { [weak menu] key in
            guard let item = menu?.items.first(where: { $0.identifier?.rawValue == key }),
                  item.isEnabled, let action = item.action else { return }
            NSApp.sendAction(action, to: item.target, from: item)
        }
        options.pullsDown = true
        options.menu = menu
        options.select(heading)
        options.scrollReceiver = menuPopover.scroll
        menu.addCommand("Stop All Sessions on \(name)…", id: "stop_all", enabled: snapshot != nil && !isPending("unlisten_all", hub: hub.name),
                        help: snapshot == nil ? "An exact stop preview is not available for this device." : nil) { [weak self] in
            guard let self, let snapshot, confirmationSheet == nil, !draftEditFenceActive,
                  !isPending("unlisten_all", hub: hub.name) else { return }
            let current = { [weak self] in
                guard let self, let (live, updated) = currentDevice(self) else { return nil as DeviceStopSnapshot? }
                return menuStopSnapshot(on: live, device: updated)
            }
            guard current() == snapshot else { showStaleMenuManagementNotice(); return }
            closeStatusPopover()
            if !directoryVisible { openDirectoryPanel() }
            guard directoryVisible, let parent = directoryPanel else { return }
            confirmStopAll(on: parent, deviceName: name, snapshot: snapshot, current: current,
                showStaleNotice: { [weak self] in self?.showStaleMenuManagementNotice() }) { [weak self] accepted in
                guard let self, accepted.authority == hub.action_authority else { return }
                switch accepted.deviceIncarnation {
                case .local: emitMenuAction(["op":"unlisten_all"], on: hub)
                case .remote:
                    guard let action = accepted.remoteAction else { return }
                    emitMenuAction(action, on: hub)
                }
            }
        }
        [disclosure, title, count, status, auto, options].forEach(row.addSubview)
        // Reserve fixed controls and status before allocating hostname space.
        row.layoutForWidth = { row in
            layoutBar(in: row, y: 4, height: 22, leading: [disclosure], flexible: title,
                      trailing: [count, status, auto, options])
            title.showMenuOverflow()
        }
        return row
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
        label.autoresizingMask = [.width]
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
        let row = WidthRelayoutView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: height))
        label.frame.origin.y = height - gap - label.frame.height
        row.addSubview(label)
        controls.forEach(row.addSubview)
        row.layoutForWidth = { row in
            layoutBar(in: row, y: gap, height: controlFrame.height, leading: Array(controls.dropLast()), trailing: [channels])
        }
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
