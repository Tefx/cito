import AppKit

enum DirectoryHarnessSelection: Equatable {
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

    var controlID: String {
        self == .plugin("all") ? "dir_harness:plugin:all" : "dir_harness:\(wireHarness)"
    }
}

private final class DirectorySearchField: NSSearchField {
    func focusForSearch() {
        if window?.makeFirstResponder(self) == true { selectText(nil) }
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection([.command, .shift, .control, .option])
        // Fall back to the ANSI F position on input sources without a Latin F.
        if flags == [.command], event.charactersIgnoringModifiers?.lowercased() == "f" ||
            (panelShortcutCharacter(event) == nil && event.keyCode == 3) {
            focusForSearch()
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}

private final class DirectoryComposerView: SurfaceView {
    var authority: Hub?
    var availabilityError: String?
}

private final class DirectoryHubMenuItem: NSMenuItem {
    var selected: (() -> Void)?
    @objc func choose() { selected?() }
}

private extension DirectoryRow {
    enum ID: Hashable {
        case section(String), peer(String), candidate(hub: String, harness: String, session: String, endpoint: UInt64?)
    }

    var id: ID {
        switch self {
        case .sectionHeader(let id, _): return .section(id)
        case .peer(let peer): return .peer(peer.scoped_id)
        case .candidate(let candidate):
            return .candidate(hub: candidate.hub, harness: candidate.harness, session: candidate.session_id, endpoint: candidate.endpoint_pid)
        }
    }

    var isSection: Bool {
        if case .sectionHeader = self { return true }
        return false
    }

    func promotes(_ candidate: DirectoryCandidate) -> Bool {
        guard case .peer(let peer) = self else { return false }
        return peer.is_self_principal == true && peer.hub == candidate.hub &&
            peer.harness == candidate.harness && peer.session_id == candidate.session_id
    }
}

extension Companion: NSTableViewDataSource, NSTableViewDelegate {

    private var selectedDirectoryTableRow: Int? {
        if directoryMode == "activity" {
            return activityFilteredItems.indices.contains(directorySelectedIndex) ? directorySelectedIndex : nil
        }
        return directoryRow(at: directorySelectedIndex)?.isSection == false ? directorySelectedIndex : nil
    }

    private var selectedDirectoryResult: DirectoryRow? {
        guard directoryMode == "directory", let row = selectedDirectoryTableRow else { return nil }
        return directoryRow(at: row)
    }

    private static let copyCandidateNotice = "copy_candidate_address"
    func endDirectoryVisit() {
        directoryVisitGeneration += 1
        resetDirectoryActionContext()
    }

    func resetDirectoryActionContext() {
        activityClearConfirmation = nil
        directoryActionOwner = nil
        directoryQueryOwner = nil
        directoryQuerySynchronized = false
        directoryQueryNotice = nil
        clearDirectoryActionError()
    }

    func setDirectoryHub(_ hub: String) {
        guard hub != directoryHub, hub.isEmpty || enabledDirectoryHubs.contains(hub) else { return }
        directoryHub = hub
        refreshDirectoryViews()
        if directoryVisible { queryDirectory() }
    }

    func clearDirectoryActionError() {
        directoryActionNotice = nil
        updateDirectoryWarnings()
    }

    func settleDirectoryAction(_ message: String?, advisory: Bool = false) {
        let owner = directoryActionOwner
        directoryActionOwner = nil
        directoryActionNotice = message.flatMap { $0.isEmpty ? nil : .init($0, owner: owner, advisory: advisory) }
        updateDirectoryWarnings()
    }

    private var currentDirectoryQueryNotice: Diagnostic? {
        guard let notice = directoryQueryNotice, let owner = directoryQueryOwner,
              notice.owner?.scope == owner.scope else { return nil }
        return notice
    }

    func settleDirectoryQueryFailure(_ message: String?, request: String?) -> Bool {
        guard let owner = directoryQueryOwner, owner.scope.tab == directoryMode, owner.scope.hub == directoryHub,
              request == owner.requestID || (request == nil && directoryMode == "directory"),
              let message, !message.isEmpty else { return false }
        directoryQuerySynchronized = false
        updateActionBanner(message, owner: owner)
        return true
    }

    func invalidateDirectoryAuthority(_ hub: String) {
        // Fence the open draft even if live Hub metadata has not caught up to Settings.
        if composerTargetHub == hub {
            (directoryComposerBar as? DirectoryComposerView)?.authority = nil
            refreshComposerAvailability()
        }
        func includes(_ selection: String) -> Bool { selection.isEmpty || selection == hub }
        func belongs(_ peer: RemotePeer) -> Bool { peer.hub == hub || (peer.hub == nil && peer.scoped_id.hasPrefix(hub + ":")) }
        for peer in directoryAllPeers where belongs(peer) { feedback.expire(peer.copyFeedbackKey) }
        for item in activityAllItems where item.hub == hub { feedback.expire(item.copyFeedbackKey) }
        directoryAllPeers.removeAll(where: belongs)
        directoryFilteredPeers.removeAll(where: belongs)
        activityAllItems.removeAll { $0.hub == hub }
        activityFilteredItems.removeAll { $0.hub == hub }
        if includes(serverDirectoryHub) {
            serverDirectoryQuery = nil
            directoryMatchedCount = directoryAllPeers.count
            scopedDirectoryOnlineCount = directoryAllPeers.count
            directoryWarnings = []
            directoryWarningKinds = [:]
        }
        if includes(serverActivityHub) {
            serverActivityFilter = nil
            activitySnapshot = nil
            activityTotal = nil
            activityUnreadCount = activityAllItems.count(where: \.unread)
        }
        guard includes(directoryHub) else { return }
        directoryViewports.removeAll()
        mountedDirectoryMode = nil // Do not recapture the invalidated mounted viewport.
        directoryDirty = true
        endDirectoryVisit()
    }

    private enum WarningKind: String { case auth = "auth_required", unavailable, unknown }

    private func directoryWarningKind(_ warning: String) -> WarningKind {
        guard let separator = warning.range(of: ": ") else { return .unknown }
        let name = String(warning[..<separator.lowerBound])
        if let kind = directoryWarningKinds[name] { return WarningKind(rawValue: kind) ?? .unknown }
        guard let readiness = hubs.first(where: { $0.name == name })?.readiness else { return .unknown }
        if readiness.requiresAuthentication { return .auth }
        return readiness == .connected ? .unknown : .unavailable
    }

    func updateDirectoryWarnings() {
        guard directoryVisible || renderingForInspection else { directoryDirty = true; return }
        guard let label = directoryWarningLabel, let warning = label.superview, let scroll = directoryScrollView,
              let retry = warning.subviews.first(where: { $0.identifier?.rawValue == "directory_query_retry" }) else { return }
        let queryNotice = currentDirectoryQueryNotice
        let warnings = directoryMode == "directory" && serverDirectoryHub == directoryHub ? directoryWarnings : []
        // Activity query recovery takes precedence over action notices until a successful refresh.
        let notice = directoryMode == "activity" ? queryNotice ?? directoryActionNotice : directoryActionNotice ?? queryNotice
        let error = notice?.advisory == false ? notice?.message : nil
        let advisory = notice?.advisory == true
        let hasWarning = error != nil || advisory || !warnings.isEmpty
        warning.isHidden = !hasWarning
        label.isHidden = !hasWarning
        retry.isHidden = queryNotice == nil
        let candidateGuidance = directoryMode == "directory" && notice?.owner?.op == Self.copyCandidateNotice
        if candidateGuidance, let notice {
            label.stringValue = notice.message
        } else if let error {
            if directoryMode == "directory", notice?.owner?.op == "hub_action" {
                label.stringValue = error
            } else if directoryMode == "activity" {
                label.stringValue = queryNotice != nil ? "Cannot refresh Activity. Retry to update the results." : "Cannot update Activity. Please try again."
            } else {
                label.stringValue = "Cannot refresh Directory. Showing the last available results."
            }
        } else if advisory {
            label.stringValue = "Action completed. Results may be incomplete."
        } else {
            let kinds = Set(warnings.map(directoryWarningKind))
            if kinds == [.auth] {
                label.stringValue = "Some Hubs require authentication. Results may be incomplete."
            } else if kinds == [.unavailable] {
                label.stringValue = "Some Hubs are unavailable. Results may be incomplete."
            } else if kinds.contains(.auth) {
                label.stringValue = "Some Hubs are unavailable or require authentication. Results may be incomplete."
            } else {
                label.stringValue = "Some Hubs could not be searched. Results may be incomplete."
            }
        }
        // Keep the Hub-specific guidance available without changing banner precedence.
        label.toolTip = notice?.message ?? warnings.joined(separator: "\n")
        label.textColor = candidateGuidance ? CitoPalette.secondaryText : (error != nil ? CitoPalette.dangerText : CitoPalette.warningText)
        let top = directoryFacetBar?.frame.minY ?? 362
        let bottom: CGFloat = directoryComposerBar?.isHidden == false ? directoryComposerBar?.frame.maxY ?? 72 : 28
        var warningHeight: CGFloat = 0
        if hasWarning {
            let padding: CGFloat = 8
            let availableHeight = max(0, top - bottom - padding)
            layoutBar(in: warning, insetLeft: 16, insetRight: 16, y: 0, height: availableHeight, flexible: label, trailing: [retry])
            warningHeight = max(retry.isHidden ? 20 : retry.frame.height, label.frame.height) + padding
            let shift = (warningHeight - availableHeight) / 2
            label.frame.origin.y += shift
            if !retry.isHidden { retry.frame.origin.y += shift }
        }
        warning.frame.origin.y = top - warningHeight
        warning.frame.size.height = warningHeight
        scroll.frame = NSRect(x: 0, y: bottom, width: warning.frame.width, height: max(0, warning.frame.minY - bottom))
        if !matchesCurrentProjection { updateDirectoryEmptyState() }
    }

    func showMessageCopyError(_ message: String) {
        let ownsFeedback = latestDirectoryActionRequestId != nil && pendingMessageCopy?.requestId == latestDirectoryActionRequestId
        pendingMessageCopy = nil
        guard ownsFeedback else { return }
        settleDirectoryAction(message)
    }
    func queryDirectory(op: String = "query_directory") {
        let directoryRequestId = UUID().uuidString
        directoryQueryOwner = bannerOwner(surface: .directory, op: op, hub: directoryHub,
                                          requestID: directoryRequestId, inlineTarget: .directoryQuery)
        directoryQuerySynchronized = false
        emit(["op":op,"request_id":directoryRequestId,"hub":directoryHub,"query":directoryQuery,"scope":directoryScopeFilter,"harness":directoryHarnessFilter.wireHarness,"harness_mode":directoryHarnessFilter.wireMode,"mode":directoryMode,"filter":activityFilter])
    }

    func updateDirectoryQuery(_ query: String) {
        directoryQuery = query
        // Keep the last daemon rows mounted; a draft query cannot change the result set.
        updateDirectoryEmptyState()
        updateDirectoryFacetStyles()
        queryDirectory()
    }

    func layoutComposer() {
        guard let bar=directoryComposerBar,let target=composerTargetPill,let input=composerInputField,let send=composerSendButton,let cancel=bar.subviews.first(where:{$0.identifier?.rawValue == "composer_cancel"}) as? MenuControl else{return}
        cancel.isEnabled = !draftEditFenceActive
        cancel.label.stringValue=composerReplySignalId == nil ? "Close" : "Cancel"
        cancel.frame.size.width=MenuControl.intrinsicWidth(cancel.label.stringValue)
        cancel.toolTip=composerReplySignalId == nil ? "Close draft (Esc)" : "Cancel reply (Esc)"
        let availabilityError = (bar as? DirectoryComposerView)?.availabilityError
        let message = availabilityError ?? composerError
        let width = bar.bounds.width - 32
        let detailHeight = message.isEmpty ? 0 : max(15, measureWrappedHeight(message, width: width,
            font: composerErrorLabel?.font ?? .systemFont(ofSize: 10.5)))
        bar.frame.size.height = detailHeight == 0 ? 44 : 47 + detailHeight
        bar.subviews.first { $0.identifier?.rawValue == "composer_divider" }?.frame.origin.y = bar.bounds.height - 1
        layoutBar(in:bar,insetLeft:16,insetRight:12,y:bar.bounds.height - 34,height:24,spacing:6,leading:[target],flexible:input,trailing:[send,cancel])
        composerErrorLabel?.frame = NSRect(x: 16, y: 6, width: width, height: detailHeight)
        composerErrorLabel?.stringValue = message
        composerErrorLabel?.toolTip = message
        composerErrorLabel?.isHidden = message.isEmpty
        if pendingComposer == nil {
            send.isEnabled = !draftEditFenceActive && availabilityError == nil
            send.toolTip = availabilityError ?? "Send message (Return)"
        }
    }
    func setComposerStatus(_ message: String) {
        composerError = message
        layoutComposer()
        updateDirectoryWarnings()
    }

    func showComposerDirectoryNotice(_ message: String, owner: DiagnosticOwner, advisory: Bool = false) {
        updateActionBanner(message, owner: owner, advisory: advisory)
    }

    func showComposerFailure(_ error: String?, owner: DiagnosticOwner) {
        if directoryComposerBar?.isHidden == false {
            setComposerStatus(error ?? "Send failed. Your draft is preserved.")
        } else {
            showComposerDirectoryNotice(error ?? "Send failed.", owner: owner)
        }
    }

    // MARK: - Surface 2: Network Directory & Activity Window

    private static let directoryWidth: CGFloat = 736
    private static let facetRowHeight: CGFloat = 32

    private var directorySearchPlaceholder: NSAttributedString {
        let title = directoryMode == "activity" ? "Search messages, people, or sessions…" : "Search by user, repo, title, host, or #id…"
        return NSAttributedString(string: title, attributes: [.foregroundColor: CitoPalette.secondaryText])
    }

    func ensureDirectoryPanel(width: CGFloat = Companion.directoryWidth) {
        ensureEditMainMenu()
        if directoryPanel != nil { return }
        let window = makeKeyWindow(title: "Directory & Activity", width: width, height: 440, headerHeight: 46, appearance: testAppearance)
        window.delegate = self

        let root = NSView(frame: NSRect(x: 0, y: 0, width: width, height: 440))
        root.identifier = NSUserInterfaceItemIdentifier("directory_panel")

        let effect = NSVisualEffectView(frame: root.bounds)
        effect.material = .windowBackground
        effect.blendingMode = .behindWindow
        effect.state = .followsWindowActiveState
        root.addSubview(effect)

        window.onKey = { [weak self] key in self?.handleDirectoryKey(key) }
        window.handlesNativeShortcuts = headless

        // Top Search Bar
        let searchBar = NSView(frame: NSRect(x: 0, y: 394, width: width, height: 46))
        searchBar.identifier = NSUserInterfaceItemIdentifier("directory_search_bar")
        let searchField = DirectorySearchField(frame: NSRect(x: 256, y: 9, width: width - 270, height: 28))
        searchField.identifier = NSUserInterfaceItemIdentifier("directory_search")
        searchField.setAccessibilityLabel("Search directory and activity")
        searchField.placeholderAttributedString = directorySearchPlaceholder
        searchField.delegate = self
        searchBar.addSubview(searchField)
        directorySearchField = searchField

        searchBar.addSubview(roundedView(NSRect(x: 0, y: 0, width: width, height: 1), radius: 0, color: .labelColor.withAppearanceAlpha(0.08)))
        root.addSubview(searchBar)

        // Facet Bar
        let facetBar = NSView(frame: NSRect(x: 0, y: searchBar.frame.minY - Self.facetRowHeight,
                                           width: width, height: Self.facetRowHeight))
        facetBar.identifier = NSUserInterfaceItemIdentifier("directory_facet_bar")
        let facetFrame = facetBar.bounds.insetBy(dx: 16, dy: 0)
        let geometry = Self.directoryFacetGeometry
        let scopePills = [("all", "All Nodes"), ("mine", "Mine")].map { value, title in
            directoryFacetPill(title, id: "dir_scope:\(value)") { [weak self] in
                guard let self else { return }
                self.directoryScopeFilter = value
                self.updateDirectoryFacetStyles()
                self.updateDirectoryEmptyState()
                self.queryDirectory()
            }
        }
        let scopeTrack = SegmentedPillStrip.mount(in: facetBar, frame: facetFrame, id: "directory_scope_track",
                                                  geometry: geometry, pills: scopePills,
                                                  selected: directoryFacetControls["dir_scope:\(directoryScopeFilter)"])
        let facetSeparator = roundedView(NSRect(x: scopeTrack.frame.maxX + 6, y: 9, width: 1, height: 14), radius: 0, color: .separatorColor)
        facetSeparator.identifier = NSUserInterfaceItemIdentifier("directory_facet_separator")
        facetBar.addSubview(facetSeparator)

        let actPills = [("me", "For Me"), ("all", "All Activity"), ("unread", "Unread")].map { value, title in
            directoryFacetPill(title, id: "act_filter:\(value)") { [weak self] in
                guard let self else { return }
                self.activityFilter = value
                self.updateDirectoryFacetStyles()
                self.updateDirectoryEmptyState()
                self.queryDirectory()
            }
        }
        let activityTrack = SegmentedPillStrip.mount(in: facetBar, frame: facetFrame, id: "activity_filter_track",
                                                     geometry: geometry, pills: actPills,
                                                     selected: directoryFacetControls["act_filter:\(activityFilter)"])
        activityTrack.isHidden = true
        let hubPill = directoryFacetPill("All Hubs ⌄", id: "dir_hub_filter") {}
        hubPill.maximumWidth = Self.directoryHubPillMaximumWidth
        hubPill.label.lineBreakMode = .byTruncatingMiddle
        hubPill.pressed = { [weak self, weak hubPill] in
            guard self?.headless == false, let hubPill else { return }
            hubPill.menu?.popUp(positioning: nil, at: .zero, in: hubPill)
        }
        facetBar.addSubview(hubPill)
        let markReadBtn = MenuControl("✓ Read All", frame: NSRect(x: 390, y: 5, width: 88, height: 22), radius: 11)
        markReadBtn.identifier = NSUserInterfaceItemIdentifier("activity_mark_all_read")
        markReadBtn.label.font = .systemFont(ofSize: 11, weight: .medium)
        markReadBtn.isHidden = true
        markReadBtn.pressed = { [weak self] in
            guard let self, self.canReadAllActivity, !self.activityClearConfirm else { return }
            self.emit(["op":"ack_signals","ack_all":true,"hub":self.directoryHub,"filter":self.activityFilter,"query":self.directoryQuery])
            self.queryDirectory()
        }
        facetBar.addSubview(markReadBtn)
        directoryFacetControls["activity_mark_all_read"] = markReadBtn
        let clear = MenuControl("Clear…",frame:NSRect(x:0,y:5,width:76,height:22),leadingSymbol:"trash",radius:11)
        clear.label.font = .systemFont(ofSize: 11, weight: .medium)
        clear.identifier = NSUserInterfaceItemIdentifier("activity_clear")
        clear.isHidden = true
        clear.style = .destructiveHover
        clear.pressed = { [weak self] in
            guard let self, self.activityClearCount > 0, let snapshot = self.activitySnapshot else { return }
            self.activityClearConfirmation = .init(snapshot: snapshot, count: self.activityClearCount)
            self.updateDirectoryFacetStyles()
        }
        facetBar.addSubview(clear); directoryFacetControls["activity_clear"] = clear

        facetBar.addSubview(roundedView(NSRect(x: 0, y: 0, width: width, height: 1), radius: 0, color: .labelColor.withAppearanceAlpha(0.08)))
        directoryFacetBar = facetBar
        root.addSubview(facetBar)
        updateDirectoryModePills()
        rebuildDirectoryFacetBar()

        // Virtualized Result List
        let scroll = NSScrollView(frame: NSRect(x: 0, y: 28, width: width, height: 334))
        scroll.identifier = NSUserInterfaceItemIdentifier("directory_scroll")
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        let table = NSTableView(frame: NSRect(origin: .zero, size: scroll.contentSize))
        table.autoresizingMask = [.width]
        table.columnAutoresizingStyle = .lastColumnOnlyAutoresizingStyle
        table.identifier = NSUserInterfaceItemIdentifier("directory_table")
        if #available(macOS 11.0, *) { table.style = .plain }
        table.rowHeight = 52
        table.intercellSpacing = .zero
        table.headerView = nil
        table.backgroundColor = .clear
        table.selectionHighlightStyle = .regular
        table.allowsEmptySelection = false
        let col = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("peer"))
        col.width = scroll.contentSize.width
        table.addTableColumn(col)
        table.delegate = self
        table.dataSource = self
        scroll.documentView = table
        directoryTableView = table
        directoryScrollView = scroll
        root.addSubview(scroll)
        let warning = NSView(frame: NSRect(x: 0, y: 362, width: root.bounds.width, height: 0))
        warning.identifier = NSUserInterfaceItemIdentifier("directory_warning")
        warning.isHidden = true
        let warningLabel = textLabel("", .zero, size: 11, color: CitoPalette.secondaryText)
        warningLabel.identifier = NSUserInterfaceItemIdentifier("directory_warning_label")
        warningLabel.isHidden = true
        warningLabel.maximumNumberOfLines = 0
        warningLabel.lineBreakMode = .byWordWrapping
        warning.addSubview(warningLabel)
        directoryWarningLabel = warningLabel
        let retry = MenuControl("Retry", frame: NSRect(x: 0, y: 0, width: MenuControl.intrinsicWidth("Retry"), height: 22))
        retry.identifier = NSUserInterfaceItemIdentifier("directory_query_retry")
        retry.toolTip = "Retry the current search"
        retry.setAccessibilityLabel("Retry search")
        retry.isHidden = true
        retry.pressed = { [weak self] in
            guard let self, self.currentDirectoryQueryNotice != nil else { return }
            self.queryDirectory()
        }
        warning.addSubview(retry)
        root.addSubview(warning)

        // Bottom Single-Line Composer Bar
        let composer = DirectoryComposerView(frame: NSRect(x: 0, y: 28, width: width, height: 44), radius: 0,
            color: .windowBackgroundColor.withAppearanceAlpha(0.92))
        composer.identifier = NSUserInterfaceItemIdentifier("directory_composer")
        composer.isHidden = true
        let divider=roundedView(NSRect(x:0,y:43,width:width,height:1),radius:0,color:.labelColor.withAppearanceAlpha(0.12))
        divider.identifier=NSUserInterfaceItemIdentifier("composer_divider"); composer.addSubview(divider)

        let targetPill = roundedView(NSRect(x:12,y:10,width:120,height:24),radius:6,color:.labelColor.withAppearanceAlpha(0.08),border:.labelColor.withAppearanceAlpha(0.14))
        targetPill.identifier = NSUserInterfaceItemIdentifier("composer_target")
        let targetLabel=textLabel("",NSRect(x:6,y:4,width:108,height:16),size:11,weight:.medium)
        targetPill.addSubview(targetLabel); composerTargetLabel=targetLabel
        composer.addSubview(targetPill)
        composerTargetPill = targetPill

        let inputField = NSTextField(frame: NSRect(x: 138, y: 10, width: 274, height: 24))
        inputField.identifier = NSUserInterfaceItemIdentifier("composer_input")
        inputField.setAccessibilityLabel("Message")
        inputField.placeholderString = "Write a message…"
        inputField.isEditable = !draftEditFenceActive
        inputField.isSelectable = true
        inputField.isBezeled = true
        inputField.bezelStyle = .roundedBezel
        inputField.font = .systemFont(ofSize: 12)
        inputField.delegate = self
        composer.addSubview(inputField)
        composerInputField = inputField

        let sendBtn = MenuControl("Send ⏎", frame: NSRect(x: 410, y: 10, width: max(MenuControl.intrinsicWidth("Send ⏎"),MenuControl.intrinsicWidth("Sending…")), height: 24), radius: 6)
        sendBtn.reservedTitles = [("Send ⏎", nil), ("Sending…", nil), ("✓ Sent", nil)]
        sendBtn.identifier = NSUserInterfaceItemIdentifier("composer_send")
        sendBtn.style = .prominent
        sendBtn.pressed = { [weak self] in self?.submitComposer() }
        composer.addSubview(sendBtn); composerSendButton=sendBtn

        let cancelComposerBtn = MenuControl("Cancel", frame: NSRect(x: 492, y: 10, width: MenuControl.intrinsicWidth("Cancel"), height: 24), radius: 6)
        cancelComposerBtn.identifier = NSUserInterfaceItemIdentifier("composer_cancel")
        cancelComposerBtn.pressed = { [weak self] in self?.closeComposer() }
        composer.addSubview(cancelComposerBtn)

        let composerError = textLabel("", NSRect(x: 16, y: 44, width: width - 32, height: 15), size: 10.5, color: CitoPalette.dangerText)
        composerError.identifier = NSUserInterfaceItemIdentifier("composer_error")
        composerError.maximumNumberOfLines = 0
        composerError.lineBreakMode = .byWordWrapping
        composer.addSubview(composerError)
        composerErrorLabel = composerError
        directoryComposerBar = composer
        root.addSubview(composer)

        // Footer Shortcut Bar
        let footerBar = NSView(frame: NSRect(x: 0, y: 0, width: width, height: 28))
        footerBar.identifier = NSUserInterfaceItemIdentifier("directory_footer")
        footerBar.autoresizingMask = [.width]
        let separator = roundedView(NSRect(x: 0, y: 27, width: width, height: 1), radius: 0, color: .labelColor.withAppearanceAlpha(0.08))
        separator.autoresizingMask = [.width]
        footerBar.addSubview(separator)
        let shortcuts = textLabel("", NSRect(x: 16, y: 6, width: 0, height: 16), size: 11, color: CitoPalette.secondaryText)
        shortcuts.identifier = NSUserInterfaceItemIdentifier("directory_shortcuts")
        directoryShortcutsLabel = shortcuts
        footerBar.addSubview(shortcuts)
        let summary = textLabel("", NSRect(x: 0, y: 6, width: 0, height: 16), size: 11, color: CitoPalette.secondaryText)
        summary.alignment = .right
        summary.identifier = NSUserInterfaceItemIdentifier("directory_summary")
        footerBar.addSubview(summary)
        directorySummaryLabel = summary
        updateDirectoryShortcuts()
        root.addSubview(footerBar)

        window.contentView = root
        if let style = testScrollerStyleOverride, scroll.scrollerStyle != style {
            scroll.scrollerStyle = style
            scroll.tile()
        }
        if !headless { window.restorePlacement(named: "CitoDirectoryWindow") }
        window.layoutWindowButtons()
        directoryPanel = window
        updateDirectoryFacetStyles()
    }

    func updateDirectoryShortcuts() {
        let canReply = activityFilteredItems.indices.contains(directorySelectedIndex) &&
            activityFilteredItems[directorySelectedIndex].replyTarget != nil
        let hasSearch = !directoryQuery.isEmpty
        let escape = hasSearch ? "⎋ Clear Search" : "⎋ Close"
        if activityClearConfirm { directoryShortcutsLabel?.stringValue = "⎋ Cancel Clear" }
        else if directoryComposerBar?.isHidden == false {
            directoryShortcutsLabel?.stringValue = composerReplySignalId == nil ? "↵ Send    ⎋ Close Draft" : "↵ Send    ⎋ Cancel Reply"
        } else if directoryMode == "activity" {
            directoryShortcutsLabel?.stringValue = canReply ? "↵ Reply    \(escape)" : escape
        } else {
            switch selectedDirectoryResult {
            case .peer(let peer):
                let copy = directorySessionMode == .quickSelect ? "↵ Copy & Return   " : ""
                let message = messageAction(for: peer) == nil ? "" : "⇧↵ Message   "
                directoryShortcutsLabel?.stringValue = "\(copy)\(message)\(escape)"
            case .candidate(let candidate) where canListenToDirectoryCandidate(candidate):
                directoryShortcutsLabel?.stringValue = "⇧↵ Listen & Message   \(escape)"
            default:
                directoryShortcutsLabel?.stringValue = escape
            }
        }
        layoutDirectoryFooter()
    }

    private func layoutDirectoryFooter() {
        guard let shortcuts = directoryShortcutsLabel, let summary = directorySummaryLabel,
              let footer = shortcuts.superview else { return }
        shortcuts.frame.size.width = min(272, ceil(shortcuts.requiredSingleLineWidth) + 4)
        layoutBar(in: footer, insetLeft: 16, insetRight: 16, y: 6, height: 16, leading: [shortcuts], flexible: summary)
    }

    private static let directoryFacetGeometry = PillTrackGeometry(pillHeight: 22, pillRadius: 11)
    private static let directoryHubPillMaximumWidth: CGFloat = 106

    private func directoryPill(_ title: String, id: String, font: NSFont, geometry: PillTrackGeometry,
                               paddingX: CGFloat = 11, action: @escaping () -> Void) -> MenuControl {
        let width = MenuControl.intrinsicWidth(title, font: font, paddingX: paddingX)
        let pill = MenuControl(title, frame: NSRect(x: 0, y: 0, width: width, height: geometry.pillHeight), radius: geometry.pillRadius, paddingX: paddingX)
        pill.identifier = NSUserInterfaceItemIdentifier(id)
        pill.label.font = font
        pill.layoutContents()
        pill.pressed = action
        return pill
    }

    private func directoryFacetPill(_ title: String, id: String, action: @escaping () -> Void) -> MenuControl {
        let pill = directoryPill(title, id: id, font: .systemFont(ofSize: 11, weight: .medium),
                                 geometry: Self.directoryFacetGeometry, paddingX: 8, action: action)
        pill.toolTip = title
        directoryFacetControls[id] = pill
        return pill
    }

    func updateDirectoryModePills() {
        guard directoryVisible || renderingForInspection else { directoryDirty = true; return }
        updateDirectoryShortcuts()
        guard let search = directorySearchField, let bar = search.superview else { return }
        let placeholder = directorySearchPlaceholder
        if search.placeholderAttributedString != placeholder { search.placeholderAttributedString = placeholder }
        let actTitle = unreadCount > 0 ? "Activity · \(unreadCount)" : "Activity"
        let previous = bar.subviews.compactMap { $0 as? SegmentedPillStrip }.first
        if let previous, let dir = directoryModeDirPill, let act = directoryModeActPill, act.label.stringValue == actTitle {
            previous.select(directoryMode == "activity" ? act : dir)
            return
        }
        let handoff = previous?.capture()
        previous?.removeFromSuperview()
        let geometry = PillTrackGeometry(pillHeight: 24, pillRadius: 7)
        let font = NSFont.systemFont(ofSize: 11.5, weight: .semibold)
        let dir = directoryPill("Directory", id: "dir_mode:directory", font: font, geometry: geometry) { [weak self] in
            self?.switchDirectoryMode("directory")
        }
        let act = directoryPill(actTitle, id: "dir_mode:activity", font: font, geometry: geometry) { [weak self] in
            self?.switchDirectoryMode("activity")
        }
        directoryModeDirPill = dir
        directoryModeActPill = act
        let track = SegmentedPillStrip.mount(in: bar, frame: NSRect(x: 78, y: 9, width: bar.bounds.width - 92, height: 28),
                                             id: "directory_mode_track", geometry: geometry, pills: [dir, act],
                                             selected: directoryMode == "activity" ? act : dir, handoff: handoff)
        layoutBar(in: bar, insetLeft: 78, insetRight: 14, y: 9, height: 28, spacing: 4, leading: [track], flexible: search)
    }

    private func prepareDirectoryMode(_ mode: String) {
        guard directoryMode != mode else { return }
        if mountedDirectoryMode == directoryMode { saveDirectoryViewport() }
        directoryWarnings.removeAll()
        directoryWarningKinds.removeAll()
        directoryMode = mode
        endDirectoryVisit()
        directoryDirty = true
    }

    func switchDirectoryMode(_ mode: String) {
        prepareDirectoryMode(mode)
        refreshDirectoryViews()
        queryDirectory()
    }

    @discardableResult
    func openComposer(target: String, hub: String = "", replySignalId: String? = nil, displayTarget: String? = nil) -> Bool {
        guard !draftEditFenceActive else { return false }
        let targetHub = hub.isEmpty ? (directoryHub.isEmpty ? resolvedDefaultHub(requireEnabled: true) ?? effectiveTargetHub : directoryHub) : hub
        let sameDraft = directoryComposerBar?.isHidden == false &&
            (targetHub, target, replySignalId) == (composerTargetHub, composerTarget, composerReplySignalId)
        if directoryComposerBar?.isHidden == false, !sameDraft, pendingComposer != nil || !composerDraftText.isEmpty {
            setComposerStatus("Send or press Esc to discard your current draft first.")
            directoryPanel?.makeFirstResponder(composerInputField)
            return false
        }
        activityClearConfirmation = nil; updateDirectoryFacetStyles()
        ensureDirectoryPanel()
        setComposerStatus("")
        composerTarget = target
        composerTargetHub = targetHub
        composerReplySignalId = replySignalId
        if !sameDraft {
            composerDraftIdempotencyKey = UUID().uuidString
            (directoryComposerBar as? DirectoryComposerView)?.authority = composerHub
        }
        composerDisplayTarget = (displayTarget?.isEmpty == false ? displayTarget : nil) ?? target
        updateComposerTargetPresentation()
        directoryComposerBar?.isHidden = false
        refreshComposerAvailability()
        updateDirectoryShortcuts()
        updateDirectoryWarnings()
        directoryScrollView?.layoutSubtreeIfNeeded()
        if let table = directoryTableView, let row = selectedDirectoryTableRow, row < table.numberOfRows { table.scrollRowToVisible(row) }
        if !headless, let window = directoryPanel, let field = composerInputField {
            window.makeFirstResponder(field)
        }
        return true
    }

    func updateComposerTargetPresentation() {
        guard !composerTarget.isEmpty else { return }
        let showHub = enabledDirectoryHubs.count > 1 && !composerTargetHub.isEmpty
        let shownTarget = showHub && !composerDisplayTarget.hasPrefix("\(composerTargetHub):")
            ? "\(composerTargetHub): \(composerDisplayTarget)" : composerDisplayTarget
        let displayTargetText="To: \(shownTarget)"
        let targetWidth = min(220, MenuControl.intrinsicWidth(displayTargetText, font:.systemFont(ofSize:11,weight:.medium), minWidth:120))
        composerTargetPill?.frame.size.width=targetWidth
        composerTargetLabel?.stringValue = displayTargetText
        composerTargetLabel?.frame.size.width = targetWidth-12
        composerTargetLabel?.lineBreakMode = .byTruncatingMiddle
        composerTargetLabel?.toolTip = shownTarget
        layoutComposer()
        composerTargetPill?.setAccessibilityLabel(shownTarget)
        composerTargetPill?.toolTip = shownTarget
    }

    private var composerHub: Hub? { hubs.first { $0.name == composerTargetHub && $0.enabled } }

    private func refreshComposerAvailability() {
        guard let bar = directoryComposerBar as? DirectoryComposerView, !bar.isHidden else { return }
        let hub = composerHub
        let error: String?
        if hub == nil {
            error = "This draft’s Hub is no longer available. Your draft is preserved."
        } else if bar.authority?.sharesChannelAuthority(with: hub) != true {
            error = "The Hub or signed-in account changed. Your draft is preserved."
        } else if hub?.readiness.requiresAuthentication == true {
            error = "Restore access to this Hub to send. Your draft is preserved."
        } else if hub?.readiness != .connected {
            error = "Reconnect to this Hub to send. Your draft is preserved."
        } else { error = nil }
        if let pendingComposer, error != nil, composerDraftIdempotencyKey == pendingComposer.composerDraftIdempotencyKey {
            // Settlement may acknowledge the old submission but cannot clear this draft.
            composerDraftIdempotencyKey = UUID().uuidString
        }
        bar.availabilityError = error
        layoutComposer()
    }

    func closeComposer() {
        // Keep the entire pending-send snapshot until its result, even after Cancel.
        composerDraftIdempotencyKey = UUID().uuidString
        composerTarget = ""
        composerDisplayTarget = ""
        composerTargetHub = ""
        composerReplySignalId = nil
        composerInputField?.stringValue = ""
        directoryComposerBar?.isHidden = true
        if let bar = directoryComposerBar as? DirectoryComposerView {
            bar.authority = nil; bar.availabilityError = nil
        }
        setComposerStatus("")
        updateDirectoryShortcuts()
        updateDirectoryWarnings()
        directoryPanel?.makeFirstResponder(directorySearchField)
    }

    func submitComposer() {
        guard !draftEditFenceActive, pendingComposer == nil, !composerTarget.isEmpty else { return }
        refreshComposerAvailability()
        guard (directoryComposerBar as? DirectoryComposerView)?.availabilityError == nil else {
            updateDirectoryWarnings()
            return
        }
        let draft = composerDraftText
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else {
            setComposerStatus("Enter a message to send.")
            return
        }
        // Match the daemon's Unicode code-point limit, including combining scalars.
        guard text.unicodeScalars.count <= 65_536 else {
            setComposerStatus("Message exceeds maximum length")
            return
        }
        let requestId = UUID().uuidString
        var action: [String: Any] = [
            "op": "send_signal",
            "to": composerTarget,
            "message": text,
            "request_id": requestId,
            "idempotency_key": composerDraftIdempotencyKey
        ]
        if !composerTargetHub.isEmpty {
            action["hub"] = composerTargetHub
        }
        if let replyId = composerReplySignalId, !replyId.isEmpty {
            action["in_reply_to"] = composerTargetHub.isEmpty ? replyId : "\(composerTargetHub):\(replyId)"
        }
        guard let data = try? JSONSerialization.data(withJSONObject: action, options: [.sortedKeys]), data.count <= 1_048_576 else {
            setComposerStatus("Message is too large to send")
            return
        }
        let owner = bannerOwner(surface: .directory, op: "send_signal", hub: composerTargetHub,
                                requestID: requestId, inlineTarget: .directoryAction)
        pendingComposer = PendingComposerSend(composerDraftIdempotencyKey: composerDraftIdempotencyKey,
            text: draft, owner: owner, target: composerTarget, hub: composerTargetHub, replySignalId: composerReplySignalId)
        setComposerStatus("")
        emit(action)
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
            if directoryVisible { queryDirectory() }
        }
        if let lastDirectoryFacetSignature, signature.elementsEqual(lastDirectoryFacetSignature, by: ==) {
            updateDirectoryFacetStyles()
            return
        }
        lastDirectoryFacetSignature = signature
        let previous = facetBar.subviews.first { $0.identifier?.rawValue == "directory_harness_scroll" } as? SegmentedPillStrip
        let handoff = previous?.capture()
        previous?.removeFromSuperview()
        for key in directoryFacetControls.keys where key.hasPrefix("dir_harness:") {
            directoryFacetControls.removeValue(forKey: key)
        }

        let choices: [(DirectoryHarnessSelection, String)] = [(.all, "All"), (.human, "People")]
            + signature.map { (.plugin($0.id), $0.display_name) }
        let pills = choices.map { selection, title in
            directoryFacetPill(title, id: selection.controlID) { [weak self] in
                guard let self else { return }
                self.directoryHarnessFilter = selection
                self.updateDirectoryFacetStyles()
                self.updateDirectoryEmptyState()
                self.queryDirectory()
            }
        }
        let compact = facetBar.bounds.width < Self.directoryWidth
        let x = compact ? 16 : separator.frame.maxX + 6
        let selected = directoryFacetControls[directoryHarnessFilter.controlID]
        let hubAllowance = !compact && enabledDirectoryHubs.count > 1 ? Self.directoryHubPillMaximumWidth + 6 : 0
        _ = SegmentedPillStrip.mount(in: facetBar, frame: NSRect(x: x, y: 0, width: max(0, facetBar.bounds.width - 16 - x - hubAllowance), height: Self.facetRowHeight),
                                 id: "directory_harness_scroll", geometry: Self.directoryFacetGeometry, pills: pills, selected: selected, handoff: handoff)
        updateDirectoryFacetStyles()
    }

    private var matchesActivityProjection: Bool {
        serverActivityHub == directoryHub && serverActivityFilter == activityFilter && serverActivityQuery == directoryQuery
    }

    private var matchesCurrentProjection: Bool {
        if directoryMode == "activity" { return matchesActivityProjection }
        return matchesDirectoryProjection
    }

    private var canReadAllActivity: Bool {
        pendingBulkActivityRequest == nil && directoryMode == "activity" && matchesActivityProjection && activityUnreadCount > 0
    }

    private var activityClearCount: Int {
        pendingBulkActivityRequest == nil && directoryMode == "activity" && matchesActivityProjection && activitySnapshot != nil ? max(0, activityTotal ?? 0) : 0
    }

    func updateDirectoryFacetStyles() {
        guard directoryVisible || renderingForInspection else { directoryDirty = true; return }
        let count = activityClearCount
        updateDirectoryShortcuts()
        directoryFacetControls["activity_mark_all_read"]?.isEnabled = canReadAllActivity
        directoryFacetControls["activity_clear"]?.isEnabled = count > 0
        let isActivity = directoryMode == "activity"
        guard let bar = directoryFacetBar else { return }
        let compact = bar.bounds.width < Self.directoryWidth
        // A compact panel gives harnesses their own row without narrowing the pills.
        let scopeOffset: CGFloat = compact && !isActivity ? Self.facetRowHeight : 0
        let barHeight = Self.facetRowHeight + scopeOffset
        if compact, bar.frame.height != barHeight, let search = directorySearchField?.superview {
            bar.frame = NSRect(x: bar.frame.minX, y: search.frame.minY - barHeight,
                               width: bar.frame.width, height: barHeight)
        }
        bar.subviews.first { $0.identifier?.rawValue == "directory_facet_separator" }?.isHidden = isActivity || compact
        for (trackID, selectionID, hidden) in [
            ("directory_scope_track", "dir_scope:\(directoryScopeFilter)", isActivity),
            ("directory_harness_scroll", directoryHarnessFilter.controlID, isActivity),
            ("activity_filter_track", "act_filter:\(activityFilter)", !isActivity || activityClearConfirm)
        ] {
            let strip = bar.subviews.first { $0.identifier?.rawValue == trackID } as? SegmentedPillStrip
            strip?.isHidden = hidden
            if compact && trackID == "directory_scope_track" {
                strip?.frame.origin.y = (Self.facetRowHeight - Self.directoryFacetGeometry.trackHeight) / 2 + scopeOffset
            }
            if let selected = directoryFacetControls[selectionID] { strip?.select(selected) }
        }
        if let hub = directoryFacetControls["dir_hub_filter"], let markRead = directoryFacetControls["activity_mark_all_read"], let clear = directoryFacetControls["activity_clear"] {
            let hubs = enabledDirectoryHubs
            hub.isHidden = hubs.count <= 1 || activityClearConfirm
            let title = directoryHub.isEmpty ? "All Hubs" : directoryHub
            let shown = "\(title) ⌄"
            if !hub.isHidden, (hub.label.stringValue != shown || hub.menu?.items.compactMap { $0.representedObject as? String } != [""] + hubs) {
                hub.label.stringValue = shown
                hub.toolTip = "Hub: \(title)"
                hub.setAccessibilityLabel("Hub: \(title)")
                let menu = NSMenu()
                for name in [""] + hubs {
                    let item = DirectoryHubMenuItem(title: name.isEmpty ? "All Hubs" : name, action: #selector(DirectoryHubMenuItem.choose), keyEquivalent: "")
                    item.target = item
                    item.representedObject = name
                    item.state = name == directoryHub ? .on : .off
                    item.selected = { [weak self] in self?.setDirectoryHub(name) }
                    menu.addItem(item)
                }
                hub.menu = menu
            }
            markRead.isHidden = !isActivity || activityClearConfirm
            clear.isHidden = markRead.isHidden
            layoutBar(in: bar, insetRight: 16, y: 5 + scopeOffset, height: 22, spacing: 4, trailing: [hub, markRead, clear])
        }
        if isActivity, let table = directoryTableView {
            let visible = table.rows(in: table.visibleRect)
            if visible.location != NSNotFound {
                for row in visible.location..<NSMaxRange(visible) {
                    (table.view(atColumn: 0, row: row, makeIfNecessary: false) as? DirectoryPeerCellView)?.deleteControl.isEnabled = canDeleteActivity
                }
            }
        }
        let mounted = bar.subviews.filter { $0.identifier?.rawValue.hasPrefix("activity_clear_confirm") == true }
        if !(isActivity && activityClearConfirm) { mounted.forEach { $0.removeFromSuperview() } }
        if isActivity, let confirmation = activityClearConfirmation, mounted.isEmpty {
            let count = confirmation.count
            let scope = directoryQuery.isEmpty ? (activityFilter == "me" ? "For Me" : activityFilter == "all" ? "All Activity" : "Unread") : "matching"
            let description = "Clear \(count) \(scope) \(count == 1 ? "message" : "messages")?"
            let label=textLabel(description,NSRect(x:16,y:7,width:300,height:18),size:11,weight:.medium)
            label.identifier=NSUserInterfaceItemIdentifier("activity_clear_confirm_label"); label.lineBreakMode = .byTruncatingTail; label.toolTip=description
            let cancel=MenuControl("Cancel",frame:NSRect(x:0,y:5,width:MenuControl.intrinsicWidth("Cancel"),height:22))
            cancel.identifier=NSUserInterfaceItemIdentifier("activity_clear_confirm_cancel")
            cancel.pressed = { [weak self] in self?.activityClearConfirmation = nil; self?.updateDirectoryFacetStyles() }
            let confirm=MenuControl("Clear",frame:NSRect(x:0,y:5,width:MenuControl.intrinsicWidth("Clear"),height:22))
            confirm.identifier=NSUserInterfaceItemIdentifier("activity_clear_confirm_commit"); confirm.style = .destructive
            confirm.toolTip="Clear only messages matching the current filter and search"
            confirm.pressed = { [weak self] in
                guard let self, let confirmation = self.activityClearConfirmation else { return }
                self.activityClearConfirmation = nil
                self.emit(["op":"clear_activity_history","bulk":true,"hub":self.directoryHub,"filter":self.activityFilter,"query":self.directoryQuery,"activity_snapshot":confirmation.snapshot])
                self.queryDirectory()
                self.updateDirectoryFacetStyles()
            }
            for view in [label,cancel,confirm] { bar.addSubview(view) }
            layoutBar(in:bar,insetLeft:16,insetRight:16,y:5,height:22,flexible:label,trailing:[cancel,confirm])
        }
    }

    func updateDirectoryEmptyState() {
        guard let root=directoryPanel?.contentView else{return}
        root.subviews.filter{$0.identifier?.rawValue=="directory_empty_state"}.forEach{$0.removeFromSuperview()}
        let empty = directoryMode == "directory"
            ? directoryFilteredPeers.isEmpty && localCandidates.isEmpty : activityFilteredItems.isEmpty
        directoryScrollView?.isHidden = empty
        let box=NSView(frame:NSRect(x:root.bounds.midX - 260,y:110,width:520,height:140))
        box.identifier=NSUserInterfaceItemIdentifier("directory_empty_state")
        box.isHidden = !empty
        root.addSubview(box)
        guard empty else { return }
        let names = enabledDirectoryHubs
        let selected = directoryHub.isEmpty && names.count == 1 ? names[0] : directoryHub
        let unavailable = directoryMode == "directory" ? hubs.first {
            $0.name == selected && $0.readiness.recovery != nil
        } : nil
        if !matchesCurrentProjection && unavailable == nil {
            if currentDirectoryQueryNotice == nil {
                let loading = textLabel(directoryMode == "activity" ? "Loading Activity…" : "Loading Directory…",
                                        NSRect(x: 20, y: 96, width: 480, height: 22), size: 15, weight: .semibold)
                loading.identifier = NSUserInterfaceItemIdentifier("directory_loading")
                loading.alignment = .center
                box.addSubview(loading)
            }
            return
        }
        let title:String, subtitle:String, id:String, label:String
        let action:()->Void
        if let hub = unavailable, let recovery = hub.readiness.recovery {
            let readiness = hub.readiness
            let hubAction = recovery.hubAction
            title = readiness.availabilityLabel
            switch recovery {
            case .signIn: subtitle = "Sign in to search this Hub."
            case .switchAccount: subtitle = "Switch to an account with access to search this Hub."
            case .editHub: subtitle = readiness.detail
            case .hubSettings: subtitle = "Check the Hub connection to search for sessions and people."
            }
            id = hubAction != nil ? "dir_empty_sign_in" : "dir_empty_hub_settings"
            label = recovery.title
            action = { [weak self] in self?.recoverDirectoryHub(hub.name, using: recovery) }
        } else if directoryMode == "directory", directoryHub.isEmpty, directoryScopeFilter == "all", directoryHarnessFilter == .all,
                  directoryQuery.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, !names.isEmpty,
                  hubs.filter(\.enabled).allSatisfy({ $0.readiness == .connected }) {
            title = "No sessions or people yet"
            subtitle = "Set up an agent app, then open a session to find it here."
            id = "directory_open_apps"; label = "Set Up Agent Apps…"
            action = { [weak self] in self?.closeDirectoryPanel(); self?.openSettingsPanel(tab: "apps") }
        } else if directoryMode=="directory" {
            title = "No matching sessions or people"; subtitle = "No sessions or people match your current search or filters."
            id = "directory_reset_filters"; label = "Reset Filters"
            action = { [weak self] in
                guard let self else { return }
                self.directoryQuery = ""; self.directoryScopeFilter = "all"; self.directoryHarnessFilter = .all
                self.directorySearchField?.stringValue = ""
                if self.directoryHub.isEmpty {
                    self.updateDirectoryFacetStyles()
                    self.updateDirectoryEmptyState()
                    self.queryDirectory()
                } else { self.setDirectoryHub("") }
            }
        } else if !directoryQuery.trimmingCharacters(in:.whitespacesAndNewlines).isEmpty {
            title="No matching messages"; subtitle="No messages match your search."
            id="act_reset_search"; label="Reset Search"
            action = { [weak self] in
                self?.directorySearchField?.stringValue = ""
                self?.updateDirectoryQuery("")
            }
        } else if activityFilter=="me" && activityHasAny {
            title="No messages addressed to you"; subtitle="Messages to your agent sessions are in All Activity."
            id="act_empty_show_all"; label="Show All Activity"
            action={ [weak self] in self?.activityFilter="all"; self?.updateDirectoryFacetStyles(); self?.updateDirectoryEmptyState(); self?.queryDirectory() }
        } else if activityFilter=="unread" {
            title="All caught up"; subtitle="You have no unread messages."
            id="act_empty_show_all"; label="Show All Activity"
            action={ [weak self] in self?.activityFilter="all"; self?.updateDirectoryFacetStyles(); self?.updateDirectoryEmptyState(); self?.queryDirectory() }
        } else {
            title="No recent message activity"; subtitle="Messages sent between your sessions and channels will appear here."
            id="act_empty_open_channels"; label="Configure Human Channels…"
            action={ [weak self] in self?.closeDirectoryPanel(); self?.openSettingsPanel(tab: "channels") }
        }
        let heading = textLabel(title,NSRect(x:20,y:96,width:480,height:22),size:15,weight:.semibold,
                                color: unavailable?.readiness.color ?? .labelColor)
        let detail = textLabel(subtitle,NSRect(x:20,y:64,width:480,height:20),size:12,color:CitoPalette.secondaryText)
        detail.identifier = NSUserInterfaceItemIdentifier("directory_empty_detail")
        heading.identifier = NSUserInterfaceItemIdentifier("directory_empty_heading")
        heading.alignment = .center; detail.alignment = .center
        box.addSubview(heading); box.addSubview(detail)
        let button=MenuControl(label,frame:NSRect(x:166,y:18,width:188,height:26),radius:6)
        button.identifier=NSUserInterfaceItemIdentifier(id); button.pressed=action
        if let hub = unavailable, id == "dir_empty_sign_in" {
            button.reservedTitles = [(label, nil), ("Signing In…", nil)]
            if hubSignInPending(hub.name) { button.setPending("Signing In…") }
        }
        box.addSubview(button)
    }
    private func recoverDirectoryHub(_ hub: String, using recovery: HubReadiness.Recovery) {
        if let action = recovery.hubAction {
            emit(["op": "hub_action", "hub": hub, "action": action], from: .directory)
        } else {
            closeDirectoryPanel()
            openHubSettings(hub: hub, edit: recovery == .editHub)
        }
    }

    private func saveDirectoryViewport() {
        guard let table = directoryTableView, let offset = directoryScrollView?.contentView.bounds.origin else { return }
        let row = table.rows(in: table.visibleRect).location
        directoryViewports[directoryMode] = DirectoryViewport(selectedIndex: directorySelectedIndex, offset: offset,
            anchorRow: row, deltaY: row == NSNotFound ? 0 : offset.y - table.rect(ofRow: row).minY)
    }

    private func directoryViewportForRender() -> DirectoryViewport {
        if mountedDirectoryMode == directoryMode { saveDirectoryViewport() }
        return directoryViewports[directoryMode] ?? DirectoryViewport()
    }

    private func updateTableRows<Row: Equatable, ID: Hashable>(from previous: [Row]?, to rows: [Row], id: (Row) -> ID,
        selectedRow: Int?, revealSelection: Bool, offset: NSPoint?, anchorIndex: Int?, deltaY: CGFloat) {
        guard let table = directoryTableView else { return }
        directoryReloadCount += 1
        // AppKit can choose a temporary selection while rows are being replaced.
        restoringDirectorySelection = true
        defer { restoringDirectorySelection = false }
        if let previous, previous.count == table.numberOfRows {
            let oldIDs = previous.map(id), newIDs = rows.map(id)
            if Set(oldIDs).count == oldIDs.count, Set(newIDs).count == newIDs.count {
                let changes = newIDs.difference(from: oldIDs)
                let removed = IndexSet(changes.removals.map { change in
                    if case .remove(let index, _, _) = change { return index }; preconditionFailure()
                })
                let inserted = IndexSet(changes.insertions.map { change in
                    if case .insert(let index, _, _) = change { return index }; preconditionFailure()
                })
                if !changes.isEmpty {
                    table.beginUpdates()
                    table.removeRows(at: removed, withAnimation: [])
                    table.insertRows(at: inserted, withAnimation: [])
                    table.endUpdates()
                }
                let oldByID = Dictionary(uniqueKeysWithValues: previous.map { (id($0), $0) })
                let changed = IndexSet(rows.indices.filter { !inserted.contains($0) && oldByID[newIDs[$0]] != rows[$0] })
                if !changed.isEmpty {
                    table.reloadData(forRowIndexes: changed, columnIndexes: IndexSet(integer: 0))
                    table.noteHeightOfRows(withIndexesChanged: changed)
                }
            } else { table.reloadData() }
        } else { table.reloadData() }
        if let selectedRow {
            table.selectRowIndexes(IndexSet(integer: selectedRow), byExtendingSelection: false)
            if revealSelection { table.scrollRowToVisible(selectedRow) }
        }
        table.layoutSubtreeIfNeeded()
        if !revealSelection, let scroll = directoryScrollView {
            let point = offset ?? .zero
            let y = anchorIndex.map { table.rect(ofRow:$0).minY + deltaY } ?? point.y
            var bounds = scroll.contentView.bounds
            bounds.origin = NSPoint(x: point.x, y: y)
            scroll.contentView.scroll(to: scroll.contentView.constrainBoundsRect(bounds).origin)
            scroll.reflectScrolledClipView(scroll.contentView)
        }
        mountedDirectoryMode = directoryMode
    }

    private func renderActivityRows() {
        guard directoryVisible || renderingForInspection, directoryPanel != nil else { directoryDirty = true; return }
        let previous = directoryDirty ? nil : activityFilteredItems
        let viewport = directoryViewportForRender()
        let top = viewport.anchorRow
        let anchor = activityFilteredItems.indices.contains(top) ? activityFilteredItems[top] : nil
        let selected = activityFilteredItems.indices.contains(directorySelectedIndex) ? activityFilteredItems[directorySelectedIndex] : nil
        activityFilteredItems = serverActivityHub == directoryHub ? activityAllItems : []
        directorySelectedIndex = selected.flatMap { previous in
            activityFilteredItems.firstIndex { $0.hub == previous.hub && $0.signal_id == previous.signal_id }
        } ?? (activityFilteredItems.isEmpty ? 0 : min(max(0, directorySelectedIndex), activityFilteredItems.count - 1))
        let current = activityFilteredItems.indices.contains(directorySelectedIndex) ? activityFilteredItems[directorySelectedIndex] : nil
        let selectionChanged = selected?.hub != current?.hub || selected?.signal_id != current?.signal_id
        directoryDirty = false
        updateDirectoryEmptyState()
        let shown = activityFilteredItems.count
        let count = serverActivityHub == directoryHub ? max(shown, activityTotal ?? shown) : 0
        let unread = serverActivityHub == directoryHub ? activityUnreadCount : 0
        directorySummaryLabel?.stringValue = "\(count) message\(count == 1 ? "" : "s") · \(unread) unread"
        updateTableRows(from: previous, to: activityFilteredItems, id: { $0.activityIdentity },
            selectedRow: selectedDirectoryTableRow, revealSelection: mountedDirectoryMode == directoryMode && selectionChanged, offset: viewport.offset,
            anchorIndex: anchor.flatMap { previous in activityFilteredItems.firstIndex { $0.hub == previous.hub && $0.signal_id == previous.signal_id } }, deltaY: viewport.deltaY)
        updateDirectoryFacetStyles()
    }

    func refreshDirectoryViews(resetDirectoryViewport: Bool = false) {
        refreshComposerAvailability()
        updateDirectoryModePills()
        rebuildDirectoryFacetBar()
        updateDirectoryWarnings()
        if directoryMode == "activity" { renderActivityRows() }
        else { renderDirectoryRows(resetViewport: resetDirectoryViewport) }
    }

    func openDirectoryPanel(mode: String = "directory", session: DirectorySessionMode = .standard) {
        directorySessionMode = session
        if session == .standard { previousFrontmostApp = nil }
        ensureDirectoryPanel()
        if !directoryVisible || directoryMode != mode {
            prepareDirectoryMode(mode)
            activityClearConfirmation = nil
            directoryVisible = true
            refreshDirectoryViews()
            updateDirectoryFacetStyles()
        }
        updateDirectoryShortcuts()
        queryDirectory(op:"open_directory")
        if !headless, let window = directoryPanel {
            presentPanel(window) { [weak self] in
                guard let self else { return nil }
                if self.directoryComposerBar?.isHidden == false, let field = self.composerInputField { return field }
                return self.directorySearchField
            }
        }
    }

    func closeDirectoryPanel() {
        MenuControl.clearHoverWhere { $0.window === self.directoryPanel }
        directoryVisible = false
        directorySessionMode = .standard
        previousFrontmostApp = nil
        directoryDirty = true
        endDirectoryVisit()
        directoryPanel?.orderOut(nil)
        restoreAccessoryPolicyIfNoWindows()
        emit(["op": "close_directory"])
    }

    private func renderDirectoryRows(resetViewport: Bool) {
        guard directoryVisible || renderingForInspection, directoryPanel != nil else { directoryDirty = true; return }
        let previous = directoryRows
        let selected = selectedDirectoryResult
        let viewport = resetViewport ? DirectoryViewport() : directoryViewportForRender()
        let top = viewport.anchorRow
        let anchor = previous.indices.contains(top) ? previous[top].id : nil
        directoryFilteredPeers = serverDirectoryHub == directoryHub ? directoryAllPeers : []
        var rows: [DirectoryRow] = []
        if !directoryFilteredPeers.isEmpty || !localCandidates.isEmpty {
            let networkSection = directoryFilteredPeers.isEmpty ? "network-empty" : "network"
            rows.append(.sectionHeader(id: networkSection, title: "In Network"))
            rows += directoryFilteredPeers.map(DirectoryRow.peer)
            if !localCandidates.isEmpty {
                if showDirectoryRowHub {
                    let groups = Dictionary(grouping: localCandidates, by: \.hub)
                    for hub in groups.keys.sorted() {
                        rows.append(.sectionHeader(id: "local:\(hub)", title: "Available on This Mac · \(hub)"))
                        rows += (groups[hub] ?? []).map(DirectoryRow.candidate)
                    }
                } else {
                    rows.append(.sectionHeader(id: "local:", title: "Available on This Mac"))
                    rows += localCandidates.map(DirectoryRow.candidate)
                }
            }
        }
        // A network-only append leaves all existing row indices and heights
        // intact. Preserve mounted hover there; moving rows can leave AppKit
        // with overlapping frames in a scrolled, sectioned table.
        let appendedPeers = rows.count > previous.count && previous.first?.id == .section("network") &&
            rows.prefix(previous.count).elementsEqual(previous) { $0.id == $1.id } && rows.dropFirst().allSatisfy {
                if case .peer = $0 { return true }
                return false
            }
        let canDiff = !directoryDirty && mountedDirectoryMode == directoryMode &&
            (appendedPeers || previous.elementsEqual(rows) { $0.id == $1.id })
        directoryRows = rows
        if resetViewport {
            directorySelectedIndex = rows.firstIndex { !$0.isSection } ?? 0
        } else if let selected, let index = rows.firstIndex(where: { $0.id == selected.id }) {
            directorySelectedIndex = index
        } else if case .candidate(let candidate) = selected, let promoted = rows.firstIndex(where: { $0.promotes(candidate) }) {
            directorySelectedIndex = promoted
        } else {
            let position = min(directorySelectedIndex, rows.count)
            directorySelectedIndex = rows[position...].firstIndex { !$0.isSection }
                ?? rows[..<position].lastIndex { !$0.isSection } ?? 0
        }
        let selectionChanged = selected?.id != selectedDirectoryResult?.id
        directoryDirty = false
        updateDirectoryEmptyState()
        let matched = serverDirectoryHub == directoryHub ? directoryMatchedCount : 0
        let online = serverDirectoryHub == directoryHub ? scopedDirectoryOnlineCount : 0
        let local = localCandidates.isEmpty ? "" : " · \(localCandidates.count) on this Mac"
        directorySummaryLabel?.stringValue = "\(directoryFilteredPeers.count) shown · \(matched) matched · \(online) online\(local)"
        // An invalidated mount has no viewport. Keep the surviving selection,
        // but restore the top instead of scrolling past the section header.
        updateTableRows(from: canDiff ? previous : nil, to: rows, id: \.id, selectedRow: selectedDirectoryTableRow,
            revealSelection: !resetViewport && mountedDirectoryMode == directoryMode && selectionChanged, offset: viewport.offset,
            anchorIndex: anchor.flatMap { id in rows.firstIndex { $0.id == id } }, deltaY: viewport.deltaY)
        updateDirectoryShortcuts()
    }

    private var canDeleteActivity: Bool {
        !activityClearConfirm && matchesActivityProjection && activitySnapshot != nil
    }

    func deleteActivity(_ item: ActivityItem) {
        guard canDeleteActivity, let snapshot = activitySnapshot else { return }
        emit(["op":"clear_activity_history","hub":item.hub,"signal_id":item.signal_id,"activity_snapshot":snapshot])
    }

    func handleDirectorySearchReturn(shift: Bool) {
        let activity = directoryMode == "activity"
        let item = activity && activityFilteredItems.indices.contains(directorySelectedIndex) ? activityFilteredItems[directorySelectedIndex] : nil
        let selected = selectedDirectoryResult
        let editor = directorySearchField?.currentEditor() as? NSTextView
        let action = resolveDirectoryReturnAction(directorySessionMode, shift ? .shift : .plain,
            hasMarkedText: editor?.hasMarkedText() == true || (directoryPanel?.firstResponder as? NSTextInputClient)?.hasMarkedText() == true,
            querySynchronized: directoryQuerySynchronized && (editor?.string ?? directorySearchField?.stringValue ?? directoryQuery) == directoryQuery,
            hasSelection: activity ? item?.replyTarget != nil : selected != nil,
            composerOpen: directoryComposerBar?.isHidden == false, activity: activity)
        switch action {
        case .noop: break
        case .reply: if let item { replyToActivity(item) }
        case .expandComposer:
            switch selected {
            case .peer(let peer): messageAction(for: peer)?()
            case .candidate(let candidate) where canListenToDirectoryCandidate(candidate):
                if directoryActionNotice?.owner?.op == Self.copyCandidateNotice { clearDirectoryActionError() }
                listenToCandidate(candidate, compose: true)
            default: break
            }
        case .copySelectionAndRestoreFocus:
            if case .candidate = selected {
                let owner = bannerOwner(surface: .directory, op: Self.copyCandidateNotice, inlineTarget: .directoryAction)
                directoryActionNotice = .init("Listen to this session before copying its address.", owner: owner, advisory: true)
                updateDirectoryWarnings()
                return
            }
            guard case .peer(let peer) = selected, copyPeer(peer, control: nil) else { return }
            let previous = previousFrontmostApp
            closeDirectoryPanel()
            if let previous, !previous.isTerminated { previous.activate(options: []) }
        }
    }

    func handleDirectoryKey(_ key: String) {
        let key = key.lowercased()
        guard allowPanelKey(key, in: directoryPanel), !handleTextEditShortcut(key, in: directoryPanel) else { return }
        if (key == "up" || key == "down"), let editor = composerInputField?.currentEditor(),
           directoryPanel?.firstResponder === editor { return }
        let searchFocused = directorySearchField.map { field in
            directoryPanel?.firstResponder === field || (field.currentEditor() != nil && directoryPanel?.firstResponder === field.currentEditor())
        } ?? false
        if (key == "return" || key == "shift-return"), searchFocused {
            handleDirectorySearchReturn(shift: key == "shift-return")
            return
        }
        switch key {
        case "up", "down":
            guard let table = directoryTableView, let selected = selectedDirectoryTableRow else { return }
            let step = key == "up" ? -1 : 1
            for row in stride(from: selected + step, to: step < 0 ? -1 : table.numberOfRows, by: step)
                where self.tableView(table, shouldSelectRow: row) {
                table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
                table.scrollRowToVisible(row)
                table.layoutSubtreeIfNeeded()
                break
            }
        case "return":
            if let focused = directoryPanel?.firstResponder as? NSControl,
               (focused is MenuControl || focused is NSButton), !focused.isHiddenOrHasHiddenAncestor,
               !focused.visibleRect.isEmpty {
                if focused.isEnabled { focused.performClick(nil) }
                return
            }
            if directoryComposerBar?.isHidden == false, let input = composerInputField,
               let responder = directoryPanel?.firstResponder, responder === input || responder === input.currentEditor() {
                submitComposer()
                return
            }
            handleDirectorySearchReturn(shift: false)
        case "shift-return": handleDirectorySearchReturn(shift: true)
        case "command-comma": openSettingsPanel()
        case "command-f", "command-k":
            if key == "command-k" {
                directorySessionMode = .standard
                previousFrontmostApp = nil
                updateDirectoryShortcuts()
            }
            (directorySearchField as? DirectorySearchField)?.focusForSearch()
        case "command-1": switchDirectoryMode("directory")
        case "command-2": switchDirectoryMode("activity")
        case "delete", "backspace":
            guard directoryMode == "activity", !activityClearConfirm, let window = directoryPanel, window.isKeyWindow,
                  let table = directoryTableView, window.firstResponder === table,
                  activityFilteredItems.indices.contains(directorySelectedIndex) else { return }
            deleteActivity(activityFilteredItems[directorySelectedIndex])
        case "command-w": if headless && directoryVisible { directoryPanel?.performClose(nil) }
        case "escape":
            if activityClearConfirm { activityClearConfirmation = nil; updateDirectoryFacetStyles(); return }
            if !(directoryComposerBar?.isHidden ?? true) {
                if !draftEditFenceActive { closeComposer() }
                return
            }
            if let field = directorySearchField, !field.stringValue.isEmpty || !directoryQuery.isEmpty {
                field.stringValue = ""
                updateDirectoryQuery("")
                return
            }
            closeDirectoryPanel()
        default:
            break
        }
    }

    @discardableResult
    func copyPeer(_ peer: RemotePeer, control: MenuControl?) -> Bool {
        let address = peer.directoryCopyAddress
        guard !address.isEmpty, copyText(address, control: control, key: peer.copyFeedbackKey) else { return false }
        recordDirectoryReference(scopedID: peer.scoped_id)
        return true
    }

    func copyActivity(_ item: ActivityItem, control: MenuControl) {
        if item.message_truncated != true {
            directoryActionOwner = nil
            clearDirectoryActionError()
            copyText(item.message, control: control, key: item.copyFeedbackKey)
            return
        }
        let request = UUID().uuidString
        pendingMessageCopy = PendingMessageCopy(requestId:request,hub:item.hub,signalId:item.signal_id)
        emit(["op":"copy_activity_message","request_id":request,"hub":item.hub,"signal_id":item.signal_id])
    }
    private func directoryRow(at index: Int) -> DirectoryRow? {
        guard directoryRows.indices.contains(index) else { return nil }
        return directoryRows[index]
    }

    func tableView(_ tableView: NSTableView, shouldSelectRow row: Int) -> Bool {
        directoryMode == "activity" || directoryRow(at: row)?.isSection == false
    }

    func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat {
        if directoryMode == "directory" { return directoryRow(at: row)?.isSection == true ? 24 : 52 }
        guard row == directorySelectedIndex, activityFilteredItems.indices.contains(row) else { return 60 }
        let text = activityFilteredItems[row].message
        let width = tableView.tableColumns.first?.width ?? tableView.bounds.width
        return DirectoryPeerCellView.selectedActivityHeight(text, rowWidth: width)
    }
    func numberOfRows(in tableView: NSTableView) -> Int {
        return directoryMode == "activity" ? activityFilteredItems.count : directoryRows.count
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        let width = tableColumn?.width ?? tableView.tableColumns.first?.width ?? tableView.bounds.width
        let result = directoryMode == "directory" ? directoryRow(at: row) : nil
        switch result {
        case .sectionHeader(let id, let title):
            return directorySectionCell(id: id, title: title, width: width)
        case .candidate(let candidate):
            return DirectoryCandidateCellView(candidate, visual: resolveHarnessVisual(candidate.harness, harnesses: harnessMap), width: width,
                blockedRoute: blockedDirectoryRoute(for: candidate),
                onRecover: { [weak self] recovery in
                    guard let self, self.directoryVisible, self.localCandidates.contains(candidate),
                          let blocked = self.blockedDirectoryRoute(for: candidate),
                          (blocked.recovery ?? .hubSettings) == recovery else { return }
                    self.recoverDirectoryHub(candidate.hub, using: recovery)
                },
                onListen: { [weak self] in self?.listenFromDirectoryRow(candidate) },
                onCopy: { [weak self] command, control in self?.copyText(command, control: control) })
        default: break
        }
        let id = NSUserInterfaceItemIdentifier("DirectoryPeerCell")
        let cell = (tableView.makeView(withIdentifier: id, owner: self) as? DirectoryPeerCellView)
            ?? DirectoryPeerCellView(frame: NSRect(x: 0, y: 0, width: tableColumn?.width ?? tableView.bounds.width, height: 52))
        if directoryMode == "activity" {
            guard activityFilteredItems.indices.contains(row) else { return nil }
            let item = activityFilteredItems[row]
            cell.configureActivity(with: item, panelWidth: directoryScrollView?.bounds.width ?? tableView.bounds.width,
                harnesses: harnessMap, showHub: showDirectoryRowHub, canDelete: canDeleteActivity,
                onCopy: { [weak self] control in self?.copyActivity(item, control: control) },
                onDelete: { [weak self] in self?.deleteActivity(item) }) { [weak self] in
                guard let self = self else { return }
                self.replyToActivity(item)
            }
            return cell
        }
        guard case .peer(let peer) = result else { return nil }
        cell.configure(with: peer, harnesses: harnessMap, showHub: showDirectoryRowHub, onCopy: { [weak self] control in
            self?.copyPeer(peer, control: control)
        }, onMessage: messageAction(for: peer))
        return cell
    }

    private func directorySectionCell(id: String, title: String, width: CGFloat) -> NSView {
        let cell = NSTableCellView(frame: NSRect(x: 0, y: 0, width: width, height: 24))
        cell.identifier = NSUserInterfaceItemIdentifier("directory_section")
        let hasNotice = id == "network-empty"
        let font = NSFont.systemFont(ofSize: 11, weight: .semibold)
        let titleWidth = hasNotice ? ceil(measureTextWidth(title, font: font)) + 4 : max(0, width - 32)
        let label = textLabel(title, NSRect(x: 16, y: 3, width: titleWidth, height: 18), size: 11, weight: .semibold,
                              color: CitoPalette.secondaryText)
        label.identifier = NSUserInterfaceItemIdentifier("dir_section:\(hasNotice ? "network" : id)")
        label.toolTip = title
        cell.addSubview(label)
        if hasNotice {
            let start = label.frame.maxX + 12
            let notice = textLabel("No network matches", NSRect(x: start, y: 3, width: max(0, width - start - 16), height: 18),
                                   size: 11, color: CitoPalette.secondaryText)
            notice.identifier = NSUserInterfaceItemIdentifier("dir_section:no_network_matches")
            notice.autoresizingMask = [.width]
            cell.addSubview(notice)
        } else {
            label.autoresizingMask = [.width]
        }
        return cell
    }

    private func listenFromDirectoryRow(_ candidate: DirectoryCandidate) {
        guard directoryQuerySynchronized, canListenToDirectoryCandidate(candidate), let table = directoryTableView,
              let row = directoryRows.firstIndex(of: .candidate(candidate)) else { return }
        table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        if directoryActionNotice?.owner?.op == Self.copyCandidateNotice { clearDirectoryActionError() }
        listenToCandidate(candidate, compose: false)
    }

    private func messageAction(for peer: RemotePeer) -> (() -> Void)? {
        guard peer.harness != "human" || peer.is_self_principal != true else { return nil }
        return { [weak self] in
            self?.openComposer(target: peer.scoped_id, hub: peer.hub ?? "", displayTarget: peer.display_address)
        }
    }

    func tableViewSelectionDidChange(_ notification: Notification) {
        guard !restoringDirectorySelection,
              let table = notification.object as? NSTableView, table === directoryTableView else { return }
        let row = table.selectedRow
        guard row >= 0, row != directorySelectedIndex, self.tableView(table, shouldSelectRow: row) else { return }
        let previous = directorySelectedIndex
        directorySelectedIndex = row
        if directoryActionNotice?.owner?.op == Self.copyCandidateNotice { clearDirectoryActionError() }
        if directoryMode == "activity" {
            let indexes = IndexSet([previous, row].filter { activityFilteredItems.indices.contains($0) })
            // Finish the reflow before scrolling to the new selection.
            NSAnimationContext.runAnimationGroup { context in
                context.duration = 0
                table.noteHeightOfRows(withIndexesChanged: indexes)
            }
        }
        updateDirectoryShortcuts()
        table.layoutSubtreeIfNeeded()
    }

    func tableViewColumnDidResize(_ notification: Notification) {
        guard let table = notification.object as? NSTableView, table === directoryTableView,
              directoryMode == "activity", activityFilteredItems.indices.contains(directorySelectedIndex),
              directorySelectedIndex < table.numberOfRows else { return }
        table.noteHeightOfRows(withIndexesChanged: IndexSet(integer: directorySelectedIndex))
    }

    func replyToActivity(_ item: ActivityItem) {
        guard let target = item.replyTarget,
              openComposer(target: target, hub: item.hub, replySignalId: item.signal_id, displayTarget: item.from_display_address) else { return }
        if item.unread && item.target_harness == "human" { emit(["op":"ack_signals","hub":item.hub,"signal_id":item.signal_id]) }
    }
}
