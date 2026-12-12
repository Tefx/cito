import AppKit

struct MenuState {
    var isOpen = false
    var dirty = true
    var rebuildDeferred = false
    weak var hubStrip: SegmentedPillStrip?
    var frozenFleetOrder: [Companion.FleetRoute]?
}

extension Companion: NSMenuDelegate {
    private var menuUnreadBadge: String { unreadCount > 99 ? "99+ unread" : "\(unreadCount) unread" }

    private var mountedMenuEntrances: NSView? {
        cardMenu.items.lazy.compactMap(\.view).first { $0.identifier?.rawValue == "directory_row" }
    }

    private func menuControls(in view: NSView) -> [MenuControl] {
        if let control = view as? MenuControl { return [control] }
        return view.subviews.flatMap(menuControls(in:))
    }

    private var hoveredMenuControl: MenuControl? {
        guard let control = MenuControl.activeHovered,
              cardMenu.items.contains(where: { $0.view.map { control.isDescendant(of: $0) } == true }) else { return nil }
        return control
    }

    func uniqueSessionCount(for hub: String = "") -> Int {
        Dictionary(grouping: listeners.filter { $0.harness != "human" && (hub.isEmpty || $0.hub == hub) }, by: \.harness)
            .values.reduce(0) { $0 + Set($1.map { $0.session_id }).count }
    }
    var humanListening: Bool { hubs.first { $0.name == effectiveTargetHub }?.human_availability == "ACTIVE" }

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

    private func menuLocalSessionIDs(for hub: String) -> [String: String] {
        // The field-editor delegate resolves the local Listener key, which can omit
        // the default Hub. Copy history uses the fully scoped FleetEntry route.
        Dictionary(listeners.lazy.filter { $0.hub == hub }.map { ($0.listener_id, $0.scoped_id) },
                   uniquingKeysWith: { first, _ in first })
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

    private func menuFleetTitle(_ entry: FleetEntry, harnesses: [String: HarnessMeta]) -> String {
        let app = harnesses[entry.harness]?.display_name ?? entry.harness
        return normalizedSessionTitle(entry.title ?? app, displayTitle: entry.display_title,
            useAppTitle: entry.use_app_title, appName: app)
    }

    func menuProjectionRepresents(_ diagnostic: Diagnostic) -> Bool {
        guard let owner = diagnostic.owner, !diagnostic.advisory, showsMenuHubControls,
              owner.requestID == nil || owner.op == "hub_action" else { return false }
        let message = diagnostic.message.trimmedWhitespace
        return hubs.contains { hub in
            guard (owner.hub.isEmpty || owner.hub == hub.name), showsAttentionDrawer(hub) else { return false }
            let prefix = "\(hub.name) · "
            let detail = message.hasPrefix(prefix) ? String(message.dropFirst(prefix.count)) : message
            return hub.representsDiagnostic(detail)
        }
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
            if hubs.first(where: { $0.name == hub })?.url.isEmpty == false { expandedSessionActions.removeAll() }
            inspectingSelectedHubAccount = false
            menuHostFilter = nil
        }
        menuState.dirty = true
    }

    func updateMenuErrorRow() {
        if let item = cardMenu.items.first(where: { $0.view?.identifier?.rawValue == "menu_error_row" }) {
            cardMenu.removeItem(item)
        }
        guard let notice = visibleMenuBanner else { return }
        let message = notice.message
        if let op = notice.owner?.op, Self.updateOps.contains(op), !notice.advisory,
           mountedUpdates != nil || updateState?.error == message { return }
        let label = NSTextField(wrappingLabelWithString: message)
        label.font = .systemFont(ofSize: 10)
        label.textColor = notice.advisory ? CitoPalette.warningText : CitoPalette.dangerText
        label.toolTip = message
        let inset = CitoMetrics.menuInset
        let dismissWidth: CGFloat = 26, dismissHeight: CGFloat = 22
        let dismissX = CitoMetrics.menuWidth - inset - dismissWidth
        let labelWidth = dismissX - CitoMetrics.gap - inset
        let labelHeight = label.measuredHeight(forWidth: labelWidth)
        let rowHeight = max(labelHeight, dismissHeight) + 6
        let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: rowHeight))
        row.identifier = NSUserInterfaceItemIdentifier("menu_error_row")
        row.appearance = testAppearance
        label.frame = NSRect(x: inset, y: (rowHeight - labelHeight) / 2, width: labelWidth, height: labelHeight)
        row.addSubview(label)
        let dismiss = MenuControl("", frame: NSRect(x: dismissX, y: (rowHeight - dismissHeight) / 2, width: dismissWidth, height: dismissHeight), symbol: "xmark")
        dismiss.identifier = NSUserInterfaceItemIdentifier("dismiss_menu_error")
        dismiss.style = .subtleHeader
        dismiss.toolTip = "Dismiss notice"; dismiss.setAccessibilityLabel("Dismiss notice")
        dismiss.pressed = { [weak self] in self?.menuBannerError = nil; self?.rebuild(preservingEditor: true, allowMovingTrackedActions: true) }
        row.addSubview(dismiss)
        let item = NSMenuItem(); item.view = row
        cardMenu.insertItem(item, at: min(1, cardMenu.numberOfItems))
    }

    func menuWillOpen(_ menu: NSMenu) {
        MenuControl.clearHoverWhere { $0.enclosingMenuItem != nil || ($0.window !== self.directoryPanel && $0.window !== self.settingsPanel) }
        menuState.isOpen = true
        let map = harnessMap
        menuState.frozenFleetOrder = hubs.flatMap { hub in
            menuFleet(for: hub.name, localSessionIDs: menuLocalSessionIDs(for: hub.name), harnesses: map).map(FleetRoute.init)
        }
        MenuControl.menuTracking = true
        emit(["op": "open_menu"], userInitiated: false)
        // A fleet-only frame can change the next opening's order without dirtying the menu.
        rebuild()
    }
    func menuDidClose(_ menu: NSMenu) {
        // A native menu command may be delivered after tracking has ended.
        if menuState.dirty {
            let entrances = mountedMenuEntrances
            menu.items.compactMap(\.view).filter { $0 !== entrances }
                .flatMap(menuControls(in:)).forEach { $0.pressed = nil }
        }
        menuState.isOpen = false
        menuState.frozenFleetOrder = nil
        if inspectingSelectedHubAccount {
            inspectingSelectedHubAccount = false
            menuState.dirty = true
        }
        MenuControl.menuTracking = false
        if !expandedSessionActions.isEmpty {
            expandedSessionActions.removeAll()
            menuState.dirty = true
        }
        if renamingSessionKey != nil {
            if draftRestartRequest != nil || draftEditFenceActive || mountedUpdates?.isConfirmingInstall == true {
                if let field = renameField { syncLiveDraftEditors(only: field) }
            } else {
                cancelSessionRename()
                menuState.dirty = true
            }
        }
        emit(["op": "close_menu"], userInitiated: false)
        MenuControl.clearHoverWhere { $0.enclosingMenuItem != nil || ($0.window !== self.directoryPanel && $0.window !== self.settingsPanel) }
    }

    func updateStatusItem() {
        let warning = hubs.contains(where: needsAttention)
        let count = uniqueSessionCount()
        let icon: StatusIconState = warning ? .warning : (count > 0 || unreadCount > 0) ? .active : .idle
        let paused = hubs.first { $0.name == effectiveTargetHub }?.human_paused == true
        let detail = [warning ? "Hub connection needs attention" : nil,
                      paused ? "Inbox paused" : nil,
                      count > 0 ? "\(count) session\(count == 1 ? "" : "s") listening"
                        : humanListening && !paused ? "Personal inbox active"
                        : !warning && !paused ? "Not listening" : nil,
                      unreadCount > 0 ? "\(unreadCount) unread" : nil]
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

    private func makeAddressCopyControl(_ address: String, id: String, authority: String,
                                        scopedID: String, maxWidth: CGFloat) -> MenuControl {
        let font = NSFont.monospacedSystemFont(ofSize: 10.5, weight: .medium)
        let symbol = "doc.on.doc"
        let relative = menuAddressLabel(address, hub: authority, fingerprintOnly: true)
        let title = compactAddressLabel(relative, maxWidth: maxWidth, font: font, paddingX: 3, leadingSymbol: symbol)
        let copy = MenuControl(title, frame: NSRect(x: 0, y: 0, width: 0, height: 20), leadingSymbol: symbol, paddingX: 3)
        copy.identifier = NSUserInterfaceItemIdentifier(id)
        copy.label.font = font; copy.label.alignment = .left
        copy.maximumWidth = maxWidth
        copy.reservedTitles = [(title, symbol), ("✓ Copied", nil)]
        copy.frame.size.width = copy.reservedWidth
        copy.toolTip = address; copy.setAccessibilityLabel(address)
        let key = TransientFeedbackStore.Key(.menuCopy, id, authority: authority)
        copy.showFeedback(key: key)
        copy.pressed = { [weak self, weak copy] in
            guard let self, self.copyText(address, control: copy, key: key) else { return }
            self.recordDirectoryReference(scopedID: scopedID)
        }
        return copy
    }

    private func mountSessionActions(in card: NSView, listener: FleetEntry, id: String, pinned: Bool,
                                     canPin: Bool, canSetScope: Bool, activityTimed: Bool) {
        let height = CitoMetrics.sessionActionsHeight
        let hairline = roundedView(NSRect(x: 0, y: height - 1, width: card.bounds.width, height: 1),
                                   radius: 0, color: CitoPalette.channelCardBorder)
        hairline.identifier = NSUserInterfaceItemIdentifier("session_actions_divider:\(id)")
        card.addSubview(hairline)
        func action(_ title: String, _ name: String, symbol: String? = nil) -> MenuControl {
            let control = MenuControl(title, frame: NSRect(x: 0, y: 0, width: 0, height: 16), leadingSymbol: symbol, paddingX: 7)
            control.identifier = NSUserInterfaceItemIdentifier("\(name):\(id)")
            card.addSubview(control)
            return control
        }
        var leading: [NSView] = []
        var trailing: [NSView] = []
        if listener.can_rename {
            let rename = action("Rename", "rename")
            rename.toolTip = "Rename this session"
            rename.isEnabled = !draftEditFenceActive && renamingSessionKey != id
            rename.pressed = { [weak self] in
                guard let self, !self.draftEditFenceActive else { return }
                self.cancelSessionRename()
                let initial = listener.title ?? self.menuFleetTitle(listener, harnesses: self.harnessMap)
                self.sessionRenameDraft = (id, initial, initial)
                self.rebuild(revealSession: id)
            }
            leading.append(rename)
        }
        if canPin {
            let pin = action(pinned ? "Pinned" : "Pin", "pin", symbol: pinned ? "pin.fill" : "pin")
            let lifetime = activityTimed ? "Unpinned sessions auto-retire after the idle timeout." : "Unpinned sessions stay listening while their endpoint is available; no idle timeout applies."
            pin.toolTip = (pinned ? "Pinned. Unpin to follow Auto-Listen. " : "Pin this session. ") + lifetime + " Pinned sessions stay listening when Auto-Listen is turned off."
            pin.setAccessibilityLabel(pinned ? "Unpin session" : "Pin session")
            pin.pressed = { [weak self] in self?.emit(["op":"set_listen_mode","hub":listener.hub,"listener_id":listener.listener_id,"listen_mode":pinned ? "auto" : "manual"]) }
            leading.append(pin)
        }
        if canSetScope {
            var scope = listener.scope ?? "self"
            let control = action("Only Me", "scope", symbol: "lock.fill")
            control.reservedTitles = [("Only Me", "lock.fill"), ("Everyone", "person.2.fill")]
            func update(_ control: MenuControl) {
                let shared = scope == "workspace"
                control.label.stringValue = shared ? "Everyone" : "Only Me"
                control.setLeadingSymbol(shared ? "person.2.fill" : "lock.fill")
                control.setAccessibilityLabel(control.label.stringValue)
                control.toolTip = shared
                    ? "Visibility: Everyone — anyone connected to '\(listener.hub)' can discover and message this session. Click to restrict to Only Me."
                    : "Visibility: Only Me — only your own sessions and devices on '\(listener.hub)' can message this session. Click to share with everyone."
            }
            update(control)
            control.pressed = { [weak self, weak control] in
                guard let self, let control else { return }
                scope = scope == "workspace" ? "self" : "workspace"
                update(control)
                self.emit(["op":"set_scope","hub":listener.hub,"listener_id":listener.listener_id,"scope":scope])
            }
            leading.append(control)
        }
        let message = makeSessionMessageControl(listener, id: id, height: 16)
        card.addSubview(message)
        trailing.append(message)
        if listener.can_stop, let sessionID = listener.session_id {
            let stop = action("Stop", "stop")
            stop.style = .destructiveHover
            stop.toolTip = "Stop only this session and keep it stopped. Auto-Listen on \(listener.hub) stays unchanged."
            stop.pressed = { [weak self] in self?.emit(["op":"unlisten_session","hub":listener.hub,"harness":listener.harness,"session_id":sessionID]) }
            trailing.append(stop)
        }
        layoutBar(in: card, insetLeft: 6, insetRight: 6, y: 0, height: height, spacing: 5,
                  leading: leading, trailing: trailing)
    }

    private func makeSessionMessageControl(_ listener: FleetEntry, id: String, height: CGFloat) -> MenuControl {
        let message = MenuControl("Message", frame: NSRect(x: 0, y: 0, width: 24, height: height), symbol: "bubble.left")
        message.identifier = NSUserInterfaceItemIdentifier("message:\(id)")
        message.style = .subtleHeader
        message.isEnabled = !draftEditFenceActive && listener.can_message
        message.toolTip = listener.can_message ? "Message this session" : "Restore access to \(listener.hub) to message this session"
        message.pressed = { [weak self] in
            guard let self, !self.draftEditFenceActive, self.activeUninstallAlert == nil, listener.can_message else { return }
            self.cardMenu.cancelTracking()
            self.openDirectoryPanel()
            self.openComposer(target: listener.scoped_id, hub: listener.hub, displayTarget: listener.display_address)
        }
        return message
    }

    private func captureScrollOffsets() {
        for item in cardMenu.items {
            let scroll = (item.view as? NSScrollView) ?? item.view?.subviews.compactMap { $0 as? NSScrollView }.first
            if let scroll = scroll, let id = scroll.identifier?.rawValue,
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
        let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 48))
        let entries: [(String, String, String, () -> Void)] = [
            ("open_activity", "Inbox", "tray", { [weak self] in self?.openMenuInbox() }),
            ("open_directory", "Quick Search", "magnifyingglass", { [weak self] in
                guard let self, self.activeUninstallAlert == nil else { return }
                self.cardMenu.cancelTracking()
                self.openDirectoryPanel()
                self.focusDirectorySearch()
            }),
            ("open_settings", "Settings", "gearshape", { [weak self] in self?.openSettingsShortcut() })
        ]
        let font = NSFont.systemFont(ofSize: CitoMetrics.rowText, weight: .medium)
        let badgeFont = NSFont.systemFont(ofSize: CitoMetrics.supportingText)
        let minimums = entries.map { entry in
            let badgeWidth = entry.0 == "open_activity" ? ceil(measureTextWidth("99+ unread", font: badgeFont)) + 24 : 80
            return MenuControl.intrinsicWidth(entry.1, font: font, leadingSymbol: entry.2, minWidth: badgeWidth)
        }
        let slack = (CitoMetrics.menuRailWidth - 2 * CitoMetrics.gap - minimums.reduce(0, +)) / CGFloat(entries.count)
        var x = CitoMetrics.menuInset
        for (index, entry) in entries.enumerated() {
            let (id, title, symbol, action) = entry
            let width = minimums[index] + slack
            let button = MenuControl(title, frame: NSRect(x: x, y: 4, width: width, height: 40), leadingSymbol: symbol)
            x += width + CitoMetrics.gap
            button.identifier = NSUserInterfaceItemIdentifier(id)
            button.style = .subtleHeader
            button.label.font = .systemFont(ofSize: CitoMetrics.rowText, weight: .medium)
            button.label.alignment = .left
            button.layoutContents()
            if id != "open_settings" {
                button.label.frame.origin.y = 19
                button.leadingSymbolView?.frame.origin.y = 22
            }
            button.pressed = action
            row.addSubview(button)
            let suffixes: [(String, String)]
            switch id {
            case "open_activity": suffixes = [("activity_unread_badge", "")]
            case "open_directory": suffixes = [("directory_online_badge", "\(networkOnlineCount) online"), ("directory_global_shortcut_badge", "")]
            default: suffixes = []
            }
            for (badgeID, text) in suffixes {
                let badge = textLabel(text, NSRect(x: 19, y: 4, width: width - 23, height: 14),
                    size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
                badge.identifier = NSUserInterfaceItemIdentifier(badgeID)
                button.addSubview(badge)
            }
            if id == "open_directory" { configureDirectoryShortcutBadge(in: button) }
            if id == "open_activity" { configureMenuUnreadBadge(in: button) }
            if id == "open_settings" { button.toolTip = "Settings… (⌘,)" }
        }
        row.addSubview(roundedView(NSRect(x: CitoMetrics.menuInset, y: 0, width: CitoMetrics.menuRailWidth, height: 1),
            radius: 0, color: CitoPalette.channelCardBorder))
        return row
    }

    private func updateMenuHubPill(_ pill: MenuControl, hub: Hub) {
        let singleDefault = hubs.count == 1 && hub.is_builtin == true
        if singleDefault {
            pill.label.stringValue = hub.readiness == .connected ? hub.user ?? hub.readiness.label : hub.readiness.label
            pill.layoutContents()
        }
        let status = singleDefault && hub.readiness == .connected ? "Connected · \(hub.user ?? "local")" : "\(hub.name) · \(hub.readiness.label)"
        let detail = pill.accessorySymbolView != nil && !needsAttention(hub) ? status + " · Inspect account and Hub options" : status
        pill.toolTip = detail
        pill.setAccessibilityLabel(detail)
        pill.segmentIndicatorColor = CitoPalette.segmentInk(hub.readiness.color)
        // The selected track is blue in both appearances; use light status ink on it.
        NSAppearance(named: .darkAqua)?.performAsCurrentDrawingAppearance {
            pill.selectedSegmentIndicatorColor = hub.readiness.color.blended(withFraction: 0.48, of: .white) ?? .white
        }
        pill.applyVisualState()
    }

    private func configureMenuUnreadBadge(in button: MenuControl) {
        let label: NSTextField? = findView(in: button, id: "activity_unread_badge")
        label?.stringValue = unreadCount > 0 ? menuUnreadBadge : ""
        label?.textColor = unreadCount > 0 ? CitoPalette.infoText : CitoPalette.secondaryText
        let name = unreadCount > 0 ? "Inbox, \(unreadCount) unread" : "Inbox"
        button.toolTip = name
        button.setAccessibilityLabel(name)
    }

    private func refreshMenuUnreadBadge() {
        guard let row = mountedMenuEntrances,
              let button: MenuControl = findView(in: row, id: "open_activity") else { return }
        configureMenuUnreadBadge(in: button)
    }

    private func installMenuCommands(groupNames: [ObjectIdentifier: String], reopening: Set<ObjectIdentifier>) {
        let keyboardMenu = NSMenu()
        keyboardMenu.autoenablesItems = false
        func append(_ view: NSView, to destination: NSMenu, protectActions: Bool) {
            guard !view.isHidden else { return }
            if let control = view as? MenuControl, let action = control.pressed {
                if protectActions {
                    control.pressed = { [weak self] in
                        guard let self else { return }
                        if self.menuState.isOpen && self.menuState.dirty {
                            // The tracked frame is visible but no longer owns its intents.
                            self.rebuild(preservingEditor: true, allowMovingTrackedActions: true)
                        } else { action() }
                    }
                }
                let title = control.accessibilityLabel() ?? control.label.stringValue
                let item = ActionMenuItem(title: title, action: #selector(ActionMenuItem.choose), keyEquivalent: "")
                item.target = item
                item.isEnabled = control.isEnabled
                control.nativeMenuCommand = item
                control.syncNativeMenuCommand()
                let keepOpen = reopening.contains(ObjectIdentifier(control))
                item.selected = { [weak self, weak control] in
                    guard let self, let control, control.isEnabled, control.pressed != nil else { return }
                    control.performClick(nil)
                    if keepOpen {
                        DispatchQueue.main.async { [weak self] in
                            guard let self, !self.menuState.isOpen else { return }
                            self.status?.button?.performClick(nil)
                        }
                    }
                }
                destination.addItem(item)
            } else if let name = groupNames[ObjectIdentifier(view)] {
                let submenu = NSMenu(title: name)
                submenu.autoenablesItems = false
                for child in view.subviews { append(child, to: submenu, protectActions: protectActions) }
                if !submenu.items.isEmpty {
                    let group = NSMenuItem(title: name, action: nil, keyEquivalent: "")
                    group.submenu = submenu
                    destination.addItem(group)
                }
            } else {
                for child in view.subviews { append(child, to: destination, protectActions: protectActions) }
            }
        }
        let entrances = mountedMenuEntrances
        for root in cardMenu.items.compactMap(\.view) {
            append(root, to: keyboardMenu, protectActions: root !== entrances)
        }
        // AppKit doesn't give keyboard focus to arbitrary controls inside a menu
        // item. A native submenu invokes the same mounted actions with arrows/Return.
        let commands = NSMenuItem(title: "Menu Commands", action: nil, keyEquivalent: "")
        commands.submenu = keyboardMenu
        cardMenu.addItem(commands)
    }

    func refreshMenuDirectoryShortcut() {
        guard let row = mountedMenuEntrances,
              let control: MenuControl = findView(in: row, id: "open_directory") else { return }
        configureDirectoryShortcutBadge(in: control)
    }

    private func configureDirectoryShortcutBadge(in control: MenuControl) {
        let labels = control.subviews.compactMap { $0 as? NSTextField }
        guard let online = labels.first(where: { $0.identifier?.rawValue == "directory_online_badge" }),
              let badge = labels.first(where: { $0.identifier?.rawValue == "directory_global_shortcut_badge" }) else { return }
        let chord = activeGlobalHotKeyBinding?.title
        let tooltip = chord.map { "Quick Search (⌘K in Cito · \($0) anywhere)" } ?? "Quick Search (⌘K in Cito)"
        guard control.toolTip != tooltip else { return }
        control.toolTip = tooltip
        control.setAccessibilityHelp(tooltip)
        online.isHidden = chord != nil
        badge.isHidden = chord == nil
        badge.stringValue = chord ?? ""
        badge.toolTip = tooltip
        badge.font = .systemFont(ofSize: 10, weight: .medium)
        if badge.requiredSingleLineWidth > badge.bounds.width {
            badge.font = .systemFont(ofSize: 10 * (badge.bounds.width - 4) / badge.requiredSingleLineWidth, weight: .medium)
        }
    }

    func rebuild(preservingEditor: Bool = false, scrollerStyle: NSScroller.Style? = nil,
                 revealSession: String? = nil, allowMovingTrackedActions: Bool = false) {
        updateStatusItem()
        menuState.dirty = true
        // A passive frame may insert a warning or move an entire scroll container.
        // Keep the occupied hit target in place, but never dispatch its stale action.
        if menuState.isOpen && preservingEditor && !allowMovingTrackedActions,
           hoveredMenuControl != nil || cardMenu.highlightedItem?.submenu != nil {
            if let control = hoveredMenuControl, mountedMenuEntrances.map({ control.isDescendant(of: $0) }) != true {
                control.invalidatePress()
            }
            refreshMenuUnreadBadge()
            // Keep readiness truthful without repacking or retargeting the Hub track.
            if let strip = menuState.hubStrip {
                for hub in hubs {
                    guard let pill: MenuControl = findView(in: strip, id: "hub:\(hub.name)") else { continue }
                    updateMenuHubPill(pill, hub: hub)
                }
            }
            return
        }
        let targetHub = effectiveTargetHub
        dismissedAttentionHubs.formIntersection(hubs.filter(needsAttention).map(\.name))
        let sameHub = targetHub == renderedScrollHub
        if !sameHub {
            inspectingSelectedHubAccount = false
            menuHostFilter = nil
            expandedSessionActions.removeAll()
        }
        guard menuState.isOpen || renderingForInspection else { return }
        let map = harnessMap
        let localSessionIDs = menuLocalSessionIDs(for: targetHub)
        let sortedFleet = menuFleet(for: targetHub, localSessionIDs: localSessionIDs, harnesses: map)
        let localFleet = sortedFleet.filter(\.is_local)
        func rowID(_ entry: FleetEntry) -> String {
            if entry.is_local { return localSessionIDs[entry.listener_id] ?? entry.scoped_id }
            return "\(entry.host_id):\(entry.scoped_id)"
        }
        expandedSessionActions.formIntersection(localFleet.map(rowID))
        if let key = renamingSessionKey, !localFleet.contains(where: { $0.can_rename && rowID($0) == key }) {
            cancelSessionRename()
        }
        // Keep the focused field's entire mounted ancestry, not just the NSTextField.
        // Removing its menu item or moving it across a clip view would end IME editing.
        let editingField = preservingEditor && renameField?.currentEditor() != nil ? renameField : nil
        let editingCard = editingField?.superview
        let editingRow = editingCard?.superview
        let retainedItem = editingField.flatMap { field in
            cardMenu.items.first { $0.view.map { field.isDescendant(of: $0) } == true }
        }
        let retainedScroll = retainedItem?.view?.subviews.compactMap { $0 as? NSScrollView }.first
        menuState.rebuildDeferred = retainedItem != nil
        menuState.dirty = false
        MenuControl.clearHoverWhere { $0.enclosingMenuItem != nil || ($0.window !== self.directoryPanel && $0.window !== self.settingsPanel) }
        if retainedItem == nil { rebuildCount += 1 }
        let menu = cardMenu
        var commandGroups: [ObjectIdentifier: String] = [:]
        var reopenForCommand = Set<ObjectIdentifier>()
        let existingRenameField = renamingSessionKey == nil ? nil : renameField
        let renameEditor = existingRenameField?.currentEditor() as? NSTextView
        let renameSelection = renameEditor?.selectedRange()
        if discardMountedMenuScroll { discardMountedMenuScroll = false } else { captureScrollOffsets() }
        let hubStripHandoff = menuState.hubStrip?.capture()
        let hostStripHandoff = sameHub ? menu.items.compactMap { $0.view }.lazy.compactMap {
            self.findView(in: $0, id: "fleet_host_strip", as: SegmentedPillStrip.self)?.capture()
        }.first : nil
        if let retainedItem {
            for item in menu.items where item !== retainedItem { menu.removeItem(item) }
        } else { menu.removeAllItems() }
        var insertionIndex = 0
        func insert(_ item: NSMenuItem) {
            if item !== retainedItem { menu.insertItem(item, at: insertionIndex) }
            insertionIndex += 1
        }
        renderedScrollHub = targetHub
        func makeMenuScroll(height: CGFloat) -> NSScrollView {
            let scroll = NSScrollView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: height))
            scroll.drawsBackground = false
            scroll.hasVerticalScroller = true
            if let style = scrollerStyle ?? testScrollerStyleOverride { scroll.scrollerStyle = style }
            // Rows are measured against the viewport before the document is mounted.
            scroll.tile()
            return scroll
        }
        func host(_ view: NSView, id: String) -> NSMenuItem {
            view.identifier = NSUserInterfaceItemIdentifier(id)
            let item: NSMenuItem
            if let retainedItem, view === editingRow || view === retainedScroll {
                item = retainedItem
            } else if view is NSScrollView {
                // Menu roots use the same unflipped coordinate space as their host.
                let root = NSView(frame:NSRect(origin:.zero,size:view.frame.size))
                root.appearance = testAppearance
                root.addSubview(view)
                item = NSMenuItem(); item.view = root
            } else {
                view.appearance = testAppearance
                item = NSMenuItem(); item.view = view
            }
            insert(item)
            guard let scroll = view as? NSScrollView else { return item }
            if let style = scrollerStyle ?? testScrollerStyleOverride, scroll.scrollerStyle != style {
                scroll.scrollerStyle = style
                scroll.tile()
            }
            scroll.layoutSubtreeIfNeeded()
            let key = "\(id):\(targetHub)"
            if let offset = menuScrollOffsets[key], let doc = scroll.documentView {
                let anchoredY = menuScrollAnchors[key].flatMap { anchor in doc.subviews.first { $0.identifier?.rawValue == anchor.rowId }.map { $0.frame.minY + anchor.deltaY } } ?? offset.y
                scroll.contentView.scroll(to:NSPoint(x:max(0,min(offset.x,doc.frame.width-scroll.contentSize.width)),y:max(0,min(anchoredY,doc.frame.height-scroll.contentSize.height))))
                scroll.reflectScrolledClipView(scroll.contentView)
            }
            return item
        }
        func hostRows(_ rows: [(id: String, view: NSView)], in scroll: NSScrollView?, id: String) {
            guard let scroll else {
                for (id, row) in rows { _ = host(row, id: id) }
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
            var y: CGFloat = 0
            var previous: NSView?
            for (id, row) in rows {
                row.identifier = NSUserInterfaceItemIdentifier(id)
                row.frame.origin.y = y
                if row.superview !== doc {
                    if let previous { doc.addSubview(row, positioned: .above, relativeTo: previous) }
                    else if scroll === retainedScroll { doc.addSubview(row, positioned: .below, relativeTo: editingRow) }
                    else { doc.addSubview(row) }
                }
                previous = row
                y += row.frame.height
            }
            if scroll.documentView !== doc { scroll.documentView = doc }
            _ = host(scroll, id: id)
        }
        let btnFont = NSFont.systemFont(ofSize: 11, weight: .medium)
        let header = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 40))
        header.addSubview(textLabel("Cito", NSRect(x: 12, y: 12, width: 32, height: 18), size: 13, weight: .bold))
        let humanHub = hubs.first { $0.name == targetHub }
        let targetReadiness = humanHub?.readiness ?? .offline(nil)
        let compactHeader = hubs.count > 1 && targetReadiness == .connected && humanHub?.human_paused != true && humanHub?.error == nil
        let hubGap: CGFloat = 4
        func hubPillWidth(_ title: String) -> CGFloat { measureTextWidth(title, font: btnFont) + 24 }
        let hubPillNaturalWidths = hubs.map { hubPillWidth($0.name) }
        let pairWidth = PillTrackGeometry.trailingWidth(widths: Array(hubPillNaturalWidths.sorted(by: >).prefix(2)), spacing: hubGap)
        let subWidth: CGFloat
        if compactHeader {
            subWidth = 0
        } else {
            let subtitleText: String
            if targetReadiness != .connected { subtitleText = targetReadiness.availabilityLabel }
            else if humanHub?.human_paused == true { subtitleText = "Inbox paused" }
            else if humanHub?.error != nil { subtitleText = "Hub needs attention" }
            else if !sortedFleet.isEmpty { subtitleText = "Sessions listening" }
            else if humanListening { subtitleText = "Personal inbox active" }
            else { subtitleText = "Not listening" }
            let limit: CGFloat = hubs.count > 1 ? min(246, max(84, CitoMetrics.menuWidth - CitoMetrics.menuInset - 54 - pairWidth)) : 246
            let font = NSFont.systemFont(ofSize: 11.5)
            subWidth = min(limit, measureTextWidth(subtitleText, font: font) + 8)
            let height = max(17, measureWrappedHeight(subtitleText, width: subWidth, font: font))
            let label = textLabel(subtitleText, NSRect(x: 50, y: floor((40 - height) / 2), width: subWidth, height: height), size: 11.5, color: CitoPalette.secondaryText)
            label.identifier = NSUserInterfaceItemIdentifier("header_subtitle")
            label.maximumNumberOfLines = 0; label.lineBreakMode = .byWordWrapping; label.toolTip = subtitleText
            header.addSubview(label)
        }
        _ = host(header, id: "header")
        let showHubControls = showsMenuHubControls
        for hub in hubs where showHubControls {
            let attention = showsAttentionDrawer(hub)
            let account = hub.name == targetHub && inspectingSelectedHubAccount && !needsAttention(hub)
            guard attention || account else { continue }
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
            if attention && !signingIn && readiness != .disabled && !readiness.requiresAuthentication {
                button(readiness == .connected ? "Reconnect" : "Connect", "reconnect") { [weak self] in
                    self?.emit(["op": "hub_action", "hub": hub.name, "action": "reconnect"], from: .menu)
                }.style = .prominent
            }
            let buttonFrame = NSRect(x: 0, y: 0, width: 0, height: 22)
            if let authentication = hub.authenticationAction, readiness != .connected || account || signingIn {
                let login = makeHubRecoveryControl(hub: hub.name, recovery: authentication, id: "login:\(hub.name)", frame: buttonFrame, from: .menu)
                if !signingIn && readiness.requiresAuthentication { login.style = .prominent }
                drawer.addSubview(login); controls.append(login)
            }
            let settingsAction: HubReadiness.Recovery = readiness.recovery == .editHub ? .editHub : .hubSettings
            let settings = makeHubRecoveryControl(hub: hub.name, recovery: settingsAction, id: "open_hub_settings:\(hub.name)", frame: buttonFrame, from: .menu)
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
            detail.toolTip = statusText; drawer.addSubview(detail)
            layoutBar(in: drawer, y: 5, height: 22, spacing: 4, flexible: detail, trailing: controls)
            if hub.error != nil || detail.requiredSingleLineWidth > detail.bounds.width {
                if attention { detail.identifier = NSUserInterfaceItemIdentifier("hub_error:\(hub.name)") }
                detail.maximumNumberOfLines = 0; detail.lineBreakMode = .byWordWrapping
                let width = CitoMetrics.menuRailWidth
                let height = measureWrappedHeight(statusText, width: width, font: detail.font ?? .systemFont(ofSize: 11))
                detail.frame = NSRect(x: 12, y: 32, width: width, height: height)
                drawer.frame.size.height = height + 40
            }
            commandGroups[ObjectIdentifier(drawer)] = account ? "Account on \(hub.name)" : "Connection on \(hub.name)"
            _ = host(drawer, id: "\(account ? "account_drawer" : "drawer"):\(hub.name)")
        }
        let stripX = subWidth == 0 ? 48 : max(138, 54 + subWidth)
        let stripWidth = max(44, CitoMetrics.menuWidth - CitoMetrics.menuInset - stripX)
        let fullCap = stripWidth - 2 * PillTrackGeometry.inset
        let pairBudget = fullCap - hubGap
        let geometry = CitoMetrics.hubSegments
        var hubPills: [MenuControl] = []
        for (index, hub) in hubs.enumerated() where showHubControls {
            let isSingleDefault = hubs.count == 1 && hub.is_builtin == true
            let title: String
            if isSingleDefault {
                title = hub.readiness == .connected ? hub.user ?? hub.readiness.label : hub.readiness.label
            } else {
                title = hub.name
            }
            let selected = hub.name == targetHub
            let natural = isSingleDefault ? hubPillWidth(title) : hubPillNaturalWidths[index]
            let width: CGFloat
            if !compactHeader && hubs.count == 2 {
                // Keep a short label intact and give the other pill the remaining rail.
                let other = hubPillNaturalWidths[1 - index]
                width = min(natural, pairBudget - min(other, pairBudget / 2))
            } else {
                width = natural
            }
            let pill = MenuControl(title, frame: NSRect(x: 0, y: 0, width: width, height: geometry.pillHeight), radius: geometry.pillRadius)
            pill.identifier = NSUserInterfaceItemIdentifier("hub:\(hub.name)")
            if hubs.count == 1 { pill.style = hub.readiness == .connected && hub.error == nil ? .prominent : .neutral }
            pill.label.font = btnFont
            pill.label.lineBreakMode = .byTruncatingMiddle
            pill.segmentIndicatorColor = CitoPalette.segmentInk(hub.readiness.color)
            let dot = roundedView(.zero, radius: 3, color: pill.segmentIndicatorColor)
            pill.addSubview(dot)
            pill.segmentIndicator = dot
            if selected && !needsAttention(hub) {
                let chevron = NSImageView(frame: NSRect(x: 5, y: 3, width: 8, height: 5))
                chevron.image = NSImage(systemSymbolName: "chevron.down", accessibilityDescription: nil)
                chevron.contentTintColor = CitoPalette.secondaryText
                pill.addSubview(chevron)
                pill.accessorySymbolView = chevron
            }
            updateMenuHubPill(pill, hub: hub)
            pill.pressed = { [weak self] in
                guard let self else { return }
                let alreadySelected = self.effectiveTargetHub == hub.name
                if !alreadySelected {
                    self.selectedTargetHub = hub.name
                } else if self.needsAttention(hub) {
                    if self.dismissedAttentionHubs.remove(hub.name) == nil { self.dismissedAttentionHubs.insert(hub.name) }
                } else {
                    self.inspectingSelectedHubAccount.toggle()
                }
                self.rebuild(preservingEditor: alreadySelected, allowMovingTrackedActions: true)
            }
            reopenForCommand.insert(ObjectIdentifier(pill))
            hubPills.append(pill)
        }
        if !hubPills.isEmpty {
            commandGroups[ObjectIdentifier(header)] = "Hubs"
            menuState.hubStrip = SegmentedPillStrip.mount(in: header,
                frame: NSRect(x: stripX, y: 7, width: stripWidth, height: geometry.trackHeight),
                id: "header_hub_strip", alignment: .trailing, spacing: hubGap, geometry: geometry, pills: hubPills,
                selected: hubPills.first { $0.identifier?.rawValue == "hub:\(targetHub)" }, handoff: hubStripHandoff)
        }
        var activeRows: [(id: String, view: NSView)] = []
        let targetHubObj = humanHub
        let hubConnected = targetReadiness == .connected
        let hubAvailable = available.filter { targetHub.isEmpty || $0.listening_hubs?.contains(targetHub) != true }
        let availableTotal = max(targetHubObj?.available_count ?? 0, hubAvailable.count)
        let candidatesByHarness = Dictionary(grouping: hubAvailable, by: \.harness)
        let availableHarnesses = candidatesByHarness.keys.sorted {
            (map[$0]?.order ?? Int.max, $0) < (map[$1]?.order ?? Int.max, $1)
        }
        // The daemon publishes a union of Hub previews. Re-rank each provider
        // after filtering so a different Hub's early rounds cannot fill this preview.
        let visibleAvailable = (0..<8).lazy.flatMap { index in
            availableHarnesses.compactMap { harness -> Candidate? in
                guard let group = candidatesByHarness[harness], group.indices.contains(index) else { return nil }
                return group[index]
            }
        }.prefix(8)
        let showAvailable = !visibleAvailable.isEmpty || !targetHub.isEmpty
        let revealAvailable = sortedFleet.isEmpty && !visibleAvailable.isEmpty
        let availableExpanded = revealAvailable || !availableCollapsed
        let autoListen = targetHubObj?.auto_listen == true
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
                      current.sharesChannelAuthority(with: hub), current.readiness == .connected,
                      current.human_state_status == "current", current.human_paused == true, let principal = hub.principal_id, !principal.isEmpty,
                      let revision = hub.human_control_revision, current.human_control_revision == revision else { return }
                self.emit(["op":"human_inbox_update", "hub":hub.name, "principal_id":principal,
                           "expected_control_revision":revision, "paused":false], from: .menu)
            }
            row.addSubview(notice); row.addSubview(resume)
            layoutBar(in: row, y: 4, height: 22, flexible: notice, trailing: [resume])
            _ = host(row, id: "inbox_notice_row")
        }
        _ = host(makeMenuEntrances(), id: "directory_row")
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
        let visibleCount = visibleHosts.reduce(0) { $0 + $1.entries.count }
        let agentHeader=NSView(frame:NSRect(x:0,y:0,width:CitoMetrics.menuWidth,height:22))
        let sectionTitle = visibleCount == 0 ? "LISTENING SESSIONS" : "LISTENING SESSIONS · \(visibleCount)"
        agentHeader.addSubview(textLabel(sectionTitle,NSRect(x:16,y:3,width:CitoMetrics.menuWidth - 32,height:16),size:10,weight:.semibold,color:CitoPalette.secondaryText))
        _ = host(agentHeader,id:"listening_sessions_header")
        let allHostsTitle = "All"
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
            let options: [(id: String?, title: String)] = [(nil, allHostsTitle)] + hostLabels.map { ($0.0, $0.1) }
            let pills = options.map { option in
                let pill = MenuControl(option.title, frame: NSRect(x: 0, y: 0, width: hubPillWidth(option.title), height: geometry.pillHeight))
                pill.identifier = NSUserInterfaceItemIdentifier(option.id.map { "fleet_host:\($0)" } ?? "fleet_all_hosts")
                pill.label.font = btnFont
                pill.pressed = { [weak self] in
                    guard let self, self.menuHostFilter != option.id else { return }
                    self.menuHostFilter = option.id
                    if let hostID = option.id, let key = self.renamingSessionKey,
                       !localFleet.contains(where: { $0.host_id == hostID && rowID($0) == key }) {
                        self.cancelSessionRename()
                    }
                    self.captureScrollOffsets()
                    self.discardMountedMenuScroll = true
                    self.menuScrollOffsets.removeValue(forKey: "active_scroll:\(targetHub)")
                    self.menuScrollAnchors.removeValue(forKey: "active_scroll:\(targetHub)")
                    self.rebuild(preservingEditor: true, allowMovingTrackedActions: true)
                }
                reopenForCommand.insert(ObjectIdentifier(pill))
                return pill
            }
            commandGroups[ObjectIdentifier(filter)] = "Devices"
            _ = SegmentedPillStrip.mount(in: filter, frame: filter.bounds.insetBy(dx: CitoMetrics.menuInset, dy: 2),
                id: "fleet_host_strip", geometry: geometry, pills: pills,
                selected: zip(options, pills).first { $0.0.id == menuHostFilter }?.1, handoff: hostStripHandoff)
            for pill in pills { pill.label.lineBreakMode = .byTruncatingMiddle }
            _ = host(filter, id: "fleet_host_filter")
        }
        let rowHeight = CitoMetrics.sessionCardHeight + CitoMetrics.sessionRowGap
        let hostHeight: CGFloat = 24
        let viewportHeight = showAvailable && availableExpanded ? 4 * rowHeight : CitoMetrics.sessionViewportHeight
        let workspaceSupported = targetHubObj?.auth_mode == "oidc" && targetHubObj?.supports_workspace_scope == true
        let scopeAvailable = workspaceSupported && targetReadiness != .disabled && !targetReadiness.requiresAuthentication
        func layout(_ entry: FleetEntry) -> (hasActions: Bool, canSetScope: Bool, stripHeight: CGFloat) {
            let canSetScope = entry.is_local && scopeAvailable && entry.can_set_scope
            let hasActions = entry.is_local && ((autoListen && entry.can_pin) || entry.can_rename || entry.can_stop || canSetScope)
            let expanded = hasActions && expandedSessionActions.contains(rowID(entry))
            return (hasActions, canSetScope, expanded ? CitoMetrics.sessionActionsHeight : 0)
        }
        let activeHeight = visibleHosts.reduce(CGFloat(0)) { height, group in
            let key = "\(targetHub):host:\(group.id)"
            return height + hostHeight + (collapsedGroups.contains(key) ? 0 : group.entries.reduce(0) {
                $0 + rowHeight + layout($1).stripHeight
            })
        }
        // Switch between inline and scrolled containment only after editing ends.
        let activeScroll = retainedItem == nil && activeHeight > viewportHeight ? makeMenuScroll(height: viewportHeight) : retainedScroll
        let activeWidth = activeScroll?.contentSize.width ?? CitoMetrics.menuWidth
        func appendSession(_ listener: FleetEntry) {
            let (hasActions, canSetScope, stripHeight) = layout(listener)
            // A Node can occur on more than one device. Local editor IDs stay scoped to the Node.
            let id = rowID(listener)
            let pinned = autoListen && listener.listen_mode == "manual"
            let workspace = workspaceSupported && listener.scope == "workspace"
            let expanded = stripHeight > 0
            let cardHeight = CitoMetrics.sessionCardHeight + stripHeight
            let rowSize = NSSize(width: activeWidth, height: rowHeight + stripHeight)
            let cardFrame = NSRect(x: CitoMetrics.menuInset, y: CitoMetrics.sessionRowGap / 2,
                width: activeWidth - 2 * CitoMetrics.menuInset, height: cardHeight)
            let row: NSView, card: NSView
            if id == renamingSessionKey, retainedItem != nil, let editingRow, let editingCard {
                row = editingRow; card = editingCard
                row.frame.size = rowSize; card.frame = cardFrame
                for view in card.subviews where view !== editingField { view.removeFromSuperview() }
            } else {
                row = NSView(frame: NSRect(origin: .zero, size: rowSize))
                card = roundedView(cardFrame, radius: CitoMetrics.cardRadius,
                    color: CitoPalette.channelCardFill, border: CitoPalette.channelCardBorder)
                card.identifier = NSUserInterfaceItemIdentifier("session_card:\(id)")
                row.addSubview(card)
            }
            activeRows.append((id: "session:\(id)", view: row))
            let titleX: CGFloat = 42
            let badge = makeHarnessBadge(NSRect(x: 10, y: stripHeight + 9, width: 24, height: 24),
                radius: 6, iconInset: 5, harness: listener.harness, harnesses: map)
            badge.identifier = NSUserInterfaceItemIdentifier("session_badge:\(id)")
            card.addSubview(badge)

            let copy = makeAddressCopyControl(listener.display_address, id: "copy:\(id)", authority: listener.hub,
                scopedID: listener.scoped_id, maxWidth: 136)
            copy.style = .subtleHeader
            card.addSubview(copy)
            var trailing = [copy]
            if hasActions {
                let more = MenuControl(expanded ? "Hide session actions" : "Show session actions",
                    frame: NSRect(x: 0, y: 0, width: 22, height: 22), symbol: "ellipsis")
                more.identifier = NSUserInterfaceItemIdentifier("more:\(id)")
                more.style = .subtleHeader
                more.pressed = { [weak self] in
                    guard let self else { return }
                    if expanded { self.expandedSessionActions.remove(id) }
                    else { self.expandedSessionActions.insert(id) }
                    self.rebuild(revealSession: id)
                }
                reopenForCommand.insert(ObjectIdentifier(more))
                card.addSubview(more)
                trailing.append(more)
            } else {
                let message = makeSessionMessageControl(listener, id: id, height: 22)
                card.addSubview(message)
                trailing.append(message)
            }
            layoutBar(in: card, y: stripHeight + 10, height: 22, spacing: 4, trailing: trailing)
            let textWidth = copy.frame.minX - 4 - titleX

            let title = menuFleetTitle(listener, harnesses: map)
            let device = labels[listener.host_id] ?? listener.host_name
            let cwd = listener.cwd.map { compactHomePath($0) } ?? ""
            let branch = sessionBranchSuffix(listener.branch)
            let about = listener.display_about ?? ""
            let availability = listener.availability == "DISCONNECTED_RETAINED" ? "Offline" : ""
            let location = cwd.isEmpty ? listener.branch.flatMap { branch.isEmpty ? nil : $0 } ?? "" : cwd + branch
            commandGroups[ObjectIdentifier(row)] = [title, device, location].filter { !$0.isEmpty }.joined(separator: " · ")
            let detail = [availability, location, about].filter { !$0.isEmpty }.joined(separator: " — ")
            let tooltip = ([title, availability, listener.cwd, listener.branch, about, listener.display_address] as [String?])
                .compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: "\n")
            let path = textLabel(detail, NSRect(x: titleX, y: stripHeight + 6, width: textWidth, height: 14),
                size: 10.5, color: CitoPalette.secondaryText)
            path.identifier = NSUserInterfaceItemIdentifier("session_detail:\(id)")
            path.maximumNumberOfLines = 1; path.lineBreakMode = .byTruncatingTail; path.toolTip = tooltip
            card.addSubview(path)

            if let draft = sessionRenameDraft, draft.key == id {
                let field: NSTextField
                if let existingRenameField {
                    field = existingRenameField
                } else {
                    field = NSTextField(string: draft.text)
                    // The title slot fits a full line, but not AppKit's bezel insets.
                    field.isBezeled = false
                    field.isBordered = false
                    field.drawsBackground = true
                    field.cell?.usesSingleLineMode = true
                    field.identifier = NSUserInterfaceItemIdentifier("rename_field:\(id)")
                    field.setAccessibilityLabel("Conversation title")
                    field.delegate = self
                    field.font = .systemFont(ofSize: 12.5)
                }
                field.frame = NSRect(x: titleX, y: path.frame.maxY, width: textWidth, height: 16)
                field.isEditable = !draftEditFenceActive
                if field.superview !== card {
                    if field.stringValue != draft.text { field.stringValue = draft.text }
                    card.addSubview(field)
                }
                renameField = field
                if retainedItem == nil && (existingRenameField == nil || renameSelection != nil) {
                    RunLoop.main.perform(inModes: [.common, .eventTracking]) { [weak self, weak field] in
                        guard let self, !self.draftEditFenceActive, let field, self.renameField === field, field.currentEditor() == nil else { return }
                        field.window?.makeFirstResponder(field)
                        if let selection = renameSelection { (field.currentEditor() as? NSTextView)?.setSelectedRange(selection) }
                        else { field.selectText(nil) }
                    }
                }
            } else {
                let indicators: [(kind: String, symbol: String, label: String, tint: NSColor)] =
                    (pinned ? [("pinned", "pin.fill", "Pinned", CitoPalette.secondaryText)] : []) +
                    (workspace ? [("workspace", "person.2.fill", "Visible to everyone", CitoPalette.infoText)] : [])
                let titleFont = NSFont.systemFont(ofSize: 12.5, weight: .semibold)
                let titleWidth = min(textWidth - CGFloat(indicators.count) * 14, measureTextWidth(title, font: titleFont) + 4)
                let label = textLabel(title, NSRect(x: titleX, y: stripHeight + 20, width: titleWidth, height: 16),
                    size: 12.5, weight: .semibold)
                label.identifier = NSUserInterfaceItemIdentifier("session_title:\(id)")
                label.maximumNumberOfLines = 1; label.lineBreakMode = .byTruncatingTail; label.toolTip = tooltip
                card.addSubview(label)
                for (index, indicator) in indicators.enumerated() {
                    let icon = NSImageView(frame: NSRect(x: label.frame.maxX + 4 + CGFloat(index) * 14,
                        y: stripHeight + 23, width: 10, height: 10))
                    icon.identifier = NSUserInterfaceItemIdentifier("session_\(indicator.kind):\(id)")
                    icon.image = NSImage(systemSymbolName: indicator.symbol, accessibilityDescription: indicator.label)
                    icon.contentTintColor = indicator.tint
                    icon.toolTip = indicator.label
                    card.addSubview(icon)
                }
            }
            if expanded {
                mountSessionActions(in: card, listener: listener, id: id, pinned: pinned,
                    canPin: autoListen && listener.can_pin, canSetScope: canSetScope,
                    activityTimed: map[listener.harness]?.idle_timeout_ms != nil)
                if let rename: MenuControl = findView(in: card, id: "rename:\(id)") {
                    reopenForCommand.insert(ObjectIdentifier(rename))
                }
            }
        }
        for group in visibleHosts {
            let key = "\(targetHub):host:\(group.id)"
            let collapsed = collapsedGroups.contains(key)
            let title = "\(labels[group.id] ?? group.title) · \(group.entries.count)"
            let row = NSView(frame: NSRect(x: 0, y: 0, width: activeWidth, height: hostHeight))
            let toggle = MenuControl(title, frame: row.bounds.insetBy(dx: CitoMetrics.menuInset, dy: 1),
                leadingSymbol: collapsed ? "chevron.right" : "chevron.down", color: CitoPalette.secondaryText)
            toggle.identifier = NSUserInterfaceItemIdentifier("toggle_fleet_host:\(group.id)")
            toggle.style = .subtleHeader
            toggle.label.font = .systemFont(ofSize: 10, weight: .semibold)
            toggle.label.alignment = .left
            toggle.label.lineBreakMode = .byTruncatingMiddle
            toggle.setAccessibilityLabel((collapsed ? "Expand " : "Collapse ") + title)
            toggle.layoutContents()
            toggle.pressed = { [weak self] in
                guard let self else { return }
                if self.collapsedGroups.remove(key) == nil {
                    self.collapsedGroups.insert(key)
                    if group.local { self.cancelSessionRename() }
                }
                self.rebuild(preservingEditor: true, allowMovingTrackedActions: true)
            }
            reopenForCommand.insert(ObjectIdentifier(toggle))
            row.addSubview(toggle)
            activeRows.append((id: "fleet_group:\(group.id)", view: row))
            if !collapsed { group.entries.forEach(appendSession) }
        }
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
            row.addSubview(textLabel("Choose + Listen below to connect a session.",
                NSRect(x: 16, y: 6, width: CitoMetrics.menuRailWidth, height: 16), color: CitoPalette.secondaryText))
            _ = host(row, id: "empty_listen_guidance")
        } else if sortedFleet.isEmpty {
                let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 92))
                let card = roundedView(NSRect(x: CitoMetrics.menuInset, y: 3, width: CitoMetrics.menuRailWidth, height: 86), radius: 10, color: CitoPalette.channelCardFill)
                let icon = NSImageView(frame: NSRect(x: 12, y: 22, width: 24, height: 24))
                icon.image = NSImage(systemSymbolName: "waveform.slash", accessibilityDescription: "No active listeners")
                icon.contentTintColor = CitoPalette.secondaryText; card.addSubview(icon)
                let textWidth = card.bounds.width - 52
                card.addSubview(textLabel("No agent sessions listening", NSRect(x: 44, y: 57, width: textWidth, height: 18), size: 13, weight: .semibold))
                let subtitle = !(settings?.apps.contains(where:{$0.isConfigured}) ?? true) ? "Connect your coding apps in Settings to start" : "Open a coding session in your app or configure Human Channels"
                let emptyHint = textLabel(subtitle, NSRect(x:44,y:32,width:textWidth,height:26),size:10,color:CitoPalette.secondaryText)
                emptyHint.maximumNumberOfLines = 2; emptyHint.lineBreakMode = .byWordWrapping
                card.addSubview(emptyHint)
                let apps = MenuControl("Set Up Agent Apps…", frame:NSRect(x:0,y:8,width:0,height:22), paddingX: 7)
                apps.identifier=NSUserInterfaceItemIdentifier("empty_open_setup")
                apps.pressed={ [weak self] in self?.cardMenu.cancelTracking(); self?.openSettingsPanel(tab: .apps) }
                card.addSubview(apps)
                let channels = MenuControl("Human Channels…", frame:NSRect(x:0,y:8,width:0,height:22), paddingX: 7)
                channels.identifier=NSUserInterfaceItemIdentifier("empty_open_channels")
                channels.pressed={ [weak self] in self?.cardMenu.cancelTracking(); self?.openSettingsPanel(tab: .channels, channelHub: targetHub) }
                card.addSubview(channels)
                layoutBar(in: card, insetLeft: 44, y: 8, height: 22, leading: [apps, channels])
                row.addSubview(card); _ = host(row, id: "empty")
        }
        func reloadCommand(_ candidate: Candidate) -> String? {
            let command = map[candidate.harness]?.reload_command
            // Older snapshots supplied a per-session command. Never offer a
            // conflicting command from a mixed-generation frame.
            if let legacy = candidate.reload_command, let command, legacy != command { return nil }
            return command ?? candidate.reload_command
        }
        // Sessions available to listen from this Mac on the selected Hub.
        if showAvailable {
            let availHeader = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 26))
            availHeader.addSubview(roundedView(NSRect(x: 12, y: 24, width: CitoMetrics.menuRailWidth, height: 1), radius: 0, color: .labelColor.withAppearanceAlpha(0.08)))
            let toggleAvailable = MenuControl("AVAILABLE ON THIS MAC · \(availableTotal)",
                frame: NSRect(x: 0, y: 0, width: 0, height: 22),
                leadingSymbol: availableExpanded ? "chevron.down" : "chevron.right", color: CitoPalette.secondaryText, radius: 6)
            toggleAvailable.identifier = NSUserInterfaceItemIdentifier("toggle_available")
            toggleAvailable.style = .subtleHeader
            toggleAvailable.label.font = .systemFont(ofSize: 10, weight: .semibold)
            toggleAvailable.label.alignment = .left
            toggleAvailable.isEnabled = !revealAvailable
            toggleAvailable.pressed = { [weak self] in
                guard let self = self else { return }
                self.availableCollapsed.toggle()
                self.rebuild(preservingEditor: false)
            }
            let autoTitle = autoListen ? "Auto-Listen: On" : "Auto-Listen: Off"
            let auto = MenuControl(autoTitle, frame: NSRect(x: 0, y: 0, width: 0, height: 18), radius: 9)
            auto.reservedTitles = [("Auto-Listen: Off", nil), ("Auto-Listen: On", nil)]
            auto.identifier = NSUserInterfaceItemIdentifier("toggle_auto_listen")
            auto.style = autoListen ? .prominent : .neutral
            auto.toolTip = "Automatically listen to eligible sessions on \(targetHub). Turning Auto-Listen off stops unpinned auto-listened sessions and keeps pinned sessions listening."
            auto.isEnabled = !targetHub.isEmpty
            auto.pressed = { [weak self] in
                guard let self else { return }
                let priorBanner = visibleMenuBanner
                emit(["op": "set_auto_listen", "hub": targetHub, "enabled": !autoListen], from: .menu)
                if visibleMenuBanner != priorBanner { rebuild(preservingEditor: true) }
            }
            reopenForCommand.insert(ObjectIdentifier(toggleAvailable))
            availHeader.addSubview(toggleAvailable)
            availHeader.addSubview(auto)
            layoutBar(in: availHeader, y: 1, height: 22, leading: [toggleAvailable], trailing: [auto])
            _ = host(availHeader, id: "available_header")
            let discoveryBusy = discovery.contains { $0.status == "scanning" || $0.status == "error" }
            for item in discovery where item.status == "scanning" || item.status == "error" {
                let visual = resolveHarnessVisual(item.harness,harnesses:map)
                let text = item.status == "scanning" ? "\(visual.name) · Scanning sessions…" : "\(visual.name) · " + (item.error ?? "Session discovery failed. Try refreshing.")
                let label = textLabel(text,NSRect(x:46,y:4,width:CitoMetrics.menuWidth - 58,height:26),size:10.5,color:item.status == "error" ? CitoPalette.dangerText : CitoPalette.secondaryText)
                label.maximumNumberOfLines = 0; label.lineBreakMode = .byWordWrapping; label.cell?.wraps = true; label.toolTip = text
                label.frame.size.height = max(26, measureWrappedHeight(text, width: label.bounds.width, font: label.font!))
                let row = NSView(frame:NSRect(x:0,y:0,width:CitoMetrics.menuWidth,height:label.frame.height + 8))
                row.addSubview(label); _ = host(row,id:"discovery:\(item.harness)")
            }
            if availableExpanded && !discoveryBusy && visibleAvailable.isEmpty && !localFleet.isEmpty {
                let message = autoListen ? "Auto-Listen is on — open sessions connect automatically" : "All sessions listening on \(targetHub)"
                let width = CitoMetrics.menuWidth - 48
                let font = NSFont.systemFont(ofSize: 11.5)
                let height = max(16, measureWrappedHeight(message, width: width, font: font))
                let emptyTarget = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: height + 12))
                let label = textLabel(message, NSRect(x: 24, y: 6, width: width, height: height), size: 11.5, color: CitoPalette.secondaryText)
                label.maximumNumberOfLines = 0; label.lineBreakMode = .byWordWrapping; label.toolTip = message
                emptyTarget.addSubview(label)
                _ = host(emptyTarget, id: "available_empty_target")
            }
            let pendingReload = hubAvailable.filter { $0.needs_reload == true }
            let reloadCount = targetHubObj?.needs_reload_count ?? pendingReload.count
            if hubConnected && autoListen && reloadCount > 0 {
                let feedback = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 38))
                let sessions = reloadCount == 1 ? "1 session" : "\(reloadCount) sessions"
                // A clipped inventory or mixed commands cannot speak for every session.
                let instruction: String
                if pendingReload.count == reloadCount, let first = pendingReload.first, let command = reloadCommand(first),
                   pendingReload.allSatisfy({ reloadCommand($0) == command }) {
                    instruction = "Run \(command) in \(sessions)"
                } else {
                    instruction = "Reload \(sessions)"
                }
                let caption = textLabel("\(instruction) to finish connecting with Auto-Listen.", NSRect(x: 24, y: 4, width: CitoMetrics.menuWidth - 48, height: 30), size: 11, color: CitoPalette.secondaryText)
                caption.toolTip = caption.stringValue
                caption.maximumNumberOfLines = 2
                caption.cell?.wraps = true
                feedback.addSubview(caption)
                _ = host(feedback, id: "auto_listen_reload_status")
            }
        }
        if availableExpanded && !visibleAvailable.isEmpty {
            let groupsByHarness = Dictionary(grouping: visibleAvailable, by: \.harness)
            let orderedHarnesses = groupsByHarness.keys.sorted { a, b in
                let va = resolveHarnessVisual(a, harnesses: map)
                let vb = resolveHarnessVisual(b, harnesses: map)
                return va.order != vb.order ? va.order < vb.order : a < b
            }
            func candidateIsOpen(_ candidate: Candidate) -> Bool {
                candidate.needs_reload == true || candidate.endpoint_pid != nil || map[candidate.harness]?.pid_bound == false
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
            let reloadFont = NSFont.systemFont(ofSize: 10)
            let commands = visibleAvailable.filter { $0.needs_reload == true }.compactMap(reloadCommand)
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
                if let command = reloadCommand(candidate) { return "Run \(command) in \(harnessName) to enable 1-click listen" }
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
            let wrapWidth = textWidth - (scroll.map(settingsScrollerAllowance) ?? 0)
            var availableRows: [(id: String, view: NSView)] = []
            for (harness, items, groupKey, isCollapsed, visual) in groups {
                let openCount = items.filter { candidateIsOpen($0) }.count
                let noun = openCount == items.count ? "open" : openCount == 0 ? "recent" : "sessions"
                let groupTitle = "\(visual.name) · \(items.count) \(noun)"
                let groupRow = NSView(frame: NSRect(x: 0, y: 0, width: candidateWidth, height: groupHeight))
                let groupControl = MenuControl(groupTitle, frame: NSRect(x: CitoMetrics.menuInset, y: 2, width: candidateWidth - 2 * CitoMetrics.menuInset, height: 24), radius: 6)
                groupControl.identifier = NSUserInterfaceItemIdentifier("toggle_group:\(harness)")
                groupControl.toolTip = visual.tier == "experimental" ? "\(groupTitle) (Experimental)" : groupTitle
                groupControl.setAccessibilityLabel(groupControl.toolTip)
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
                groupControl.label.frame = NSRect(x: 34, y: 4, width: groupControl.bounds.width - 46, height: 16)
                groupControl.label.font = .systemFont(ofSize: 11.5, weight: .semibold)
                groupControl.label.alignment = .left
                groupControl.label.lineBreakMode = .byTruncatingMiddle
                groupControl.pressed = { [weak self] in
                    guard let self = self else { return }
                    if self.collapsedGroups.contains(groupKey) { self.collapsedGroups.remove(groupKey) }
                    else { self.collapsedGroups.insert(groupKey) }
                    self.rebuild(preservingEditor: false)
                }
                reopenForCommand.insert(ObjectIdentifier(groupControl))
                groupRow.addSubview(groupControl)
                availableRows.append((id: "group:\(harness)", view: groupRow))
                if !isCollapsed {
                    for c in items {
                        let hintText = candidateHint(c, harnessName: visual.name)
                        let hintHeight = reloadHintHeight(hintText, textWidth: wrapWidth)
                        let rowHeight = candidateBaseHeight + hintHeight
                        let row = NSView(frame: NSRect(x: 0, y: 0, width: candidateWidth, height: rowHeight))
                        let shortCwd = compactHomePath(c.cwd)
                        let branchSuffix = sessionBranchSuffix(c.branch)
                        let candidateTitle = c.generic_title == true || c.title_fallback_hubs?.contains(targetHub) == true ? visual.name : c.title
                        let info = textLabel(candidateTitle, NSRect(x:46,y:rowHeight-21,width:textWidth,height:16),size:12,weight:.medium,color:.labelColor)
                        info.lineBreakMode = .byTruncatingTail
                        let location = textLabel(compactSessionPath(shortCwd, branchSuffix: branchSuffix, maxWidth:textWidth),NSRect(x:46,y:hintText != nil ? hintHeight+7 : 6,width:textWidth,height:14),size:10.5,color:CitoPalette.secondaryText)
                        location.lineBreakMode = .byTruncatingMiddle
                        location.toolTip = "\(shortCwd)\(branchSuffix)"
                        location.identifier = NSUserInterfaceItemIdentifier("candidate_cwd:\(c.harness):\(c.session_id)")
                        row.addSubview(location)
                        info.toolTip = "\(candidateTitle) — \(c.cwd)"
                        info.identifier=NSUserInterfaceItemIdentifier("candidate_title:\(c.harness):\(c.session_id)")
                        row.addSubview(info)
                        commandGroups[ObjectIdentifier(row)] = "\(candidateTitle) · \(visual.name) · \(shortCwd)\(branchSuffix)"
                        availableRows.append((id: "candidate:\(c.harness):\(c.session_id)", view: row))
                        if let hintText {
                            let hint=textLabel(hintText,NSRect(x:46,y:5,width:textWidth,height:hintHeight),size:10,color:CitoPalette.warningText)
                            hint.maximumNumberOfLines = 0; hint.lineBreakMode = .byWordWrapping; hint.cell?.wraps = true
                            hint.toolTip=hint.stringValue
                            hint.identifier=NSUserInterfaceItemIdentifier("candidate_hint:\(c.harness):\(c.session_id)")
                            row.addSubview(hint)
                            guard let command = reloadCommand(c) else { continue }
                            let reload = MenuControl(command, frame: NSRect(x: actionRight - reloadWidth, y: floor((rowHeight-22)/2), width: reloadWidth, height: 22), leadingSymbol: "doc.on.doc", paddingX: actionPadding)
                            reload.reservedTitles = [(command, "doc.on.doc"), ("✓ Copied", nil)]
                            reload.label.font = reloadFont; reload.layoutContents()
                            let reloadID = "reload:\(c.harness):\(c.session_id)"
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
                        listenBtn.identifier = NSUserInterfaceItemIdentifier("listen:\(c.harness):\(c.session_id)")
                        listenBtn.isEnabled = hubConnected && candidateIsOpen(c)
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
                        info.frame.size.width = min(textWidth, listenBtn.frame.minX - info.frame.minX - 8)
                        location.frame.size.width = info.frame.width
                        let listenRun = { [weak self, weak listenBtn] in
                            guard let self = self else { return }
                            listenBtn?.setPending("Listening…")
                            var action: [String: Any] = ["op": "listen_session", "harness": c.harness, "session_id": c.session_id, "cwd": c.cwd]
                            if let pid = c.endpoint_pid { action["endpoint_pid"] = pid }
                            action["hub"] = targetHub
                            self.emit(action)
                        }
                        listenBtn.pressed = listenRun; row.addSubview(listenBtn)
                    }
                }
            }
            hostRows(availableRows, in: scroll, id: "available_scroll")
            if availableTotal > visibleAvailable.count {
                let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 28))
                let all = MenuControl("Show all \(availableTotal) in Directory…", frame: NSRect(x: 0, y: 0, width: 0, height: 22))
                all.identifier = NSUserInterfaceItemIdentifier("show_all_available")
                all.pressed = { [weak self, weak menu] in
                    guard let self else { return }
                    menu?.cancelTracking()
                    self.openAvailableDirectory(hub: targetHub)
                }
                row.addSubview(all)
                layoutBar(in: row, y: 3, height: 22, leading: [all])
                _ = host(row, id: "available_more_row")
            }
        }
        if let candidate = UpdateCandidate(updateState) {
            let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 32))
            let text = "Update Available (\(candidate.versionLabel))"
            let label = textLabel(text, NSRect(x: 0, y: 0, width: 0, height: 16), weight: .semibold)
            label.identifier = NSUserInterfaceItemIdentifier("menu_update_label")
            label.toolTip = text
            let action = MenuControl(candidate.installsFromMenu ? "Update & Restart" : "Update…",
                                     frame: NSRect(x: 0, y: 0, width: 0, height: 24))
            action.identifier = NSUserInterfaceItemIdentifier("menu_update_action")
            action.style = .prominent
            action.isEnabled = !candidate.installsFromMenu || !updateBusy
            action.pressed = { [weak self, weak menu] in
                self?.runMenuUpdate(candidate)
                menu?.cancelTracking()
            }
            row.addSubview(label)
            row.addSubview(action)
            layoutBar(in: row, y: 4, height: 24, flexible: label, trailing: [action])
            _ = host(row, id: "menu_update_row")
        }
        let footer = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 36))
        if !localFleet.isEmpty || autoListen {
            let title = "Stop This Mac · \(targetHub)"
            let stopAll = MenuControl(title, frame: NSRect(x: 12, y: 6, width: 0, height: 24), leadingSymbol: "stop.fill")
            stopAll.identifier = NSUserInterfaceItemIdentifier("stop_all")
            stopAll.maximumWidth = 166
            stopAll.label.lineBreakMode = .byTruncatingMiddle
            stopAll.reservedTitles = [(title, "stop.fill"), ("Stopping…", nil)]
            stopAll.style = .subtleHeader
            stopAll.toolTip = "Stop this Mac's agent listeners on \(targetHub) and disable Auto-Listen"
            if isPending("unlisten_all", hub: targetHub) { stopAll.setPending("Stopping…") }
            stopAll.pressed = { [weak self] in self?.emit(["op": "unlisten_all", "hub":targetHub]) }
            footer.addSubview(stopAll)
        }
        if let device = listeners.first(where: { $0.hub == targetHub && $0.harness == "human" }) {
            let row = NSView(frame: NSRect(x: 0, y: 0, width: CitoMetrics.menuWidth, height: 30))
            let detach = MenuControl("Detach This Mac from Inbox", frame: NSRect(x: 0, y: 0, width: 0, height: 24))
            detach.identifier = NSUserInterfaceItemIdentifier("detach_inbox_device")
            detach.style = .destructiveHover
            detach.toolTip = "Detach this Mac's inbox from \(targetHub). Other devices and channels stay attached."
            detach.reservedTitles = [("Detach This Mac from Inbox", nil), ("Detaching…", nil)]
            if isPending("unlisten_session", hub: targetHub, target: "human:default") { detach.setPending("Detaching…") }
            detach.pressed = { [weak self, weak detach] in
                guard let self, !self.isPending("unlisten_session", hub: device.hub, target: "human:default") else { return }
                detach?.setPending("Detaching…")
                self.emit(["op": "unlisten_session", "hub": device.hub, "harness": "human", "session_id": "default"], from: .menu)
            }
            row.addSubview(detach)
            layoutBar(in: row, y: 3, height: 24, leading: [detach])
            _ = host(row, id: "menu_device_row")
        }
        let settingsShortcut = NSMenuItem(title: "Settings…", action: #selector(openSettingsShortcut), keyEquivalent: ",")
        settingsShortcut.target = self
        settingsShortcut.keyEquivalentModifierMask = [.command]
        settingsShortcut.isHidden = true
        settingsShortcut.allowsKeyEquivalentWhenHidden = true
        insert(settingsShortcut)
        let quit = MenuControl("Quit Cito ⌘Q", frame: NSRect(x: 262, y: 6, width: 106, height: 24))
        quit.identifier = NSUserInterfaceItemIdentifier("quit")
        quit.style = .subtleHeader
        quit.pressed = { [weak self] in self?.emit(["op": "quit"]) }
        let management = footer.subviews
        footer.addSubview(quit)
        layoutBar(in: footer, y: 6, height: 24, leading: management, trailing: [quit])
        let footerItem = host(footer, id: "footer")
        footerItem.target = self; footerItem.action = #selector(quitMenu)
        footerItem.keyEquivalent = "q"; footerItem.keyEquivalentModifierMask = [.command]
        let inboxShortcut = NSMenuItem(title: "Inbox…", action: #selector(openMenuInbox), keyEquivalent: "2")
        inboxShortcut.target = self
        inboxShortcut.isHidden = true; inboxShortcut.allowsKeyEquivalentWhenHidden = true
        insert(inboxShortcut)
        let directoryShortcut = NSMenuItem(title:"Quick Search…",action:#selector(openDirectoryShortcut),keyEquivalent:"k")
        directoryShortcut.target = self; directoryShortcut.keyEquivalentModifierMask = [.command]
        directoryShortcut.isHidden = true; directoryShortcut.allowsKeyEquivalentWhenHidden = true
        insert(directoryShortcut)
        if hubs.count > 1 {
            for (title, action, key) in [("Previous Hub", #selector(selectPreviousHubShortcut), "["),
                                         ("Next Hub", #selector(selectNextHubShortcut), "]")] {
                let shortcut = NSMenuItem(title: title, action: action, keyEquivalent: key)
                shortcut.target = self
                shortcut.keyEquivalentModifierMask = [.command]
                shortcut.isHidden = true
                shortcut.allowsKeyEquivalentWhenHidden = true
                shortcut.isEnabled = renamingSessionKey == nil
                insert(shortcut)
            }
        }
        updateMenuErrorRow()
        installMenuCommands(groupNames: commandGroups, reopening: reopenForCommand)
    }
    @objc func selectPreviousHubShortcut() { menuState.hubStrip?.selectAdjacent(-1) }
    @objc func selectNextHubShortcut() { menuState.hubStrip?.selectAdjacent(1) }
    @objc func openDirectoryShortcut() {
        cardMenu.cancelTracking()
        if directoryVisible && (directoryPanel?.isKeyWindow == true || headless) { focusDirectorySearch() }
        else if activeUninstallAlert == nil { openDirectoryPanel() }
    }
    @objc func openMenuInbox() {
        guard activeUninstallAlert == nil else { return }
        cardMenu.cancelTracking()
        openDirectoryPanel(mode: .activity)
    }
    @objc func openSettingsShortcut() { cardMenu.cancelTracking(); openSettingsPanel() }
    @objc func quitMenu() { emit(["op": "quit"]) }
}
