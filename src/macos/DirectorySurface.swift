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
    var searchShortcut: (() -> Void)?

    func focusForSearch() {
        if window?.makeFirstResponder(self) == true { selectText(nil) }
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection([.command, .shift, .control, .option])
        // Fall back to the ANSI F position on input sources without a Latin F.
        if flags == [.command], event.charactersIgnoringModifiers?.lowercased() == "f" ||
            panelShortcutCharacter(event) == "k" || (panelShortcutCharacter(event) == nil && event.keyCode == 3) {
            searchShortcut?()
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}

private final class DirectoryComposerField: NSTextField, NSTextFieldDelegate {
    var onChange: ((Notification) -> Void)?
    var onLayout: (() -> Void)?
    var onSubmit: (() -> Void)?
    var onCancel: (() -> Void)?
    private var returnMonitor: Any?

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if let returnMonitor { NSEvent.removeMonitor(returnMonitor); self.returnMonitor = nil }
        guard window != nil else { return }
        returnMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self, let window = self.window, (event.window ?? NSApp.keyWindow) === window,
                  [36, 76].contains(event.keyCode), let editor = self.currentEditor() as? NSTextView,
                  window.firstResponder === editor, !editor.hasMarkedText() else { return event }
            self.handleReturn(in: editor, modifiers: event.modifierFlags, repeats: event.isARepeat)
            return nil
        }
    }

    deinit { if let returnMonitor { NSEvent.removeMonitor(returnMonitor) } }

    override var stringValue: String { didSet { scheduleLayout() } }

    private func scheduleLayout() {
        // Let AppKit finish editing before resizing its mounted field editor.
        DispatchQueue.main.async { [weak self] in self?.onLayout?() }
    }

    func controlTextDidChange(_ notification: Notification) { onChange?(notification); scheduleLayout() }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        guard !textView.hasMarkedText() else { return false }
        if selector == #selector(NSResponder.cancelOperation(_:)) { onCancel?(); return true }
        guard selector == #selector(NSResponder.insertNewline(_:)) ||
              selector == #selector(NSResponder.insertNewlineIgnoringFieldEditor(_:)) ||
              selector == #selector(NSResponder.insertLineBreak(_:)) else { return false }
        let modifiers: NSEvent.ModifierFlags = selector == #selector(NSResponder.insertNewline(_:)) ? [] : .shift
        handleReturn(in: textView, modifiers: modifiers, repeats: false)
        return true
    }

    private func handleReturn(in editor: NSTextView, modifiers: NSEvent.ModifierFlags, repeats: Bool) {
        let flags = modifiers.intersection([.command, .control, .shift, .option])
        guard !flags.contains(.command), !flags.contains(.control) else { return }
        if flags.isEmpty {
            if !repeats { onSubmit?() }
        } else {
            let range = editor.selectedRange()
            guard editor.isEditable, editor.shouldChangeText(in: range, replacementString: "\n") else { return }
            editor.replaceCharacters(in: range, with: "\n")
            editor.setSelectedRange(NSRange(location: range.location + 1, length: 0))
            editor.didChangeText()
            onLayout?()
        }
    }
}

private final class DirectoryTableView: NSTableView {

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let modifiers = event.modifierFlags.intersection([.command, .shift, .control, .option])
        if window?.firstResponder === self, modifiers == [.shift],
           event.charactersIgnoringModifiers?.unicodeScalars.first?.value == UInt32(NSF10FunctionKey),
           selectedRow >= 0, let cell = view(atColumn: 0, row: selectedRow, makeIfNecessary: true) as? DirectoryNetworkPeerCellView,
           !cell.moreControl.isHidden {
            cell.moreControl.performClick(nil)
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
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
        if activeDirectoryMode == .activity {
            return activityFilteredItems.indices.contains(directorySelectedIndex) ? directorySelectedIndex : nil
        }
        return directoryRow(at: directorySelectedIndex)?.isSection == false ? directorySelectedIndex : nil
    }

    private var selectedDirectoryResult: DirectoryRow? {
        guard activeDirectoryMode == .directory, let row = selectedDirectoryTableRow else { return nil }
        return directoryRow(at: row)
    }

    func endDirectoryVisit() {
        directoryVisitGeneration += 1
        resetDirectoryActionContext()
    }

    func resetDirectoryActionContext() {
        activityClearConfirmation = nil
        pendingMessageCopy = nil
        activityBody = nil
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
        guard let owner = directoryQueryOwner, owner.scope == .directory(activeDirectoryMode, hub: directoryHub, visit: directoryVisitGeneration),
              request == owner.requestID || (request == nil && activeDirectoryMode == .directory),
              let message, !message.isEmpty else { return false }
        directoryQuerySynchronized = false
        updateActionBanner(message, owner: owner)
        return true
    }

    func invalidateDirectoryAuthority(_ hub: String) {
        if pendingComposer?.replyAck?.authority.name == hub { pendingComposer?.replyAck = nil }
        // Fence the open draft even if live Hub metadata has not caught up to Settings.
        if composerState.draft?.hub == hub {
            composerState.draft?.authority = nil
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
        let warnings = activeDirectoryMode == .directory && serverDirectoryHub == directoryHub ? directoryWarnings : []
        guard let actionLabel = warning.subviews.first(where: { $0.identifier?.rawValue == "directory_action_notice" }) as? NSTextField else { return }
        let kinds = Set(warnings.map(directoryWarningKind))
        let coverage: String?
        if queryNotice != nil {
            coverage = activeDirectoryMode == .activity ? "Cannot refresh Activity. Retry to update the results." :
                "Cannot refresh Directory. Showing the last available results."
        } else if kinds == [.auth] {
            coverage = "Some Hubs require authentication. Results may be incomplete."
        } else if kinds == [.unavailable] {
            coverage = "Some Hubs are unavailable. Results may be incomplete."
        } else if kinds.contains(.auth) {
            coverage = "Some Hubs are unavailable or require authentication. Results may be incomplete."
        } else {
            coverage = warnings.isEmpty ? nil : "Some Hubs could not be searched. Results may be incomplete."
        }
        retry.isHidden = queryNotice == nil
        let action = directoryActionNotice
        let top = directoryFacetBar?.frame.minY ?? 362
        let bottom = composerState.draft == nil ? 28 : directoryComposerBar?.frame.maxY ?? 72
        var height: CGFloat = 0
        for (field, text, tooltip, color, controls) in [
            (actionLabel, coverage == nil ? nil : action?.message, action?.message,
             action?.advisory == true ? CitoPalette.warningText : CitoPalette.dangerText, [] as [NSView]),
            (label, coverage ?? action?.message, coverage != nil ? queryNotice?.message ?? warnings.joined(separator: "\n") : action?.message,
             (queryNotice != nil || (coverage == nil && action?.advisory == false)) ? CitoPalette.dangerText : CitoPalette.warningText, [retry])
        ] {
            field.isHidden = text == nil
            guard let text else { continue }
            field.stringValue = text
            field.toolTip = tooltip
            field.textColor = color
            let available = max(0, top - bottom - height - 8)
            layoutBar(in: warning, insetLeft: 16, insetRight: 16, y: height, height: available, flexible: field, trailing: controls)
            let row = max(controls.contains(where: { !$0.isHidden }) ? 22 : 20, field.frame.height) + 8
            let shift = (row - available) / 2
            field.frame.origin.y += shift
            for control in controls where !control.isHidden { control.frame.origin.y += shift }
            height += row
        }
        warning.isHidden = height == 0
        warning.frame.origin.y = top - height
        warning.frame.size.height = height
        scroll.frame = NSRect(x: 0, y: bottom, width: warning.frame.width, height: max(0, warning.frame.minY - bottom))
        if directoryScrollView?.isHidden == true || !matchesCurrentProjection { updateDirectoryEmptyState() }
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
        emit(["op":op,"request_id":directoryRequestId,"hub":directoryHub,"query":directoryQuery,"scope":activeDirectoryScope.rawValue,"harness":directoryHarnessFilter.wireHarness,"harness_mode":directoryHarnessFilter.wireMode,"mode":activeDirectoryMode.rawValue,"filter":activeActivityFilter.rawValue])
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
        let draft = composerState.draft
        bar.isHidden = draft == nil
        guard let draft else { return }
        cancel.isEnabled = !draftEditFenceActive
        cancel.label.stringValue=draft.replySignalId == nil ? "Close" : "Cancel"
        cancel.frame.size.width=MenuControl.intrinsicWidth(cancel.label.stringValue)
        cancel.toolTip=composerReplySignalId == nil ? "Close draft (Esc)" : "Cancel reply (Esc)"
        let availabilityError = composerAvailabilityError
        let message = availabilityError ?? composerState.draft?.error ?? ""
        let width = bar.bounds.width - 32
        let detailHeight = message.isEmpty ? 0 : max(15, measureWrappedHeight(message, width: width,
            font: composerErrorLabel?.font ?? .systemFont(ofSize: 10.5)))
        let y: CGFloat = detailHeight == 0 ? 10 : 13 + detailHeight
        layoutBar(in: bar, insetLeft: 16, insetRight: 12, y: y, height: 24, spacing: 6,
                  leading: [target], flexible: input, trailing: [send, cancel])
        let font = input.font ?? .systemFont(ofSize: 12)
        let lineHeight = NSLayoutManager().defaultLineHeight(for: font)
        let text = composerDraftText
        let explicitLines = 1 + text.lazy.filter(\.isNewline).prefix(3).count
        let wrappedHeight = explicitLines == 4 ? 0 : measureWrappedHeight(text, width: max(1, input.bounds.width - 12), font: font)
        let textHeight = max(ceil(CGFloat(explicitLines) * lineHeight), wrappedHeight)
        let inputHeight = min(ceil(4 * lineHeight) + 9, max(24, textHeight + 9))
        input.frame.origin.y = y
        input.frame.size.height = inputHeight
        let source = draft.replySignalId.flatMap { id in activityAllItems.first { $0.hub == draft.hub && $0.signal_id == id } }
        let context = source.map { "↳ \($0.message.singleLineActivityText)" }
            ?? (draft.replySignalId == nil ? "" : "↳ Reply to \(draft.displayTarget)")
        let reply = bar.subviews.first { $0.identifier?.rawValue == "composer_reply_context" } as? NSTextField
        reply?.stringValue = context
        reply?.toolTip = context
        reply?.isHidden = context.isEmpty
        reply?.frame = NSRect(x: 16, y: y + inputHeight + 4, width: width, height: 16)
        bar.frame.size.height = y + inputHeight + 10 + (context.isEmpty ? 0 : 20)
        bar.subviews.first { $0.identifier?.rawValue == "composer_divider" }?.frame.origin.y = bar.bounds.height - 1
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
        composerState.draft?.error = message
        layoutComposer()
        updateDirectoryWarnings()
    }

    func showComposerDirectoryNotice(_ message: String, owner: DiagnosticOwner, advisory: Bool = false) {
        updateActionBanner(message, owner: owner, advisory: advisory)
    }

    func showComposerFailure(_ error: String?, owner: DiagnosticOwner) {
        if composerState.draft != nil {
            setComposerStatus(error ?? "Send failed. Your draft is preserved.")
        } else {
            showComposerDirectoryNotice(error ?? "Send failed.", owner: owner)
        }
    }

    // MARK: - Surface 2: Network Directory & Activity Window

    private static let directoryWidth: CGFloat = 736
    private static let facetRowHeight: CGFloat = 32

    private var directorySearchPlaceholder: NSAttributedString {
        let title = activeDirectoryMode == .activity ? "Search messages, people, or sessions…" : "Search by user, repo, title, host, or #id…"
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
        searchField.searchShortcut = { [weak self] in self?.focusDirectorySearch() }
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
        let scopePills = [(DirectoryScopeFilter.all, "All Nodes"), (.mine, "Mine")].map { value, title in
            directoryFacetPill(title, id: "dir_scope:\(value.rawValue)") { [weak self] in
                guard let self else { return }
                self.activeDirectoryScope = value
                self.updateDirectoryFacetStyles()
                self.updateDirectoryEmptyState()
                self.queryDirectory()
            }
        }
        let scopeTrack = SegmentedPillStrip.mount(in: facetBar, frame: facetFrame, id: "directory_scope_track",
                                                  geometry: geometry, pills: scopePills,
                                                  selected: directoryFacetControls["dir_scope:\(activeDirectoryScope.rawValue)"])
        let facetSeparator = roundedView(NSRect(x: scopeTrack.frame.maxX + 6, y: 9, width: 1, height: 14), radius: 0, color: .separatorColor)
        facetSeparator.identifier = NSUserInterfaceItemIdentifier("directory_facet_separator")
        facetBar.addSubview(facetSeparator)

        let actPills = [(ActivityFilter.me, "For Me"), (.unread, "Unread"), (.all, "All Activity")].map { value, title in
            directoryFacetPill(title, id: "act_filter:\(value.rawValue)") { [weak self] in
                guard let self else { return }
                self.activeActivityFilter = value
                self.updateDirectoryFacetStyles()
                self.updateDirectoryEmptyState()
                self.queryDirectory()
            }
        }
        let activityTrack = SegmentedPillStrip.mount(in: facetBar, frame: facetFrame, id: "activity_filter_track",
                                                     geometry: geometry, pills: actPills,
                                                     selected: directoryFacetControls["act_filter:\(activeActivityFilter.rawValue)"])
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
            self.emit(["op":"ack_signals","ack_all":true,"hub":self.directoryHub,"filter":self.activeActivityFilter.rawValue,"query":self.directoryQuery])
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
        scroll.autohidesScrollers = true
        let table = DirectoryTableView(frame: NSRect(origin: .zero, size: scroll.contentSize))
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
        let actionLabel = textLabel("", .zero, size: 11, color: CitoPalette.dangerText)
        actionLabel.identifier = NSUserInterfaceItemIdentifier("directory_action_notice")
        actionLabel.maximumNumberOfLines = 0
        actionLabel.lineBreakMode = .byWordWrapping
        actionLabel.isHidden = true
        warning.addSubview(actionLabel)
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

        // Bottom composer bar
        let composer = SurfaceView(frame: NSRect(x: 0, y: 28, width: width, height: 44), radius: 0,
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

        let inputField = DirectoryComposerField(frame: NSRect(x: 138, y: 10, width: 274, height: 24))
        inputField.identifier = NSUserInterfaceItemIdentifier("composer_input")
        inputField.setAccessibilityLabel("Message")
        inputField.placeholderString = "Write a message…"
        inputField.isEditable = !draftEditFenceActive
        inputField.isSelectable = true
        inputField.isBezeled = true
        inputField.bezelStyle = .roundedBezel
        inputField.font = .systemFont(ofSize: 12)
        inputField.cell?.usesSingleLineMode = false
        inputField.cell?.wraps = true
        inputField.lineBreakMode = .byWordWrapping
        inputField.delegate = inputField
        inputField.onChange = { [weak self] in self?.controlTextDidChange($0) }
        inputField.onLayout = { [weak self] in self?.layoutComposer(); self?.updateDirectoryWarnings() }
        inputField.onSubmit = { [weak self] in self?.submitComposer() }
        inputField.onCancel = { [weak self] in self?.handleDirectoryKey("escape") }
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
        let replyContext = textLabel("", .zero, size: 10.5, color: CitoPalette.secondaryText)
        replyContext.identifier = NSUserInterfaceItemIdentifier("composer_reply_context")
        replyContext.lineBreakMode = .byTruncatingTail
        composer.addSubview(replyContext)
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
        else if composerState.draft != nil {
            directoryShortcutsLabel?.stringValue = composerReplySignalId == nil ? "↵ Send    ⎋ Close Draft" : "↵ Send    ⎋ Cancel Reply"
        } else if activeDirectoryMode == .activity {
            directoryShortcutsLabel?.stringValue = canReply ? "↵ Reply    \(escape)" : escape
        } else {
            switch selectedDirectoryResult {
            case .peer(let peer):
                let copy = previousFrontmostApp == nil ? "↵ Copy   " : "↵ Copy & Return   "
                let message = messageAction(for: peer) == nil ? "" : "⇧↵ Message   "
                directoryShortcutsLabel?.stringValue = "\(copy)\(message)\(escape)"
            case .candidate(let candidate) where canListenToDirectoryCandidate(candidate):
                directoryShortcutsLabel?.stringValue = "↵ Listen   ⇧↵ Listen & Message   \(escape)"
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
            previous.select(activeDirectoryMode == .activity ? act : dir)
            return
        }
        let handoff = previous?.capture()
        previous?.removeFromSuperview()
        let geometry = PillTrackGeometry(pillHeight: 24, pillRadius: 7)
        let font = NSFont.systemFont(ofSize: 11.5, weight: .semibold)
        let dir = directoryPill("Directory", id: "dir_mode:directory", font: font, geometry: geometry) { [weak self] in
            self?.switchDirectoryMode(.directory)
        }
        let act = directoryPill(actTitle, id: "dir_mode:activity", font: font, geometry: geometry) { [weak self] in
            self?.switchDirectoryMode(.activity)
        }
        directoryModeDirPill = dir
        directoryModeActPill = act
        let track = SegmentedPillStrip.mount(in: bar, frame: NSRect(x: 78, y: 9, width: bar.bounds.width - 92, height: 28),
                                             id: "directory_mode_track", geometry: geometry, pills: [dir, act],
                                             selected: activeDirectoryMode == .activity ? act : dir, handoff: handoff)
        layoutBar(in: bar, insetLeft: 78, insetRight: 14, y: 9, height: 28, spacing: 4, leading: [track], flexible: search)
    }

    private func prepareDirectoryMode(_ mode: DirectoryMode) {
        guard activeDirectoryMode != mode else { return }
        if mountedDirectoryMode == activeDirectoryMode { saveDirectoryViewport() }
        directoryWarnings.removeAll()
        directoryWarningKinds.removeAll()
        activeDirectoryMode = mode
        endDirectoryVisit()
        directoryDirty = true
    }

    func switchDirectoryMode(_ mode: DirectoryMode) {
        prepareDirectoryMode(mode)
        refreshDirectoryViews()
        queryDirectory()
    }

    @discardableResult
    func openComposer(target: String, hub: String = "", replySignalId: String? = nil, displayTarget: String? = nil, acknowledgeReply: Bool = false) -> Bool {
        guard !draftEditFenceActive else { return false }
        let targetHub = hub.isEmpty ? (directoryHub.isEmpty ? resolvedDefaultHub(requireEnabled: true) ?? effectiveTargetHub : directoryHub) : hub
        let sameDraft = composerState.draft.map { (targetHub, target, replySignalId) == ($0.hub, $0.target, $0.replySignalId) } == true
        if composerState.draft != nil, !sameDraft, pendingComposer != nil || !composerDraftText.isEmpty {
            setComposerStatus("Send or press Esc to discard your current draft first.")
            directoryPanel?.makeFirstResponder(composerInputField)
            return false
        }
        activityClearConfirmation = nil; updateDirectoryFacetStyles()
        ensureDirectoryPanel()
        let display = (displayTarget?.isEmpty == false ? displayTarget : nil) ?? target
        if sameDraft {
            composerState.draft?.displayTarget = display
            composerState.draft?.error = ""
        } else {
            composerState = .open(.init(target: target, hub: targetHub, replySignalId: replySignalId,
                                        displayTarget: display, acknowledgeReply: acknowledgeReply,
                                        authority: hubs.first { $0.name == targetHub && $0.enabled }))
        }
        updateComposerTargetPresentation()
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
        guard let draft = composerState.draft else { return }
        let showHub = enabledDirectoryHubs.count > 1 && !draft.hub.isEmpty
        let shownTarget = showHub && !draft.displayTarget.hasPrefix("\(draft.hub):")
            ? "\(draft.hub): \(draft.displayTarget)" : draft.displayTarget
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

    private var composerAvailabilityError: String? {
        guard let draft = composerState.draft else { return nil }
        guard let hub = hubs.first(where: { $0.name == draft.hub && $0.enabled }) else {
            return "This draft’s Hub is no longer available. Your draft is preserved."
        }
        guard draft.authority?.sharesChannelAuthority(with: hub) == true else {
            return "The Hub or signed-in account changed. Your draft is preserved."
        }
        if hub.readiness.requiresAuthentication { return "Restore access to this Hub to send. Your draft is preserved." }
        if hub.readiness != .connected { return "Reconnect to this Hub to send. Your draft is preserved." }
        return nil
    }

    private func refreshComposerAvailability() {
        guard composerState.draft != nil else { return }
        if let pendingComposer, composerAvailabilityError != nil,
           composerState.draft?.idempotencyKey == pendingComposer.composerDraftIdempotencyKey {
            // Settlement may acknowledge the old submission but cannot clear this draft.
            composerState.draft?.idempotencyKey = UUID().uuidString
        }
        layoutComposer()
    }

    func closeComposer() {
        // Keep the entire pending-send snapshot until its result, even after Cancel.
        composerState = .closed
        composerInputField?.stringValue = ""
        layoutComposer()
        updateDirectoryShortcuts()
        updateDirectoryWarnings()
        directoryPanel?.makeFirstResponder(directorySearchField)
    }

    func submitComposer() {
        guard !activityClearConfirm, !draftEditFenceActive, pendingComposer == nil else { return }
        refreshComposerAvailability()
        guard let submission = composerState.draft, let authority = submission.authority, composerAvailabilityError == nil else {
            updateDirectoryWarnings()
            return
        }
        let draft = composerDraftText
        let text = draft.trimmedWhitespace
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
            "to": submission.target,
            "message": text,
            "request_id": requestId,
            "idempotency_key": submission.idempotencyKey
        ]
        if !submission.hub.isEmpty { action["hub"] = submission.hub }
        if let replyId = submission.replySignalId, !replyId.isEmpty {
            action["in_reply_to"] = submission.hub.isEmpty ? replyId : "\(submission.hub):\(replyId)"
        }
        guard let data = try? JSONSerialization.data(withJSONObject: action, options: [.sortedKeys]), data.count <= 1_048_576 else {
            setComposerStatus("Message is too large to send")
            return
        }
        let owner = bannerOwner(surface: .directory, op: "send_signal", hub: submission.hub,
                                requestID: requestId, inlineTarget: .directoryAction)
        pendingComposer = PendingComposerSend(composerDraftIdempotencyKey: submission.idempotencyKey,
            text: draft, owner: owner, replyAck: submission.acknowledgeReply ? submission.replySignalId.map {
                .init(authority: authority, signalID: $0)
            } : nil)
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
        let x = separator.frame.maxX + 6
        let selected = directoryFacetControls[directoryHarnessFilter.controlID]
        let hubAllowance = enabledDirectoryHubs.count > 1 ? Self.directoryHubPillMaximumWidth + 6 : 0
        _ = SegmentedPillStrip.mount(in: facetBar, frame: NSRect(x: x, y: 0, width: max(0, facetBar.bounds.width - 16 - x - hubAllowance), height: Self.facetRowHeight),
                                 id: "directory_harness_scroll", geometry: Self.directoryFacetGeometry, pills: pills, selected: selected, handoff: handoff)
        updateDirectoryFacetStyles()
    }

    private var matchesActivityProjection: Bool {
        serverActivityHub == directoryHub && serverActivityFilter == activeActivityFilter && serverActivityQuery == directoryQuery
    }

    private var matchesCurrentProjection: Bool {
        if activeDirectoryMode == .activity { return matchesActivityProjection }
        return matchesDirectoryProjection
    }

    private var canReadAllActivity: Bool {
        pendingBulkActivityRequest == nil && activeDirectoryMode == .activity && matchesActivityProjection && activityUnreadCount > 0
    }

    private var activityClearCount: Int {
        pendingBulkActivityRequest == nil && activeDirectoryMode == .activity && matchesActivityProjection && activitySnapshot != nil ? max(0, activityTotal ?? 0) : 0
    }

    func updateDirectoryFacetStyles() {
        guard directoryVisible || renderingForInspection else { directoryDirty = true; return }
        let count = activityClearCount
        updateDirectoryShortcuts()
        directoryFacetControls["activity_mark_all_read"]?.isEnabled = canReadAllActivity
        directoryFacetControls["activity_clear"]?.isEnabled = count > 0
        let isActivity = activeDirectoryMode == .activity
        guard let bar = directoryFacetBar else { return }
        bar.subviews.first { $0.identifier?.rawValue == "directory_facet_separator" }?.isHidden = isActivity
        for (trackID, selectionID, hidden) in [
            ("directory_scope_track", "dir_scope:\(activeDirectoryScope.rawValue)", isActivity),
            ("directory_harness_scroll", directoryHarnessFilter.controlID, isActivity),
            ("activity_filter_track", "act_filter:\(activeActivityFilter.rawValue)", !isActivity || activityClearConfirm)
        ] {
            let strip = bar.subviews.first { $0.identifier?.rawValue == trackID } as? SegmentedPillStrip
            strip?.isHidden = hidden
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
                    let item = ActionMenuItem(title: name.isEmpty ? "All Hubs" : name, action: #selector(ActionMenuItem.choose), keyEquivalent: "")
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
            layoutBar(in: bar, insetRight: 16, y: 5, height: 22, spacing: 4, trailing: [hub, markRead, clear])
        }
        if isActivity, let table = directoryTableView {
            let visible = table.rows(in: table.visibleRect)
            if visible.location != NSNotFound {
                for row in visible.location..<NSMaxRange(visible) {
                    let cell = table.view(atColumn: 0, row: row, makeIfNecessary: false) as? DirectoryActivityCellView
                    cell?.dismissControl.isEnabled = canDeleteActivity
                    cell?.readControl.isEnabled = canMarkActivityRead
                }
            }
        }
        let mounted = bar.subviews.filter { $0.identifier?.rawValue.hasPrefix("activity_clear_confirm") == true }
        if !(isActivity && activityClearConfirm) { mounted.forEach { $0.removeFromSuperview() } }
        if isActivity, let confirmation = activityClearConfirmation, mounted.isEmpty {
            let count = confirmation.count
            let scope = directoryQuery.isEmpty ? (activeActivityFilter == .me ? "For Me" : activeActivityFilter == .all ? "All Activity" : "Unread") : "matching"
            let dismiss = "Clear \(count) \(scope) \(count == 1 ? "message" : "messages")?"
            let description = activityUnreadCount > 0 ? dismiss + " Unread messages for you will also be marked read across devices." : dismiss
            let label=textLabel(description,NSRect(x:16,y:7,width:300,height:18),size:11,weight:.medium)
            label.identifier=NSUserInterfaceItemIdentifier("activity_clear_confirm_label"); label.lineBreakMode = .byTruncatingTail; label.toolTip=description
            let cancel=MenuControl("Cancel",frame:NSRect(x:0,y:5,width:MenuControl.intrinsicWidth("Cancel"),height:22))
            cancel.identifier=NSUserInterfaceItemIdentifier("activity_clear_confirm_cancel")
            cancel.pressed = { [weak self] in self?.handleDirectoryKey("escape") }
            let confirm=MenuControl("Clear",frame:NSRect(x:0,y:5,width:MenuControl.intrinsicWidth("Clear"),height:22))
            confirm.identifier=NSUserInterfaceItemIdentifier("activity_clear_confirm_commit"); confirm.style = .destructive
            confirm.toolTip="Clear only messages matching the current filter and search"
            confirm.pressed = { [weak self] in
                guard let self, let confirmation = self.activityClearConfirmation else { return }
                self.activityClearConfirmation = nil
                self.emit(["op":"clear_activity_history","bulk":true,"hub":self.directoryHub,"filter":self.activeActivityFilter.rawValue,"query":self.directoryQuery,"activity_snapshot":confirmation.snapshot])
                self.queryDirectory()
                self.updateDirectoryFacetStyles()
            }
            for view in [label,cancel,confirm] { bar.addSubview(view) }
            label.maximumNumberOfLines = 2
            label.lineBreakMode = .byWordWrapping
            layoutBar(in:bar,insetLeft:16,insetRight:16,y:0,height:Self.facetRowHeight,flexible:label,trailing:[cancel,confirm])
            directoryPanel?.makeFirstResponder(cancel)
        }
    }

    func updateDirectoryEmptyState() {
        guard let root=directoryPanel?.contentView else{return}
        if activeDirectoryMode == .directory, let table = directoryTableView {
            let visible = table.rows(in: table.visibleRect)
            if visible.location != NSNotFound {
                for row in visible.location..<NSMaxRange(visible) {
                    if let cell = table.view(atColumn: 0, row: row, makeIfNecessary: false) as? DirectoryCandidateCellView {
                        cell.updateRecoveryPending(hubSignInPending(cell.candidateHub))
                    }
                }
            }
        }
        root.subviews.filter{$0.identifier?.rawValue=="directory_empty_state"}.forEach{$0.removeFromSuperview()}
        let empty = activeDirectoryMode == .directory
            ? directoryFilteredPeers.isEmpty && localCandidates.isEmpty : activityFilteredItems.isEmpty
        directoryScrollView?.isHidden = empty
        let box=NSView(frame:NSRect(x:root.bounds.midX - 260,y:110,width:520,height:140))
        box.identifier=NSUserInterfaceItemIdentifier("directory_empty_state")
        box.isHidden = !empty
        root.addSubview(box)
        guard empty else { return }
        let names = enabledDirectoryHubs
        let selected = directoryHub.isEmpty && names.count == 1 ? names[0] : directoryHub
        let unavailable = activeDirectoryMode == .directory ? hubs.first {
            $0.enabled && (selected.isEmpty || $0.name == selected) && $0.readiness.recovery != nil
        } : nil
        let partial = activeDirectoryMode == .directory && directoryHub.isEmpty && names.count > 1 &&
            (unavailable != nil || currentDirectoryQueryNotice != nil || (serverDirectoryHub.isEmpty && !directoryWarnings.isEmpty))
        if !matchesCurrentProjection && unavailable == nil && !partial {
            if currentDirectoryQueryNotice == nil {
                let loading = textLabel(activeDirectoryMode == .activity ? "Loading Activity…" : "Loading Directory…",
                                        NSRect(x: 20, y: 96, width: 480, height: 22), size: 15, weight: .semibold)
                loading.identifier = NSUserInterfaceItemIdentifier("directory_loading")
                loading.alignment = .center
                box.addSubview(loading)
            }
            return
        }
        let title:String, subtitle:String, id:String, label:String
        let action:()->Void
        if partial {
            title = "Directory results may be incomplete"
            subtitle = unavailable.map { "Search could not cover \($0.name)." } ?? "Some Hubs could not be searched."
            id = unavailable?.readiness.recovery?.hubAction != nil ? "dir_empty_sign_in" : unavailable == nil ? "dir_empty_retry" : "dir_empty_hub_settings"
            label = "Retry Search"
            action = { [weak self] in self?.queryDirectory() }
        } else if let hub = unavailable, let recovery = hub.readiness.recovery {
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
        } else if activeDirectoryMode == .directory, directoryHub.isEmpty, activeDirectoryScope == .all, directoryHarnessFilter == .all,
                  directoryQuery.trimmedWhitespace.isEmpty, !names.isEmpty,
                  hubs.filter(\.enabled).allSatisfy({ $0.readiness == .connected }) {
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
            action={ [weak self] in self?.closeDirectoryPanel(); self?.openSettingsPanel(tab: .channels) }
        }
        let heading = textLabel(title,NSRect(x:20,y:96,width:480,height:22),size:15,weight:.semibold,
                                color: unavailable?.readiness.color ?? .labelColor)
        let detail = textLabel(subtitle,NSRect(x:20,y:64,width:480,height:20),size:12,color:CitoPalette.secondaryText)
        detail.identifier = NSUserInterfaceItemIdentifier("directory_empty_detail")
        heading.identifier = NSUserInterfaceItemIdentifier("directory_empty_heading")
        heading.alignment = .center; detail.alignment = .center
        box.addSubview(heading); box.addSubview(detail)
        let frame = NSRect(x: 166, y: 18, width: 188, height: 26)
        let button: MenuControl
        if let hub = unavailable, let recovery = hub.readiness.recovery {
            button = makeHubRecoveryControl(hub: hub.name, recovery: recovery, id: id, frame: frame, from: .directory)
        } else {
            button = MenuControl(label, frame: frame, radius: 6)
            button.identifier = NSUserInterfaceItemIdentifier(id)
            button.pressed = action
        }
        box.addSubview(button)
    }

    private func saveDirectoryViewport() {
        guard let table = directoryTableView, let offset = directoryScrollView?.contentView.bounds.origin else { return }
        let row = table.rows(in: table.visibleRect).location
        directoryViewports[activeDirectoryMode] = DirectoryViewport(selectedIndex: directorySelectedIndex, offset: offset,
            anchorRow: row, deltaY: row == NSNotFound ? 0 : offset.y - table.rect(ofRow: row).minY)
    }

    private func directoryViewportForRender() -> DirectoryViewport {
        if mountedDirectoryMode == activeDirectoryMode { saveDirectoryViewport() }
        return directoryViewports[activeDirectoryMode] ?? DirectoryViewport()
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
        // The coverage banner may have resized the enclosing clip view in this pass.
        directoryScrollView?.layoutSubtreeIfNeeded()
        table.layoutSubtreeIfNeeded()
        if !revealSelection, let scroll = directoryScrollView {
            let point = offset ?? .zero
            let y = anchorIndex.map { table.rect(ofRow:$0).minY + deltaY } ?? point.y
            var bounds = scroll.contentView.bounds
            bounds.origin = NSPoint(x: point.x, y: y)
            scroll.contentView.scroll(to: scroll.contentView.constrainBoundsRect(bounds).origin)
            scroll.reflectScrolledClipView(scroll.contentView)
        }
        // An offscreen panel does not get a display pass to mount its new viewport.
        let visible = table.rows(in: table.visibleRect)
        if visible.length > 0 {
            for row in visible.location..<NSMaxRange(visible) {
                _ = table.view(atColumn: 0, row: row, makeIfNecessary: true)
            }
        }
        mountedDirectoryMode = activeDirectoryMode
    }

    private func renderActivityRows() {
        guard directoryVisible || renderingForInspection, directoryPanel != nil else { directoryDirty = true; return }
        let previous = directoryDirty ? nil : activityFilteredItems
        let viewport = directoryViewportForRender()
        let top = viewport.anchorRow
        let anchor = activityFilteredItems.indices.contains(top) ? activityFilteredItems[top] : nil
        let selected = activityFilteredItems.indices.contains(directorySelectedIndex) ? activityFilteredItems[directorySelectedIndex] : nil
        let items = serverActivityHub == directoryHub ? activityAllItems : []
        directorySelectedIndex = selected.flatMap { previous in
            items.firstIndex { $0.hub == previous.hub && $0.signal_id == previous.signal_id }
        } ?? (items.isEmpty ? 0 : min(max(0, directorySelectedIndex), items.count - 1))
        let current = items.indices.contains(directorySelectedIndex) ? items[directorySelectedIndex] : nil
        let selectionChanged = selected?.activityIdentity != current?.activityIdentity
        let enteringActivity = mountedDirectoryMode != .activity
        if selectionChanged || enteringActivity { activityBody = nil }
        activityFilteredItems = items
        directoryDirty = false
        updateDirectoryEmptyState()
        let shown = activityFilteredItems.count
        let count = serverActivityHub == directoryHub ? max(shown, activityTotal ?? shown) : 0
        let unread = serverActivityHub == directoryHub ? activityUnreadCount : 0
        directorySummaryLabel?.stringValue = "\(count) message\(count == 1 ? "" : "s") · \(unread) unread"
        updateTableRows(from: previous, to: activityFilteredItems, id: { $0.activityIdentity },
            selectedRow: selectedDirectoryTableRow, revealSelection: mountedDirectoryMode == activeDirectoryMode && selectionChanged, offset: viewport.offset,
            anchorIndex: anchor.flatMap { previous in activityFilteredItems.firstIndex { $0.hub == previous.hub && $0.signal_id == previous.signal_id } }, deltaY: viewport.deltaY)
        updateDirectoryFacetStyles()
    }

    func openAvailableDirectory(hub: String) {
        directoryQuery = ""
        directorySearchField?.stringValue = ""
        directoryHarnessFilter = .all
        activeDirectoryScope = .all
        if enabledDirectoryHubs.contains(hub) { directoryHub = hub }
        openDirectoryPanel()
        refreshDirectoryViews(resetDirectoryViewport: true)
    }

    func refreshDirectoryViews(resetDirectoryViewport: Bool = false) {
        refreshComposerAvailability()
        updateDirectoryModePills()
        rebuildDirectoryFacetBar()
        updateDirectoryWarnings()
        if activeDirectoryMode == .activity { renderActivityRows() }
        else { renderDirectoryRows(resetViewport: resetDirectoryViewport) }
    }

    #if CITO_HEADLESS_ORACLE
    func openDirectoryPanel(mode: String, session: DirectorySessionMode) {
        guard let mode = DirectoryMode(rawValue: mode) else { return }
        openDirectoryPanel(mode: mode, session: session)
    }
    #endif

    func focusDirectorySearch() {
        guard !activityClearConfirm, (directoryPanel?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true else { return }
        (directorySearchField as? DirectorySearchField)?.focusForSearch()
    }

    func openDirectoryPanel(mode: DirectoryMode = .directory, session: DirectorySessionMode = .standard) {
        directorySessionMode = session
        if session == .standard { previousFrontmostApp = nil }
        ensureDirectoryPanel()
        if !directoryVisible || activeDirectoryMode != mode {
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
                if self.composerState.draft != nil, let field = self.composerInputField { return field }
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
                if directoryHub.isEmpty && enabledDirectoryHubs.count > 1 {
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
        let canDiff = !directoryDirty && mountedDirectoryMode == activeDirectoryMode &&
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
            revealSelection: !resetViewport && mountedDirectoryMode == activeDirectoryMode && selectionChanged, offset: viewport.offset,
            anchorIndex: anchor.flatMap { id in rows.firstIndex { $0.id == id } }, deltaY: viewport.deltaY)
        updateDirectoryShortcuts()
    }

    private var canDeleteActivity: Bool {
        canMarkActivityRead && activitySnapshot != nil
    }

    func deleteActivity(_ item: ActivityItem) {
        guard canDeleteActivity, let snapshot = activitySnapshot else { return }
        emit(["op":"clear_activity_history","hub":item.hub,"signal_id":item.signal_id,"activity_snapshot":snapshot])
    }

    func handleDirectorySearchReturn(shift: Bool) {
        let editor = directorySearchField?.currentEditor() as? NSTextView
        guard !activityClearConfirm, composerState.draft == nil, directoryQuerySynchronized,
              editor?.hasMarkedText() != true, (directoryPanel?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true,
              (editor?.string ?? directorySearchField?.stringValue ?? directoryQuery) == directoryQuery else { return }
        if activeDirectoryMode == .activity {
            if !shift, let row = selectedDirectoryTableRow { replyToActivity(activityFilteredItems[row]) }
            return
        }
        switch selectedDirectoryResult {
        case .peer(let peer) where shift:
            messageAction(for: peer)?()
        case .peer(let peer):
            directoryTableView?.scrollRowToVisible(directorySelectedIndex)
            let cell = directoryTableView?.view(atColumn: 0, row: directorySelectedIndex, makeIfNecessary: true) as? DirectoryPeerCellView
            guard copyPeer(peer, control: previousFrontmostApp == nil ? cell?.copyControl : nil) else { return }
            if let previous = previousFrontmostApp {
                closeDirectoryPanel()
                if !previous.isTerminated { previous.activate(options: []) }
            }
        case .candidate(let candidate):
            listenToCandidate(candidate, compose: shift)
        default: break
        }
    }

    func handleDirectoryKey(_ key: String) {
        let key = key.lowercased()
        if activityClearConfirm {
            if key == "return", let confirm = directoryPanel?.firstResponder as? MenuControl,
               confirm.identifier?.rawValue == "activity_clear_confirm_commit" {
                confirm.performClick(nil)
                return
            }
            if key == "escape" || key == "return" {
                activityClearConfirmation = nil
                updateDirectoryFacetStyles()
                focusDirectorySearch()
            }
            return
        }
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
            if composerState.draft != nil, let input = composerInputField,
               let responder = directoryPanel?.firstResponder, responder === input || responder === input.currentEditor() {
                submitComposer()
                return
            }
            handleDirectorySearchReturn(shift: false)
        case "shift-return": handleDirectorySearchReturn(shift: true)
        case "command-comma": openSettingsPanel()
        case "command-f", "command-k": focusDirectorySearch()
        case "command-1": switchDirectoryMode(.directory)
        case "command-2": switchDirectoryMode(.activity)
        case "delete", "backspace":
            guard activeDirectoryMode == .activity, !activityClearConfirm, let window = directoryPanel, window.isKeyWindow,
                  let table = directoryTableView, window.firstResponder === table,
                  activityFilteredItems.indices.contains(directorySelectedIndex) else { return }
            deleteActivity(activityFilteredItems[directorySelectedIndex])
        case "command-w": if headless && directoryVisible { directoryPanel?.performClose(nil) }
        case "escape":
            if composerState.draft != nil {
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
        guard !activityClearConfirm else { return }
        if item.message_truncated != true {
            directoryActionOwner = nil
            clearDirectoryActionError()
            copyText(item.message, control: control, key: item.copyFeedbackKey)
            return
        }
        guard matchesActivityProjection, let snapshot = activitySnapshot else { return }
        let request = UUID().uuidString
        pendingMessageCopy = .init(requestId: request, hub: item.hub, signalId: item.signal_id, changeCount: appPasteboard.changeCount)
        emit(["op":"copy_activity_message", "request_id":request, "hub":item.hub, "signal_id":item.signal_id, "activity_snapshot":snapshot], from: .directory)
    }
    private func requestActivityBody(_ item: ActivityItem) {
        guard directoryVisible, activeDirectoryMode == .activity, matchesActivityProjection,
              let snapshot = activitySnapshot else { return }
        let request = UUID().uuidString
        activityBody = .pending(identity: item.activityIdentity, request: request)
        emit(["op":"read_activity_message", "hub":item.hub, "signal_id":item.signal_id, "request_id":request, "activity_snapshot":snapshot], from: .directory)
    }

    private var canMarkActivityRead: Bool {
        activeDirectoryMode == .activity && matchesActivityProjection && !activityClearConfirm
    }

    private func markActivityRead(_ item: ActivityItem) {
        guard canMarkActivityRead, item.isUnreadHuman,
              activityFilteredItems.contains(where: { $0.activityIdentity == item.activityIdentity && $0.isUnreadHuman }) else { return }
        emit(["op":"ack_signals", "hub":item.hub, "signal_id":item.signal_id], from: .directory)
    }

    private func activityIsExpanded(_ item: ActivityItem) -> Bool {
        activityBody?.identity == item.activityIdentity
    }

    func repaintActivityBody(_ identity: String) {
        guard mountedDirectoryMode == .activity, activeDirectoryMode == .activity, let table = directoryTableView,
              let row = activityFilteredItems.firstIndex(where: { $0.activityIdentity == identity }) else { return }
        let indexes = IndexSet(integer: row)
        table.noteHeightOfRows(withIndexesChanged: indexes)
        table.reloadData(forRowIndexes: indexes, columnIndexes: IndexSet(integer: 0))
    }

    private func toggleActivityExpansion(_ item: ActivityItem) {
        guard !activityClearConfirm, matchesActivityProjection, let table = directoryTableView as? DirectoryTableView,
              let row = activityFilteredItems.firstIndex(where: { $0.activityIdentity == item.activityIdentity }) else { return }
        table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        if activityIsExpanded(item) { activityBody = nil }
        else if item.message_truncated == true { requestActivityBody(item) }
        else { activityBody = .expanded(identity: item.activityIdentity, fullBody: nil) }
        table.scrollRowToVisible(row)
    }

    private func presentedActivity(_ item: ActivityItem) -> ActivityItem {
        guard case let .expanded(identity, message?) = activityBody, identity == item.activityIdentity else { return item }
        var result = item
        result.message = message
        result.message_truncated = false
        return result
    }

    private func directoryRow(at index: Int) -> DirectoryRow? {
        guard directoryRows.indices.contains(index) else { return nil }
        return directoryRows[index]
    }

    func tableView(_ tableView: NSTableView, shouldSelectRow row: Int) -> Bool {
        activeDirectoryMode == .activity || directoryRow(at: row)?.isSection == false
    }

    func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat {
        if activeDirectoryMode == .directory { return directoryRow(at: row)?.isSection == true ? 24 : 52 }
        guard activityFilteredItems.indices.contains(row) else { return 60 }
        let item = presentedActivity(activityFilteredItems[row])
        let width = tableView.tableColumns.first?.width ?? tableView.bounds.width
        return DirectoryActivityCellView.height(for: item, rowWidth: width, selected: row == directorySelectedIndex,
                                                expanded: activityIsExpanded(item))
    }
    func numberOfRows(in tableView: NSTableView) -> Int {
        return activeDirectoryMode == .activity ? activityFilteredItems.count : directoryRows.count
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        let width = tableColumn?.width ?? tableView.tableColumns.first?.width ?? tableView.bounds.width
        let result = activeDirectoryMode == .directory ? directoryRow(at: row) : nil
        switch result {
        case .sectionHeader(let id, let title):
            return directorySectionCell(id: id, title: title, width: width)
        case .candidate(let candidate):
            let blocked = blockedDirectoryRoute(for: candidate)
            let recoveryControl = blocked.map { route in
                let recovery = route.recovery ?? .hubSettings
                let session = "\(candidate.hub):\(candidate.harness):\(candidate.session_id)"
                let id = candidate.endpoint_pid.map { "\(session)@\($0)" } ?? session
                return makeHubRecoveryControl(hub: candidate.hub, recovery: recovery, id: "recover_directory:\(id)",
                    frame: .zero, from: .directory) { [weak self] in
                    guard let self, self.directoryVisible,
                          let candidate = self.localCandidates.first(where: { DirectoryRow.candidate($0).id == DirectoryRow.candidate(candidate).id }),
                          let current = self.blockedDirectoryRoute(for: candidate) else { return false }
                    return (current.recovery ?? .hubSettings) == recovery
                }
            }
            return DirectoryCandidateCellView(candidate, visual: resolveHarnessVisual(candidate.harness, harnesses: harnessMap), width: width,
                blockedRoute: blocked, recoveryControl: recoveryControl,
                onListen: { [weak self] in self?.listenFromDirectoryRow(candidate) },
                onCopy: { [weak self] command, control in self?.copyText(command, control: control) })
        default: break
        }
        if activeDirectoryMode == .activity {
            guard activityFilteredItems.indices.contains(row) else { return nil }
            let source = activityFilteredItems[row]
            let item = presentedActivity(source)
            let cell = tableView.makeView(withIdentifier: DirectoryActivityCellView.reuseID, owner: self) as? DirectoryActivityCellView
                ?? DirectoryActivityCellView(frame: NSRect(x: 0, y: 0, width: width, height: 60))
            cell.configure(with: item, panelWidth: directoryScrollView?.bounds.width ?? tableView.bounds.width,
                harnesses: harnessMap, showHub: showDirectoryRowHub, exactRecipient: serverActivityFilter == .all,
                expanded: activityIsExpanded(item), canDelete: canDeleteActivity, canRead: canMarkActivityRead,
                onCopy: { [weak self] control in self?.copyActivity(item, control: control) },
                onDelete: { [weak self] in self?.deleteActivity(item) },
                onRead: { [weak self] in self?.markActivityRead(item) },
                onExpand: { [weak self] in self?.toggleActivityExpansion(source) },
                onReply: { [weak self] in self?.replyToActivity(item) })
            return cell
        }
        guard case .peer(let peer) = result else { return nil }
        let cell = tableView.makeView(withIdentifier: DirectoryNetworkPeerCellView.reuseID, owner: self) as? DirectoryNetworkPeerCellView
            ?? DirectoryNetworkPeerCellView(frame: NSRect(x: 0, y: 0, width: width, height: 52))
        cell.configure(with: peer, harnesses: harnessMap, showHub: showDirectoryRowHub, sessionMenu: sessionMenu(for: peer),
            onCopy: { [weak self] control in self?.copyPeer(peer, control: control) }, onMessage: messageAction(for: peer))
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
        listenToCandidate(candidate, compose: false)
    }

    private func sessionMenu(for peer: RemotePeer) -> NSMenu? {
        guard let name = peer.hub, let hub = hubs.first(where: { $0.name == name && $0.enabled }), peer.is_self_principal == true else { return nil }
        let menu = NSMenu()
        func add(_ title: String, canUse: @escaping (RemotePeer, Hub) -> Bool, run: @escaping (Companion, RemotePeer) -> Void) {
            guard canUse(peer, hub) else { return }
            let item = ActionMenuItem(title: title, action: #selector(ActionMenuItem.choose), keyEquivalent: "")
            item.target = item
            item.selected = { [weak self] in
                guard let self, self.directoryVisible, self.activeDirectoryMode == .directory, self.directoryQuerySynchronized,
                      let current = self.directoryFilteredPeers.first(where: { $0.scoped_id == peer.scoped_id }),
                      let currentHub = self.hubs.first(where: { $0.name == name && $0.enabled }),
                      current.is_self_principal == true, currentHub.sharesChannelAuthority(with: hub), canUse(current, currentHub) else { return }
                run(self, current)
            }
            menu.addItem(item)
        }
        add("Rename…", canUse: { $0.can_rename == true && $0.session_id != nil && $1.enabled }) { $0.renameDirectorySession($1, on: hub) }
        add(peer.listen_mode == "manual" ? "Unpin" : "Pin", canUse: {
            $0.can_pin == true && $1.auto_listen == true && $0.listen_mode == peer.listen_mode
        }) { app, row in
            app.emit(["op":"set_listen_mode", "hub":name, "listener_id":row.listener_id,
                      "listen_mode":row.listen_mode == "manual" ? "auto" : "manual"], from: .directory)
        }
        add(peer.scope == "workspace" ? "Only Me" : "Everyone", canUse: {
            $0.can_set_scope == true && $1.auth_mode == "oidc" && $1.supports_workspace_scope == true &&
                !$1.readiness.requiresAuthentication && $0.scope == peer.scope
        }) { app, row in
            app.emit(["op":"set_scope", "hub":name, "listener_id":row.listener_id,
                      "scope":row.scope == "workspace" ? "self" : "workspace"], from: .directory)
        }
        add("Stop", canUse: { $0.can_stop == true && $0.session_id != nil && $1.enabled }) { app, row in
            guard let session = row.session_id else { return }
            app.emit(["op":"unlisten_session", "hub":name, "harness":row.harness, "session_id":session], from: .directory)
        }
        return menu.items.isEmpty ? nil : menu
    }

    private func renameDirectorySession(_ peer: RemotePeer, on hub: Hub) {
        guard !draftEditFenceActive, let window = directoryPanel, let session = peer.session_id else { return }
        let alert = NSAlert()
        alert.messageText = "Rename session"
        alert.informativeText = "Enter a title with 1 to 128 characters."
        alert.addButton(withTitle: "Rename")
        alert.addButton(withTitle: "Cancel")
        let input = NSTextField(string: peer.title)
        input.frame = NSRect(x: 0, y: 0, width: 270, height: 24)
        input.cell?.usesSingleLineMode = true
        input.setAccessibilityLabel("Session title")
        alert.accessoryView = input
        alert.window.initialFirstResponder = input
        let visit = directoryVisitGeneration
        alert.beginSheetModal(for: window) { [weak self] response in
            guard response == .alertFirstButtonReturn, let self, self.directoryVisible, !self.draftEditFenceActive,
                  self.directoryVisitGeneration == visit, hub.sharesChannelAuthority(with: self.hubs.first { $0.name == hub.name && $0.enabled }),
                  self.directoryFilteredPeers.contains(where: { $0.scoped_id == peer.scoped_id && $0.can_rename == true }) else { return }
            let title = input.stringValue
            guard !title.trimmedWhitespace.isEmpty, title.unicodeScalars.count <= 128 else {
                self.settleDirectoryAction("Title must contain 1 to 128 characters.")
                return
            }
            self.emit(["op":"rename_session", "hub":hub.name, "harness":peer.harness, "session_id":session, "title":title], from: .directory)
        }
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
        if activeDirectoryMode == .activity {
            activityBody = nil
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
              activeDirectoryMode == .activity, activityFilteredItems.indices.contains(directorySelectedIndex),
              directorySelectedIndex < table.numberOfRows else { return }
        table.noteHeightOfRows(withIndexesChanged: IndexSet(integer: directorySelectedIndex))
    }

    func replyToActivity(_ item: ActivityItem) {
        guard activeDirectoryMode == .activity, !activityClearConfirm, let target = item.replyTarget else { return }
        openComposer(target: target, hub: item.hub, replySignalId: item.signal_id, displayTarget: item.from_display_address,
                     acknowledgeReply: item.isUnreadHuman)
    }
}
