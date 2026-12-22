import AppKit

enum DirectoryHarnessSelection: RawRepresentable, Equatable {
    init?(rawValue: String) {
        let prefix = "dir_harness:"
        guard rawValue.hasPrefix(prefix) else { return nil }
        switch String(rawValue.dropFirst(prefix.count)) {
        case "all": self = .all
        case "human": self = .human
        case "plugin:all": self = .plugin("all")
        case let id: self = .plugin(id)
        }
    }
    case all, human, plugin(String)

    var wireHarness: String {
        switch self {
        case .all: return "all"
        case .human: return "human"
        case .plugin(let id): return id
        }
    }

    var wireMode: String {
        switch self {
        case .all: return "all"
        case .human: return "human"
        case .plugin: return "plugin"
        }
    }

    var rawValue: String {
        if case .plugin("all") = self { return "dir_harness:plugin:all" }
        return "dir_harness:\(wireHarness)"
    }
}

final class WorkspaceEmptyState: NSView {
    let heading = textLabel("", .zero, size: CitoMetrics.primaryText, weight: .semibold)
    let detail = textLabel("", .zero, size: CitoMetrics.supportingBodyText, color: CitoPalette.secondaryText)
    let loading = textLabel("", .zero, size: CitoMetrics.sectionFont.pointSize, weight: .semibold)
    enum Action: Equatable {
        case command(String)
        case recovery(Hub, HubReadiness.Recovery, visit: Int)

        static func == (lhs: Self, rhs: Self) -> Bool {
            switch (lhs, rhs) {
            case let (.command(a), .command(b)): return a == b
            case let (.recovery(a, action, visit), .recovery(b, other, otherVisit)):
                return visit == otherVisit && action == other && a.name == b.name &&
                    a.profile_generation == b.profile_generation && a.action_authority == b.action_authority && a.sharesChannelAuthority(with: b)
            default: return false
            }
        }
    }
    var action: (key: Action, control: MenuControl)?

    init() {
        super.init(frame: .zero)
        identifier = NSUserInterfaceItemIdentifier("directory_empty_state")
        heading.identifier = NSUserInterfaceItemIdentifier("directory_empty_heading")
        detail.identifier = NSUserInterfaceItemIdentifier("directory_empty_detail")
        loading.identifier = NSUserInterfaceItemIdentifier("directory_loading")
        for label in [heading, detail, loading] {
            label.alignment = .center
            label.maximumNumberOfLines = 0
            label.lineBreakMode = .byWordWrapping
            label.isHidden = true
            addSubview(label)
        }
        isHidden = true
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }
}

extension Companion {
    func clampedWorkspaceHub(_ hub: String, enabled: [String]) -> String {
        enabled.count > 1 && enabled.contains(hub) ? hub : ""
    }

    func rebuildDirectoryFacetBar() {
        guard directoryVisible || renderingForInspection else { directoryDirty = true; return }
        guard let facetBar = directoryFacetBar,
              let separator = facetBar.subviews.first(where: { $0.identifier?.rawValue == "directory_facet_separator" }) else { return }
        let signature = harnesses.filter { $0.id != "human" && ($0.kind == nil || $0.kind == "agent" || $0.kind == "agent-harness") }
            .sorted { ($0.order, $0.id) < ($1.order, $1.id) }
            .map { (id: $0.id, display_name: $0.display_name) }
        if case .plugin(let id) = directoryHarnessFilter, !signature.contains(where: { $0.id == id }) {
            directoryHarnessFilter = .all
            if directoryVisible, activeDirectoryMode == .directory { queryDirectory() }
        }
        if let lastDirectoryFacetSignature, signature.elementsEqual(lastDirectoryFacetSignature, by: ==) {
            updateDirectoryFacetStyles()
            return
        }
        lastDirectoryFacetSignature = signature
        let choices: [(DirectoryHarnessSelection, String)] = [(.all, "All Types"), (.human, "People")]
            + signature.map { (.plugin($0.id), $0.display_name) }
        if let picker = facetBar.subviews.first(where: { $0.identifier?.rawValue == "directory_type_picker" }) as? InventoryPicker {
            picker.replaceChoices(choices.map { .init($0.rawValue, $1) }, selected: directoryHarnessFilter.rawValue)
        } else {
            let titles = Dictionary(uniqueKeysWithValues: choices.map { ($0.rawValue, $1) })
            let picker = InventoryPicker(frame: NSRect(x: separator.frame.maxX + 6, y: 4, width: 200, height: 24),
                id: "directory_type_picker", label: "Directory Type", values: choices.map(\.0),
                selected: directoryHarnessFilter, title: { titles[$0.rawValue] ?? $0.wireHarness }) { [weak self] selection in
                guard let self, directoryHarnessFilter != selection else { return }
                directoryHarnessFilter = selection
                updateDirectoryFacetStyles()
                updateDirectoryEmptyState()
                queryDirectory()
            }
            picker.scrollReceiver = directoryScrollView
            facetBar.addSubview(picker)
        }
        updateDirectoryFacetStyles()
    }

    var matchesActivityProjection: Bool {
        activityProjection.scopeRevision == workspaceNavigation.scopeRevision && activityProjection.visit == directoryVisitGeneration &&
            serverActivityHub == directoryHub && serverActivityFilter == activeActivityFilter &&
            serverActivityQuery.utf8.elementsEqual(directoryQuery.utf8)
    }

    var matchesCurrentProjection: Bool {
        if activeDirectoryMode == .activity { return matchesActivityProjection }
        return matchesDirectoryProjection
    }

    func updateDirectoryFacetStyles() {
        guard directoryVisible || renderingForInspection else { directoryDirty = true; return }
        updateDirectoryShortcuts()
        let isActivity = activeDirectoryMode == .activity
        if let control = directoryFacetControls["activity_list_actions"] {
            control.isHidden = !isActivity
            if isActivity { updateActivityBulkMenu(control) }
        }
        guard let bar = directoryFacetBar else { return }
        bar.subviews.first { $0.identifier?.rawValue == "directory_facet_separator" }?.isHidden = isActivity
        for (trackID, selectionID, hidden) in [
            ("directory_scope_track", "dir_scope:\(activeDirectoryScope.rawValue)", isActivity),
            ("activity_filter_track", "act_filter:\(activeActivityFilter.rawValue)", !isActivity)
        ] {
            let segments = bar.subviews.first { $0.identifier?.rawValue == trackID } as? SegmentBar
            segments?.isHidden = hidden
            segments?.select(directoryFacetControls[selectionID])
        }
        if let picker = bar.subviews.first(where: { $0.identifier?.rawValue == "directory_type_picker" }) as? InventoryPicker {
            picker.isHidden = isActivity
            picker.select(picker.itemArray.first { $0.identifier?.rawValue == directoryHarnessFilter.rawValue })
            picker.scrollReceiver = directoryScrollView
        }
        if let hub = bar.subviews.first(where: { $0.identifier?.rawValue == "directory_hub_picker" }) as? InventoryPicker {
            let names = enabledDirectoryHubs
            hub.isHidden = names.count <= 1
            hub.replaceChoices([.init("", "All Hubs")] + names.map { .init($0, $0) }, selected: directoryHub)
        }
        layoutComposer()
        layoutWorkspaceChrome()
        refreshMessageReader()
    }

    func layoutDirectoryEmptyState(_ box: WorkspaceEmptyState, in bounds: NSRect, bottom: CGFloat, top: CGFloat) {
        let width = min(520, bounds.width)
        let inset = CitoMetrics.sectionGap + CitoMetrics.inlineGap
        let labelWidth = max(0, width - 2 * inset)
        var y: CGFloat = 0
        if let control = box.action?.control, !control.isHidden {
            let buttonWidth = min(max(188, control.reservedWidth), labelWidth)
            control.frame = NSRect(x: (width - buttonWidth) / 2, y: 0, width: buttonWidth, height: 28)
            y = control.frame.maxY + CitoMetrics.sectionGap
        }
        for field in [box.detail, box.heading, box.loading] where !field.isHidden {
            let height = max(field.measuredIntrinsicHeight, field.measuredHeight(forWidth: labelWidth))
            field.frame = NSRect(x: inset, y: y, width: labelWidth, height: height)
            y = field.frame.maxY + CitoMetrics.relatedGap
        }
        let height = max(0, y - CitoMetrics.relatedGap)
        box.frame = NSRect(x: bounds.midX - width / 2, y: bottom + max(0, (top - bottom - height) / 2),
                           width: width, height: height)
    }

    var workspaceListIsEmpty: Bool {
        activeDirectoryMode == .directory ? directoryRows.isEmpty : activityFilteredItems.isEmpty
    }

    var showsWorkspaceEmptyState: Bool {
        workspaceListIsEmpty && !showingCompactReader && currentDirectoryQueryNotice == nil
    }

    func updateDirectoryEmptyState() {
        guard let root = workspaceView else { return }
        updateDirectoryActionAvailability()
        let box = root.emptyState
        box.isHidden = !showsWorkspaceEmptyState
        guard !box.isHidden else { return }
        defer {
            layoutDirectoryEmptyState(box, in: root.bounds, bottom: directoryScrollView?.frame.minY ?? 28,
                                      top: directoryScrollView?.frame.maxY ?? root.bounds.height - 78)
        }
        let names = enabledDirectoryHubs
        let coverage = networkCoverage
        // Before a result, only an explicitly selected Hub can offer connection
        // recovery. An All Hubs search may itself select a different Hub.
        let failedHub = coverage.flatMap { $0.failedHubs.count == 1 && $0.status != .missing_slot ? $0.failedHubs[0] : nil }
        let recoveryHub = failedHub ?? (coverage == nil && activeDirectoryMode == .directory ? directoryHub : "")
        let unavailable = hubs.first { $0.enabled && $0.name == recoveryHub && $0.readiness.recovery != nil }
        if !matchesCurrentProjection && unavailable == nil {
            box.loading.stringValue = activeDirectoryMode == .activity ? "Loading Activity…" : "Loading Directory…"
            box.loading.isHidden = false
            box.heading.isHidden = true
            box.detail.isHidden = true
            box.action?.control.isHidden = true
            return
        }
        let title: String, subtitle: String, id: String, label: String
        let action:()->Void
        if let hub = unavailable, let recovery = hub.readiness.recovery {
            let readiness = hub.readiness
            title = readiness.availabilityLabel
            switch recovery {
            case .signIn: subtitle = "Sign in to search this Hub."
            case .switchAccount: subtitle = "Switch to an account with access to search this Hub."
            case .editHub: subtitle = readiness.detail
            case .hubSettings: subtitle = "Check the Hub connection to search for sessions and people."
            }
            id = recovery.hubAction != nil ? "dir_empty_sign_in" : "dir_empty_hub_settings"
            label = recovery.title
            action = {} // The shared recovery control owns this action.
        } else if let coverage, let issue = networkTitle(coverage) {
            subtitle = issue
            switch coverage.status {
            case .unknown, .conflict:
                title = coverage.status == .unknown ? "Search Hub not resolved" : "Conflicting Hub filters"
                id = "dir_empty_reset_search"; label = "Reset Search"
                action = { [weak self] in
                    self?.directorySearchField?.stringValue = ""
                    self?.updateDirectoryQuery("")
                }
            case .missing_slot:
                title = "Hub connection not available"
                id = "dir_empty_open_hubs"; label = "Hub Settings…"
                action = { [weak self] in self?.openSettingsPanel(tab: .hubs) }
            default:
                title = "Directory results may be incomplete"
                id = "dir_empty_retry"; label = "Retry Search"
                action = { [weak self] in self?.queryDirectory() }
            }
        } else if activeDirectoryMode == .directory, directoryHub.isEmpty, activeDirectoryScope == .all, directoryHarnessFilter == .all,
                  directoryQuery.trimmedWhitespace.isEmpty, !names.isEmpty {
            title = "No sessions or people yet"
            subtitle = "Set up an agent app, then open a session to find it here."
            id = "directory_open_apps"; label = "Set Up Agent Apps…"
            action = { [weak self] in self?.closeDirectoryPanel(); self?.openSettingsPanel(tab: .apps) }
        } else if activeDirectoryMode == .directory {
            title = "No matching sessions or people"; subtitle = "No sessions or people match your current search or filters."
            id = "directory_reset_filters"; label = "Reset Filters"
            action = { [weak self] in
                guard let self else { return }
                self.directoryQuery = ""; self.activeDirectoryScope = .all; self.directoryHarnessFilter = .all
                self.directorySearchField?.stringValue = ""
                if self.directoryHub.isEmpty {
                    self.updateDirectoryFacetStyles()
                    self.updateDirectoryEmptyState()
                    self.queryDirectory()
                } else { self.setDirectoryHub("") }
            }
        } else if !directoryHub.isEmpty || unreadCount > activityUnreadCount {
            title = directoryHub.isEmpty ? "Unread messages outside this view" : "No matching messages on \(directoryHub)"
            subtitle = unreadCount > activityUnreadCount
                ? "There are unread messages outside the current view."
                : "Activity is filtered to \(directoryHub)."
            id = "act_empty_show_all_hubs"; label = "Show All Hubs"
            action = { [weak self] in
                guard let self else { return }
                let showUnread = unreadCount > activityUnreadCount
                switchDirectoryMode(.activity) {
                    $0.activity.hub = ""
                    if showUnread {
                        $0.activity.query = ""
                        $0.activeActivityFilter = .unread
                    }
                }
            }
        } else if !directoryQuery.trimmedWhitespace.isEmpty {
            title="No matching messages"; subtitle="No messages match your search."
            id="act_reset_search"; label="Reset Search"
            action = { [weak self] in
                self?.directorySearchField?.stringValue = ""
                self?.updateDirectoryQuery("")
            }
        } else if activeActivityFilter != .all && matchesActivityProjection && activityHasAny {
            title = activeActivityFilter == .unread ? "All caught up" : "No messages addressed to you"
            subtitle = activeActivityFilter == .unread ? "You have no unread messages." : "Messages to your agent sessions are in All Activity."
            id="act_empty_show_all"; label="Show All Activity"
            action={ [weak self] in self?.activeActivityFilter = .all; self?.updateDirectoryFacetStyles(); self?.updateDirectoryEmptyState(); self?.queryDirectory() }
        } else {
            title = activeActivityFilter == .unread ? "All caught up" : "No recent message activity"
            subtitle = activeActivityFilter == .unread ? "You have no unread messages." : "Messages sent between your sessions and channels will appear here."
            id="act_empty_open_channels"; label="Configure Human Channels…"
            action = { [weak self] in
                guard let self else { return }
                let hub = directoryHub
                closeDirectoryPanel()
                configureHumanChannels(on: hub)
            }
        }
        box.loading.isHidden = true
        box.heading.stringValue = title
        box.heading.textColor = unavailable?.readiness.color ?? .labelColor
        box.heading.isHidden = false
        box.detail.stringValue = subtitle
        box.detail.toolTip = subtitle
        box.detail.isHidden = false
        let key: WorkspaceEmptyState.Action = if let hub = unavailable, let recovery = hub.readiness.recovery {
            .recovery(hub, recovery, visit: directoryVisitGeneration)
        } else { .command(id) }
        if box.action?.key != key {
            box.action?.control.removeFromSuperview()
            let button: MenuControl
            switch key {
            case let .recovery(hub, recovery, visit):
                button = makeHubRecoveryControl(hub: hub.name, recovery: recovery, id: id, frame: .zero, from: .directory,
                    displayedHub: hub) { [weak self, weak box] in
                    guard let self, self.directoryVisitGeneration == visit,
                          box?.isHidden == false, box?.action?.key == key, box?.action?.control.isHidden == false,
                          let current = self.hubs.first(where: { $0.name == hub.name && $0.enabled }) else { return false }
                    return current.readiness.recovery == recovery && key == .recovery(current, recovery, visit: visit)
                }
            case .command:
                button = MenuControl(label, frame: .zero, radius: 6)
                button.identifier = NSUserInterfaceItemIdentifier(id)
                button.pressed = action
            }
            box.addSubview(button)
            box.action = (key, button)
        }
        if let button = box.action?.control {
            button.isHidden = false
            if case let .recovery(hub, recovery, _) = key, recovery.hubAction != nil {
                if hubSignInPending(hub.name) {
                    if button.isEnabled { button.setPending("Signing In…") }
                } else if !button.isEnabled {
                    button.clearFeedback(title: recovery.title, accessibilityLabel: recovery.title)
                    button.isEnabled = true
                }
            }
        }
    }
}
