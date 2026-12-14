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

private final class DirectoryCopyField: EntryField {
    override var acceptsFirstResponder: Bool { isEnabled && isSelectable && !isHiddenOrHasHiddenAncestor }
    override var canBecomeKeyView: Bool { acceptsFirstResponder }
}

private final class DirectorySearchField: NSSearchField {
    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        drawEntryOutline()
    }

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

private final class DirectoryTableView: NSTableView {
    var openClickedMessage: ((Int) -> Void)?
    var showSelectionMenu: (() -> Bool)?

    override func mouseDown(with event: NSEvent) {
        let clicked = row(at: convert(event.locationInWindow, from: nil))
        super.mouseDown(with: event)
        if event.clickCount == 1, clicked >= 0, clicked == selectedRow { openClickedMessage?(clicked) }
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let modifiers = event.modifierFlags.intersection([.command, .shift, .control, .option])
        if window?.firstResponder === self, modifiers == [.shift],
           event.charactersIgnoringModifiers?.unicodeScalars.first?.value == UInt32(NSF10FunctionKey),
           showSelectionMenu?() == true { return true }
        return super.performKeyEquivalent(with: event)
    }
}

extension DirectoryRow {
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

struct DirectoryRenameSheet {
    let alert: NSAlert
    let input: EntryField
    let authority: Hub
    let peer: RemotePeer
    var validationError: String?
}

extension Companion: NSTableViewDataSource, NSTableViewDelegate {

    private var selectedDirectoryTableRow: Int? {
        if activeDirectoryMode == .activity {
            return activityFilteredItems.indices.contains(directorySelectedIndex) ? directorySelectedIndex : nil
        }
        return directoryRow(at: directorySelectedIndex)?.isSection == false ? directorySelectedIndex : nil
    }

    var selectedDirectoryResult: DirectoryRow? {
        guard activeDirectoryMode == .directory, let row = selectedDirectoryTableRow else { return nil }
        return directoryRow(at: row)
    }

    func endDirectoryVisit() {
        directoryProjectionRevision = nil
        directoryVisitGeneration += 1
        resetDirectoryActionContext()
    }

    private func dismissDirectorySheet() {
        directoryRenameSheet = nil
        dismissActivityBulkConfirmation()
        if let panel = directoryPanel, let sheet = panel.attachedSheet { panel.endSheet(sheet, returnCode: .abort) }
        #if CITO_HEADLESS_ORACLE
        testWorkspaceSheet = nil
        #endif
    }

    func resetDirectoryActionContext() {
        exitActivityReader()
        dismissActivityBulkConfirmation()
        listenAndCompose = nil
        removeAddressFallback()
        resetActivityTransfer()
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
        if directoryVisible, activeDirectoryMode == .activity,
           let operation = owner?.op, [ActivityBulkIntent.markRead.operation, ActivityBulkIntent.clearHistory.operation].contains(operation) {
            queryDirectory()
        }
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
        // Fence the open draft even if live Hub metadata has not caught up to Settings.
        if composerState.draft?.hub == hub {
            composerState.draft?.authority = nil
            layoutComposer()
        }
        func includes(_ selection: String) -> Bool { selection.isEmpty || selection == hub }
        func belongs(_ peer: RemotePeer) -> Bool { peer.hub == hub || (peer.hub == nil && peer.scoped_id.hasPrefix(hub + ":")) }
        for peer in directoryAllPeers where belongs(peer) { feedback.expire(peer.copyFeedbackKey) }
        for item in activityAllItems where item.hub == hub { feedback.expire(item.copyFeedbackKey) }
        directoryAllPeers.removeAll(where: belongs)
        directoryFilteredPeers.removeAll(where: belongs)
        refreshDirectoryRenameSheet()
        activityAllItems.removeAll { $0.hub == hub }
        activityFilteredItems.removeAll { $0.hub == hub }
        if includes(serverDirectoryHub) {
            directoryProjectionRevision = nil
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
        // Unscoped sheets and bulk Activity context still expire across All Hubs.
        // Rename only owns its sheet and the authority of its destination Hub.
        if directoryRenameSheet == nil { dismissDirectorySheet() }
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

    func layoutWorkspaceChrome() {
        guard let root = workspaceView, let searchBar = directorySearchField?.superview, let facets = directoryFacetBar else { return }
        let width = root.bounds.width
        directorySearchField?.setEntryPlaceholder(directorySearchPlaceholder)
        searchBar.frame = NSRect(x: 0, y: root.bounds.height - 46, width: width, height: 46)
        searchBar.subviews.first(where: { $0 is SurfaceView })?.frame.size.width = width
        if let track = searchBar.subviews.first(where: { $0 is SegmentBar }), let field = directorySearchField {
            layoutBar(in: searchBar, insetLeft: 78, insetRight: 14, y: 9, height: 28, leading: [track], flexible: field)
        }
        let reading = showingCompactReader
        let track = facets.subviews.first { $0.identifier?.rawValue == "activity_filter_track" }
        let hub = facets.subviews.first { $0.identifier?.rawValue == "directory_hub_picker" && !$0.isHidden } as? InventoryPicker
        let bulk = ["activity_mark_all_read", "activity_clear"].compactMap { directoryFacetControls[$0] }
        let trailing = ([hub].compactMap { $0 as NSView? } + bulk).filter { !$0.isHidden }
        let trailingWidth = trailing.reduce(CGFloat.zero) { $0 + (($1 as? MenuControl)?.reservedWidth ?? $1.frame.width) + 4 }
        let wrap = track?.isHidden == false && (track?.frame.maxX ?? 0) + trailingWidth + 16 > width
        let height: CGFloat = reading ? 0 : Self.facetRowHeight * (wrap ? 2 : 1)
        facets.isHidden = height == 0
        facets.frame = NSRect(x: 0, y: searchBar.frame.minY - height, width: width, height: height)
        track?.frame.origin.y = 3 + (wrap ? Self.facetRowHeight : 0)
        if wrap {
            layoutBar(in: facets, insetRight: 16, y: Self.facetRowHeight + 5, height: 22, trailing: [hub].compactMap { $0 })
            layoutBar(in: facets, insetRight: 16, y: 5, height: 22, trailing: bulk)
        } else {
            layoutBar(in: facets, insetRight: 16, y: 5, height: 22, spacing: 4, trailing: trailing)
        }
        if let warning = directoryWarningLabel?.superview { warning.frame.size.width = width }
        if let picker = facets.subviews.first(where: { $0.identifier?.rawValue == "directory_type_picker" }) as? InventoryPicker {
            let available = width - 16 - picker.frame.minX - (hub.map { $0.frame.width + 6 } ?? 0)
            picker.frame.size.width = min(250, max(0, available))
        }
        updateDirectoryShortcuts()
        updateDirectoryWarnings()
    }

    private func layoutWorkspaceContent(in scroll: NSScrollView, top: CGFloat) {
        guard let root = workspaceView else { return }
        let activity = activeDirectoryMode == .activity
        let reading = showingCompactReader
        let split = activity && !root.compact && !activityFilteredItems.isEmpty && matchesActivityProjection
        let width = root.bounds.width
        let listWidth = split ? root.listWidth : width
        let readerX = split ? listWidth + 1 : 0
        let composerX = split && composerRepliesToSelection ? readerX : 0
        let footer: CGFloat = 28
        let hasComposer = composerState.draft != nil
        if let composer = directoryComposerBar {
            let frame = NSRect(x: composerX, y: footer, width: width - composerX, height: composer.frame.height)
            if composer.frame != frame { composer.frame = frame; layoutComposer() }
        }
        let composerTop = hasComposer ? directoryComposerBar?.frame.maxY ?? footer : footer
        let actionBar = root.selectionActions
        let actionsVisible = !activity && actionBar.subviews.count > 1 // title plus at least one action
        actionBar.isHidden = !actionsVisible
        let fallback = actionBar.subviews.first { $0 is DirectoryCopyField }
        let selection = root.selectionTitle
        actionBar.frame = NSRect(x: 0, y: composerTop, width: width, height: actionsVisible ? (fallback == nil ? 36 : 64) : 0)
        if actionsVisible {
            let controls = actionBar.subviews.filter { $0 is MenuControl }
            layoutBar(in: actionBar, insetLeft: 16, insetRight: 16, y: 6, height: 24, flexible: selection, trailing: controls)
            layoutBar(in: actionBar, insetLeft: 16, insetRight: 16, y: 34, height: 24, flexible: fallback)
        }
        let listBottom = composerX > 0 ? footer : actionBar.frame.maxY
        scroll.isHidden = reading || (activity ? activityFilteredItems.isEmpty : directoryRows.isEmpty)
        if let empty = root.subviews.first(where: { $0.identifier?.rawValue == "directory_empty_state" }) {
            empty.isHidden = !scroll.isHidden || reading || split
            if !empty.isHidden { layoutDirectoryEmptyState(empty, in: root.bounds, bottom: listBottom, top: top) }
        }
        scroll.frame = NSRect(x: 0, y: listBottom, width: listWidth, height: max(0, top - listBottom))
        root.reader.isHidden = !(reading || split)
        root.reader.back.isHidden = !reading
        root.reader.frame = NSRect(x: readerX, y: composerTop, width: width - readerX, height: max(0, top - composerTop))
        root.reader.layoutReader()
        root.readerDivider.isHidden = !split
        root.readerDivider.frame = NSRect(x: listWidth, y: listBottom, width: 1, height: max(0, top - listBottom))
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
        let bottom = max(28, directoryComposerBar?.isHidden == false ? directoryComposerBar?.frame.maxY ?? 28 : 28)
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
        layoutWorkspaceContent(in: scroll, top: warning.frame.minY)
        if !matchesCurrentProjection { updateDirectoryEmptyState() }
    }

    private func updateDirectorySelectionActions() {
        guard let root = workspaceView else { return }
        let bar = root.selectionActions
        guard case .peer(let peer) = selectedDirectoryResult else {
            bar.subviews.filter { $0 !== root.selectionTitle }.forEach { $0.removeFromSuperview() }
            layoutWorkspaceChrome()
            return
        }
        let id = peer.scoped_id
        let address = peer.directoryCopyAddress
        let shownAddress = showDirectoryRowHub ? address : peer.display_address
        let copyID = "copy_dir:\(id)"
        let existing = bar.subviews.compactMap { $0 as? MenuControl }
        let copy = existing.first { $0.identifier?.rawValue == copyID && $0.toolTip == address }
        let menu = sessionMenu(for: peer)
        let canMessage = messageAction(for: peer) != nil
        let expectedIDs = [canMessage ? "msg_dir:\(id)" : nil, copyID, menu == nil ? nil : "more_dir:\(id)"].compactMap { $0 }
        if copy == nil || existing.compactMap({ $0.identifier?.rawValue }) != expectedIDs {
            bar.subviews.filter { $0 !== root.selectionTitle }.forEach { $0.removeFromSuperview() }
            func control(_ name: String, id: String, symbol: String? = nil) -> MenuControl {
                let button = MenuControl(name, frame: NSRect(x: 0, y: 0, width: 0, height: 24), leadingSymbol: symbol)
                button.identifier = NSUserInterfaceItemIdentifier(id)
                bar.addSubview(button)
                return button
            }
            if canMessage {
                let message = control("Message", id: "msg_dir:\(id)", symbol: "bubble.left")
                message.style = .prominent
                message.pressed = { [weak self] in
                    guard let self, self.directoryActionsAvailable, case .peer(let current) = self.selectedDirectoryResult,
                          current.scoped_id == id else { return }
                    self.messageAction(for: current)?()
                }
            }
            let font = NSFont.monospacedSystemFont(ofSize: 11, weight: .medium)
            let short = compactAddressLabel(shownAddress, maxWidth: 220, font: font, paddingX: 11)
            let button = control(short, id: copyID, symbol: "doc.on.doc")
            button.label.font = font
            button.toolTip = address
            button.setAccessibilityLabel("Copy address")
            button.reservedTitles = [(short, "doc.on.doc"), ("✓ Copied", nil)]
            button.maximumWidth = 220
            button.showFeedback(key: peer.copyFeedbackKey)
            button.pressed = { [weak self, weak button] in
                guard let self, self.directoryActionsAvailable, case .peer(let current) = self.selectedDirectoryResult,
                      current.scoped_id == id, current.directoryCopyAddress == address else { return }
                self.copyPeer(current, control: button)
            }
            if menu != nil {
                let more = control("Actions…", id: "more_dir:\(id)")
                more.pressed = { [weak self] in
                    guard let self, self.selectedDirectoryResult?.id == .peer(id) else { return }
                    _ = self.showDirectorySelectionMenu()
                }
            }
        }
        let visual = resolveHarnessVisual(peer.harness, harnesses: harnessMap)
        let title = normalizedSessionTitle(peer.title, displayTitle: peer.display_title,
            useAppTitle: peer.use_app_title, appName: visual.name)
        root.selectionTitle.stringValue = "Selected: \(title.isEmpty ? shownAddress : title)"
        root.selectionTitle.toolTip = root.selectionTitle.stringValue
        if let more = bar.subviews.first(where: { $0.identifier?.rawValue == "more_dir:\(id)" }) as? MenuControl { more.menu = menu }
        updateDirectoryActionAvailability()
        layoutWorkspaceChrome()
    }

    func updateDirectoryActionAvailability() {
        let enabled = directoryActionsAvailable
        if let bar = workspaceView?.selectionActions, case .peer(let peer) = selectedDirectoryResult {
            for case let control as MenuControl in bar.subviews {
                control.isEnabled = enabled && (control.identifier?.rawValue != "copy_dir:\(peer.scoped_id)" || !peer.directoryCopyAddress.isEmpty)
            }
        }
        guard activeDirectoryMode == .directory, let table = directoryTableView else { return }
        let visible = table.rows(in: table.visibleRect)
        guard visible.location != NSNotFound else { return }
        for row in visible.location..<NSMaxRange(visible) {
            let cell = table.view(atColumn: 0, row: row, makeIfNecessary: false)
            switch directoryRow(at: row) {
            case .candidate(let candidate):
                if let cell = cell as? DirectoryCandidateCellView { updateDirectoryCandidateAction(cell, candidate: candidate) }
            case .sectionHeader(let id, _) where id == "network-empty":
                if let cell { updateDirectoryNetworkNotice(in: cell) }
            default: break
            }
        }
    }

    private func updateDirectoryCandidateAction(_ cell: DirectoryCandidateCellView, candidate: DirectoryCandidate) {
        cell.updateActionAvailability(current: directoryActionsAvailable && localCandidates.contains(candidate),
            canListen: canListenToDirectoryCandidate(candidate), signingIn: hubSignInPending(candidate.hub))
    }

    private func showDirectorySelectionMenu() -> Bool {
        guard directoryActionsAvailable, case .peer(let peer) = selectedDirectoryResult,
              let more = workspaceView?.selectionActions.subviews.first(where: { $0.identifier?.rawValue == "more_dir:\(peer.scoped_id)" }) as? MenuControl,
              let menu = more.menu else { return false }
        menu.popUp(positioning: nil, at: .zero, in: more)
        return true
    }

    private func removeAddressFallback() {
        workspaceView?.selectionActions.subviews.first { $0.identifier?.rawValue == "directory_copy_fallback" }?.removeFromSuperview()
    }

    private func showAddressFallback(_ address: String) {
        guard let bar = workspaceView?.selectionActions else { return }
        removeAddressFallback()
        let field = DirectoryCopyField(string: address)
        field.frame = NSRect(x: 0, y: 0, width: 0, height: 24)
        field.identifier = NSUserInterfaceItemIdentifier("directory_copy_fallback")
        field.font = .monospacedSystemFont(ofSize: 12, weight: .regular)
        field.isEditable = false
        field.isSelectable = true
        field.isBezeled = true
        field.focusRingType = .none
        field.cell?.usesSingleLineMode = true
        field.cell?.isScrollable = true
        field.toolTip = address
        field.setAccessibilityLabel("Address to copy manually")
        bar.addSubview(field)
        settleDirectoryAction("Could not copy the address. Select and copy it manually.")
        directoryPanel?.recalculateKeyViewLoop()
    }

    func showWorkspaceText(title: String, text value: String, recovery: (() -> Void)? = nil) {
        guard let panel = directoryPanel, panel.attachedSheet == nil else { return }
        let alert = NSAlert()
        alert.messageText = title
        let scroll = NSScrollView(frame: NSRect(x: 0, y: 0, width: 340, height: 128))
        scroll.hasVerticalScroller = true
        let text = NSTextView(frame: NSRect(origin: .zero, size: scroll.contentSize))
        text.identifier = NSUserInterfaceItemIdentifier("details_text")
        text.string = value
        text.font = .systemFont(ofSize: 13)
        text.isEditable = false
        text.isSelectable = true
        text.isVerticallyResizable = true
        text.autoresizingMask = [.width]
        text.textContainer?.widthTracksTextView = true
        scroll.documentView = text
        alert.accessoryView = scroll
        alert.addButton(withTitle: "Done").identifier = NSUserInterfaceItemIdentifier("details_done")
        if recovery != nil {
            alert.addButton(withTitle: "Open Hub Settings").identifier = NSUserInterfaceItemIdentifier("details_hub_settings")
        }
        let finish: (NSApplication.ModalResponse) -> Void = { response in
            if response == .alertSecondButtonReturn { recovery?() }
        }
        #if CITO_HEADLESS_ORACLE
        if headless { presentOffscreenWorkspaceSheet(alert, finish: finish); return }
        #endif
        alert.beginSheetModal(for: panel, completionHandler: finish)
    }

    func showMessageCopyError(_ message: String) {
        let copy = pendingMessageCopy
        let ownsFeedback = latestDirectoryActionRequestId != nil && copy?.requestId == latestDirectoryActionRequestId
        pendingMessageCopy = nil
        refreshMessageReader()
        if matchesActivityProjection, let copy, let item = selectedActivity,
           item.activityIdentity == copy.identity {
            setReaderCopyHelp(message, for: item)
        }
        guard ownsFeedback else { return }
        settleDirectoryAction(message)
    }
    func queryDirectory(op: String = "query_directory") {
        let directoryRequestId = UUID().uuidString
        directoryQueryOwner = bannerOwner(surface: .directory, op: op, hub: directoryHub,
                                          requestID: directoryRequestId, inlineTarget: .directoryQuery)
        directoryQuerySynchronized = false
        updateDirectoryActionAvailability()
        updateDirectoryShortcuts()
        emit(["op":op,"request_id":directoryRequestId,"hub":directoryHub,"query":directoryQuery,"scope":activeDirectoryScope.rawValue,"harness":directoryHarnessFilter.wireHarness,"harness_mode":directoryHarnessFilter.wireMode,"mode":activeDirectoryMode.rawValue,"filter":activeActivityFilter.rawValue])
    }

    func updateDirectoryQuery(_ query: String) {
        if !query.utf8.elementsEqual(directoryQuery.utf8) {
            directoryQuery = query
            // Keep the last daemon rows mounted; a draft query cannot change the result set.
            updateDirectoryEmptyState()
            updateDirectoryFacetStyles()
        }
        // A same-query refresh still needs a new receipt, not a new scope.
        queryDirectory()
    }

    func layoutComposer() {
        guard let bar = directoryComposerBar, let target = composerTargetPill, let destination = target.superview,
              let input = composerInputField, let send = composerSendButton,
              let cancel: MenuControl = findView(in: destination, id: "composer_cancel") else { return }
        let draft = composerState.draft
        bar.isHidden = draft == nil
        guard let draft else { return }
        let canEdit = !draftEditFenceActive
        cancel.isEnabled = canEdit
        cancel.label.stringValue=draft.replySignalId == nil ? "Close" : "Cancel"
        cancel.frame.size.width=MenuControl.intrinsicWidth(cancel.label.stringValue)
        cancel.toolTip=composerReplySignalId == nil ? "Close draft (Esc)" : "Cancel reply (Esc)"
        let availabilityError = composerAvailabilityError(at: composerNow())
        let authorityChanged = draft.authority?.sharesChannelAuthority(with: hubs.first { $0.name == draft.hub && $0.enabled }) != true
        if authorityChanged, input.currentEditor() != nil { directoryPanel?.makeFirstResponder(nil) }
        target.isHidden = authorityChanged
        input.isHidden = authorityChanged
        input.isEditable = !authorityChanged && canEdit
        let otherReply = draft.replySignalId != nil && !composerRepliesToSelection
        let error = availabilityError ?? draft.error
        let message = error.isEmpty && otherReply ? "This reply belongs to a different message. The destination has not changed." : error
        composerErrorLabel?.textColor = error.isEmpty ? CitoPalette.secondaryText : CitoPalette.dangerText
        let width = bar.bounds.width - 32
        let detailHeight = message.isEmpty ? 0 : max(15, measureWrappedHeight(message, width: width,
            font: composerErrorLabel?.font ?? .systemFont(ofSize: 10.5)))
        let y: CGFloat = detailHeight == 0 ? 10 : 13 + detailHeight
        layoutBar(in: bar, insetLeft: 16, insetRight: 12, y: y, height: 24, spacing: 6,
                  flexible: input, trailing: [send])
        let font = input.font ?? .systemFont(ofSize: 12)
        let lineHeight = NSLayoutManager().defaultLineHeight(for: font)
        let text = composerDraftText
        let explicitLines = 1 + text.lazy.filter(\.isNewline).prefix(3).count
        let wrappedHeight = explicitLines == 4 ? 0 : measureWrappedHeight(text, width: max(1, input.bounds.width - 12), font: font)
        let textHeight = max(ceil(CGFloat(explicitLines) * lineHeight), wrappedHeight)
        let inputHeight = min(ceil(4 * lineHeight) + 9, max(24, textHeight + 9))
        input.frame.origin.y = y
        input.frame.size.height = inputHeight
        let destinationY = y + (input.isHidden ? 24 : inputHeight) + 6
        destination.frame = NSRect(x: 0, y: destinationY, width: bar.bounds.width, height: 24)
        layoutBar(in: destination, insetLeft: 16, insetRight: 12, y: 0, height: 24, spacing: 6,
                  flexible: target, trailing: [cancel])
        composerTargetLabel?.frame.size.width = max(0, target.bounds.width - 12)
        bar.frame.size.height = destinationY + 24 + 10
        if let divider = bar.subviews.first(where: { $0.identifier?.rawValue == "composer_divider" }) {
            divider.frame = NSRect(x: 0, y: bar.bounds.height - 1, width: bar.bounds.width, height: 1)
        }
        composerErrorLabel?.frame = NSRect(x: 16, y: 6, width: width, height: detailHeight)
        composerErrorLabel?.stringValue = message
        composerErrorLabel?.toolTip = message
        composerErrorLabel?.isHidden = message.isEmpty
        if pendingComposer == nil {
            send.isEnabled = canEdit && availabilityError == nil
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

    private var directorySearchPlaceholder: String {
        if workspaceView?.bounds.width ?? Self.directoryWidth < 520 {
            return activeDirectoryMode == .activity ? "Search messages…" : "Search Directory…"
        }
        return activeDirectoryMode == .activity ? "Search messages, people, or sessions…" : "Search by user, repo, title, host, or #id…"
    }

    func ensureDirectoryPanel(width: CGFloat = Companion.directoryWidth) {
        ensureEditMainMenu()
        if directoryPanel != nil { return }
        let window = makeKeyWindow(title: "Directory & Activity", width: width, height: 440, headerHeight: 46, appearance: testAppearance)
        window.delegate = self

        let root = WorkspaceView(frame: NSRect(x: 0, y: 0, width: width, height: 440))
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
        searchField.focusRingType = .none
        searchField.setEntryPlaceholder(directorySearchPlaceholder)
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
        let facetFrame = NSRect(x: 16, y: 3, width: width - 32, height: 26)
        let scopePills = [(DirectoryScopeFilter.all, "All Nodes"), (.mine, "Mine")].map { value, title in
            directoryFacetPill(title, id: "dir_scope:\(value.rawValue)") { [weak self] in
                guard let self else { return }
                self.activeDirectoryScope = value
                self.updateDirectoryFacetStyles()
                self.updateDirectoryEmptyState()
                self.queryDirectory()
            }
        }
        let scopeTrack = SegmentBar.mount(in: facetBar, frame: facetFrame, id: "directory_scope_track",
                                                  segments: scopePills,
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
        let activityTrack = SegmentBar.mount(in: facetBar, frame: facetFrame, id: "activity_filter_track",
                                                     segments: actPills,
                                                     selected: directoryFacetControls["act_filter:\(activeActivityFilter.rawValue)"])
        activityTrack.isHidden = true
        let hubPicker = InventoryPicker(frame: NSRect(x: width - 136, y: 4, width: 120, height: 24),
            id: "directory_hub_picker", label: "Directory Hub", choices: [], selected: directoryHub) { [weak self] in
            self?.setDirectoryHub($0)
        }
        facetBar.addSubview(hubPicker)
        let markReadBtn = MenuControl("Mark All Read", frame: NSRect(x: 390, y: 5, width: 88, height: 22), radius: 11)
        markReadBtn.identifier = NSUserInterfaceItemIdentifier("activity_mark_all_read")
        markReadBtn.label.font = .systemFont(ofSize: 11, weight: .medium)
        markReadBtn.isHidden = true
        markReadBtn.pressed = { [weak self] in self?.confirmActivityBulk(.markRead) }
        facetBar.addSubview(markReadBtn)
        directoryFacetControls["activity_mark_all_read"] = markReadBtn
        let clear = MenuControl("Clear…",frame:NSRect(x:0,y:5,width:76,height:22),leadingSymbol:"trash",radius:11)
        clear.label.font = .systemFont(ofSize: 11, weight: .medium)
        clear.identifier = NSUserInterfaceItemIdentifier("activity_clear")
        clear.isHidden = true
        clear.style = .destructiveHover
        clear.pressed = { [weak self] in self?.confirmActivityBulk(.clearHistory) }
        facetBar.addSubview(clear); directoryFacetControls["activity_clear"] = clear

        let facetDivider = roundedView(NSRect(x: 0, y: 0, width: width, height: 1), radius: 0, color: .labelColor.withAppearanceAlpha(0.08))
        facetDivider.autoresizingMask = [.width]
        facetBar.addSubview(facetDivider)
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
        table.openClickedMessage = { [weak self] row in self?.openActivitySelection(row, editing: true) }
        table.showSelectionMenu = { [weak self] in self?.showDirectorySelectionMenu() ?? false }
        scroll.documentView = table
        directoryTableView = table
        directoryScrollView = scroll
        hubPicker.scrollReceiver = scroll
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
        let destination = NSView()
        destination.identifier = NSUserInterfaceItemIdentifier("composer_destination")
        destination.addSubview(targetPill)
        composer.addSubview(destination)
        composerTargetPill = targetPill

        let inputField = DirectoryComposerField(frame: NSRect(x: 138, y: 10, width: 274, height: 24))
        inputField.identifier = NSUserInterfaceItemIdentifier("composer_input")
        inputField.setAccessibilityLabel("Message")
        inputField.isEditable = !draftEditFenceActive
        inputField.isSelectable = true
        inputField.isBezeled = true
        inputField.bezelStyle = .roundedBezel
        inputField.focusRingType = .none
        inputField.font = .systemFont(ofSize: 12)
        inputField.setEntryPlaceholder("Write a message…")
        inputField.cell?.usesSingleLineMode = false
        inputField.cell?.wraps = true
        inputField.lineBreakMode = .byWordWrapping
        inputField.delegate = inputField
        inputField.onChange = { [weak self] in self?.controlTextDidChange($0) }
        inputField.onLayout = { [weak self] in
            guard let self else { return }
            if case .accepted = self.composerState.draft?.intent.publication { self.composerDraftEdited() }
            self.layoutComposer()
            self.updateDirectoryShortcuts()
            self.updateDirectoryWarnings()
        }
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
        cancelComposerBtn.pressed = { [weak self] in self?.requestComposerDiscard() }
        destination.addSubview(cancelComposerBtn)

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

        root.addSubview(root.readerDivider)
        root.addSubview(root.reader)
        root.reader.back.pressed = { [weak self] in self?.backToActivityList() }
        root.selectionActions.identifier = NSUserInterfaceItemIdentifier("directory_selection_actions")
        root.selectionTitle.identifier = NSUserInterfaceItemIdentifier("dir_row:selection")
        root.selectionTitle.lineBreakMode = .byTruncatingTail
        root.selectionTitle.maximumNumberOfLines = 1
        root.selectionActions.addSubview(root.selectionTitle)
        root.addSubview(root.selectionActions)
        root.onWindowUpdate = { [weak self] in self?.updateDirectoryShortcuts() }
        window.contentView = root
        window.styleMask.insert(.resizable)
        window.contentMinSize = NSSize(width: 480, height: 420)
        root.onResize = { [weak self] in self?.layoutWorkspaceChrome() }
        if let style = testScrollerStyleOverride, scroll.scrollerStyle != style {
            scroll.scrollerStyle = style
            scroll.tile()
        }
        if !headless { window.restorePlacement(named: "CitoDirectoryWindow") }
        window.layoutWindowButtons()
        directoryPanel = window
        layoutWorkspaceChrome()
        updateDirectoryFacetStyles()
    }

    private var hasDirectorySearch: Bool {
        let text = directorySearchField?.currentEditor()?.string ?? directorySearchField?.stringValue
        return text?.isEmpty == false || !directoryQuery.isEmpty
    }

    private func directoryFocusIs(_ field: NSTextField?) -> Bool {
        guard let field, let focus = directoryPanel?.firstResponder else { return false }
        return focus === field || focus === field.currentEditor()
    }

    private var focusedDirectoryButton: NSControl? {
        guard let control = directoryPanel?.firstResponder as? NSControl,
              control is MenuControl || control is NSButton,
              !control.isHiddenOrHasHiddenAncestor, !control.visibleRect.isEmpty else { return nil }
        return control
    }

    func updateDirectoryShortcuts() {
        guard let label = directoryShortcutsLabel else { return }
        let hasDraft = composerState.draft != nil
        let escape: String
        if hasDirectorySearch && (directoryFocusIs(directorySearchField) || !hasDraft) { escape = "⎋ Clear Search" }
        else if hasDraft { escape = composerReplySignalId == nil ? "⎋ Close Draft" : "⎋ Cancel Reply" }
        else { escape = showingCompactReader ? "⎋ Back to Inbox" : "⎋ Close" }

        let enter: String?
        if hasDraft {
            enter = composerSendButton?.isEnabled == true &&
                (directoryFocusIs(composerInputField) || focusedDirectoryButton === composerSendButton) ? "↵ Send" : nil
        } else if focusedDirectoryButton != nil || (directoryPanel?.firstResponder is NSTextView && !directoryFocusIs(directorySearchField)) {
            enter = nil // Return belongs to the focused control or text view, not the selection.
        } else if activeDirectoryMode == .activity {
            enter = matchesActivityProjection && selectedActivity?.replyTarget != nil ? "↵ Reply" : nil
        } else {
            switch directoryActionsAvailable ? selectedDirectoryResult : nil {
            case .peer(let peer):
                let copy = previousFrontmostApp == nil ? "↵ Copy" : "↵ Copy & Return"
                let message = messageAction(for: peer) == nil ? nil : "⇧↵ Message"
                enter = [peer.directoryCopyAddress.isEmpty ? nil : copy, message].compactMap { $0 }.joined(separator: "   ")
            case .candidate(let candidate) where canListenToDirectoryCandidate(candidate):
                enter = "↵ Listen   ⇧↵ Listen & Message"
            default:
                enter = nil
            }
        }
        let gap = !hasDraft && activeDirectoryMode == .directory ? "   " : "    "
        let text = [enter, escape].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: gap)
        if label.stringValue != text { label.stringValue = text }
        layoutDirectoryFooter()
    }

    private func layoutDirectoryFooter() {
        guard let shortcuts = directoryShortcutsLabel, let summary = directorySummaryLabel,
              let footer = shortcuts.superview else { return }
        shortcuts.frame.size.width = min(272, ceil(shortcuts.requiredSingleLineWidth) + 4)
        layoutBar(in: footer, insetLeft: 16, insetRight: 16, y: 6, height: 16, leading: [shortcuts], flexible: summary)
    }

    private func directoryFacetPill(_ title: String, id: String, action: @escaping () -> Void) -> MenuControl {
        let font = NSFont.systemFont(ofSize: 11, weight: .medium)
        let width = MenuControl.intrinsicWidth(title, font: font, paddingX: 8)
        let segment = MenuControl(title, frame: NSRect(x: 0, y: 0, width: width, height: 26), radius: 7, paddingX: 8)
        segment.identifier = NSUserInterfaceItemIdentifier(id)
        segment.label.font = font
        segment.layoutContents()
        segment.pressed = action
        directoryFacetControls[id] = segment
        return segment
    }

    func updateDirectoryModePills() {
        guard directoryVisible || renderingForInspection else { directoryDirty = true; return }
        updateDirectoryShortcuts()
        guard let search = directorySearchField, let bar = search.superview else { return }
        search.setEntryPlaceholder(directorySearchPlaceholder)
        let actTitle = unreadCount > 0 ? "Inbox · \(min(unreadCount, 99))\(unreadCount > 99 ? "+" : "")" : "Inbox"
        let track: SegmentBar
        if let existing: SegmentBar = findView(in: bar, id: "directory_mode_track") {
            track = existing
        } else {
            let segments = [(DirectoryMode.directory, "Directory"), (.activity, "Inbox")].map { mode, title in
                let segment = MenuControl(title, frame: NSRect(x: 0, y: 0, width: 84, height: 28), radius: 7)
                segment.identifier = NSUserInterfaceItemIdentifier("dir_mode:\(mode.rawValue)")
                segment.pressed = { [weak self] in self?.switchDirectoryMode(mode) }
                return segment
            }
            track = SegmentBar.mount(in: bar, frame: NSRect(x: 78, y: 9, width: 168, height: 28),
                                     id: "directory_mode_track", segments: segments, selected: nil)
        }
        if let inbox: MenuControl = findView(in: track, id: "dir_mode:activity"), inbox.label.stringValue != actTitle {
            inbox.clearFeedback(title: actTitle, accessibilityLabel: actTitle)
        }
        track.select(findView(in: track, id: "dir_mode:\(activeDirectoryMode.rawValue)"))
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
        guard !draftEditFenceActive, !activityClearConfirm else { return false }
        let targetHub = hub.isEmpty ? (directoryHub.isEmpty ? resolvedDefaultHub(requireEnabled: true) ?? effectiveTargetHub : directoryHub) : hub
        let reply = replySignalId.map { ActivityIdentity(hub: targetHub, signalID: $0) }
        let sameDraft = composerState.draft.map { draft in
            guard targetHub == draft.hub && reply == draft.replyIdentity else { return false }
            return reply != nil ? Self.sameReplyTarget(target, draft.target, in: targetHub) : target == draft.target
        } == true
        if composerState.draft != nil, !sameDraft, hasUnsavedComposerText {
            setComposerStatus("Send or press Esc to discard your current draft first.")
            if composerInputField?.currentEditor() == nil { directoryPanel?.makeFirstResponder(composerInputField) }
            return false
        }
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
        refreshMessageReader()
        updateDirectoryShortcuts()
        updateDirectoryWarnings()
        directoryScrollView?.layoutSubtreeIfNeeded()
        if let table = directoryTableView, let row = selectedDirectoryTableRow, row < table.numberOfRows { table.scrollRowToVisible(row) }
        if let window = directoryPanel, let field = composerInputField, !field.isHidden, field.currentEditor() == nil {
            window.makeFirstResponder(field)
        }
        updateDirectoryShortcuts()
        return true
    }

    func updateComposerTargetPresentation() {
        guard let draft = composerState.draft else { return }
        let showHub = enabledDirectoryHubs.count > 1 && !draft.hub.isEmpty
        let shownTarget = showHub && !draft.displayTarget.hasPrefix("\(draft.hub):")
            ? "\(draft.hub): \(draft.displayTarget)" : draft.displayTarget
        let displayTargetText = draft.replySignalId == nil ? "To: \(shownTarget)" : "Reply to: \(shownTarget)"
        composerTargetLabel?.stringValue = displayTargetText
        composerTargetLabel?.lineBreakMode = .byTruncatingMiddle
        composerTargetLabel?.toolTip = shownTarget
        layoutComposer()
        composerTargetPill?.setAccessibilityLabel(shownTarget)
        composerTargetPill?.toolTip = shownTarget
    }

    static let composerAuthorityRecovery = "The Hub or signed-in account changed. Check Hub access in Settings. Your draft is preserved."

    private func composerAvailabilityError(at now: Date) -> String? {
        guard let draft = composerState.draft else { return nil }
        if composerAttempts.awaitingAuthority.contains(draft.hub) { return Self.composerAuthorityRecovery }
        guard let hub = hubs.first(where: { $0.name == draft.hub && $0.enabled }) else {
            return "This draft’s Hub is no longer available. Your draft is preserved."
        }
        guard draft.authority?.sharesChannelAuthority(with: hub) == true else {
            return Self.composerAuthorityRecovery
        }
        switch draft.intent.publication {
        case .accepted: return "Message accepted. Edit the draft to send a new message."
        case .unresolved(_, let since) where pendingComposer == nil:
            guard since <= now, now < since.addingTimeInterval(ComposerDraft.Intent.protectionWindow) else {
                return "Retry protection expired. \(Self.unknownSendRisk) Edit the draft to send a new message."
            }
            guard supportsComposerReconciliation, hub.authority_epoch != nil, hub.authenticatedPrincipal != nil else {
                return "Send outcome unknown. This daemon cannot verify it. \(Self.unknownSendRisk) Edit the draft to send a new message."
            }
        default: break
        }
        if hub.readiness.requiresAuthentication { return "Restore access to this Hub to send. Your draft is preserved." }
        if hub.readiness != .connected { return "Reconnect to this Hub to send. Your draft is preserved." }
        return nil
    }

    private static let unknownSendRisk = "Sending again may duplicate the message. Check Activity, but not seeing the message there does not prove it was not sent."

    func composerDraftEdited() {
        guard let draft = composerState.draft else { return }
        let editor = composerInputField?.currentEditor() as? NSTextView
        guard editor?.hasMarkedText() != true else { return }
        let text = composerDraftText
        if text.utf8.elementsEqual(draft.intent.text.utf8) {
            if case .accepted = draft.intent.publication {
                let focused = directoryPanel?.firstResponder
                closeComposer(restoringFocus: focused === editor || focused === composerInputField || focused === composerSendButton)
            }
            return
        }
        composerExpiryTimer?.invalidate()
        composerState.draft?.intent = .init(text: text)
        composerState.draft?.error = ""
    }

    func closeComposer(restoringFocus: Bool = true) {
        // Keep the entire pending-send snapshot until its result, even after Cancel.
        composerExpiryTimer?.invalidate()
        composerState = .closed
        composerInputField?.stringValue = ""
        layoutComposer()
        refreshMessageReader()
        updateDirectoryShortcuts()
        updateDirectoryWarnings()
        guard restoringFocus else { return }
        if activeDirectoryMode == .activity, workspaceView?.reading != true || workspaceView?.compact == false {
            directoryPanel?.makeFirstResponder(directoryTableView)
        } else { directoryPanel?.makeFirstResponder(nil) }
        updateDirectoryShortcuts()
    }

    var hasUnsavedComposerText: Bool {
        pendingComposer != nil || composerState.draft?.intent.isUnresolved == true || !composerDraftText.isEmpty ||
            (composerInputField?.currentEditor() as? NSTextInputClient)?.hasMarkedText() == true
    }

    func submitComposer() {
        guard !activityClearConfirm, !draftEditFenceActive, pendingComposer == nil,
              (composerInputField?.currentEditor() as? NSTextInputClient)?.hasMarkedText() != true else { return }
        composerDraftEdited()
        let now = composerNow()
        guard var submission = composerState.draft, let authority = submission.authority, composerAvailabilityError(at: now) == nil else {
            layoutComposer()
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
            "idempotency_key": submission.intent.key
        ]
        if !submission.hub.isEmpty { action["hub"] = submission.hub }
        // Older daemons project Hub identity but reject both composer-only arguments.
        if supportsComposerReconciliation, let epoch = authority.authority_epoch, let principal = authority.authenticatedPrincipal {
            action["expected_authority"] = ["epoch": epoch, "endpoint": authority.resolvedEndpoint,
                                            "auth_mode": authority.auth_mode, "principal_id": principal] as [String: Any]
            if submission.intent.isUnresolved { action["reconcile_only"] = true }
        }
        var replyAck: PendingComposerSend.ReplyAck?
        if let reply = submission.replyIdentity, !reply.signalID.isEmpty {
            let current = activityAllItems.first { $0.activityIdentity == reply }
            if let current, !Self.sameReplyTarget(current.replyTarget, submission.target, in: reply.hub) {
                setComposerStatus("This message’s reply route is no longer available. Your draft is preserved.")
                return
            }
            if submission.acknowledgeReply, let current, current.isUnreadHuman {
                replyAck = .init(identity: reply, listenerID: current.listener_id, target: submission.target)
            }
            action["in_reply_to"] = reply.hub.isEmpty ? reply.signalID : "\(reply.hub):\(reply.signalID)"
        }
        guard let data = try? JSONSerialization.data(withJSONObject: action, options: [.sortedKeys]), data.count <= 1_048_576 else {
            setComposerStatus("Message is too large to send")
            return
        }
        let owner = bannerOwner(surface: .directory, op: "send_signal", hub: submission.hub,
                                requestID: requestId, inlineTarget: .directoryAction)
        switch submission.intent.publication {
        case .accepted: return
        case .unresolved(let requests, let since):
            submission.intent.publication = .unresolved(requests: requests.union([requestId]), since: since)
        case .fresh:
            submission.intent.publication = .unresolved(requests: [requestId], since: now)
            // The timer refreshes idle controls. Admission always checks the clock independently.
            let timer = Timer(timeInterval: ComposerDraft.Intent.protectionWindow, repeats: false) { [weak self] _ in
                self?.layoutComposer()
                self?.updateDirectoryWarnings()
            }
            composerExpiryTimer = timer
            RunLoop.main.add(timer, forMode: .common)
        }
        composerState.draft = submission
        pendingComposer = PendingComposerSend(intent: submission.intent, owner: owner, replyAck: replyAck,
                                             authority: authority, scopeRevision: workspaceNavigation.scopeRevision)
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
        let choices: [(DirectoryHarnessSelection, String)] = [(.all, "All Types"), (.human, "People")]
            + signature.map { (.plugin($0.id), $0.display_name) }
        let items = choices.map { InventoryPicker.Choice($0.controlID, $1) }
        if let picker = facetBar.subviews.first(where: { $0.identifier?.rawValue == "directory_type_picker" }) as? InventoryPicker {
            picker.replaceChoices(items, selected: directoryHarnessFilter.controlID)
        } else {
            let picker = InventoryPicker(frame: NSRect(x: separator.frame.maxX + 6, y: 4, width: 200, height: 24),
                id: "directory_type_picker", label: "Directory Type", choices: items, selected: directoryHarnessFilter.controlID) { [weak self] id in
                guard let self else { return }
                let selection: DirectoryHarnessSelection
                switch id {
                case DirectoryHarnessSelection.all.controlID: selection = .all
                case DirectoryHarnessSelection.human.controlID: selection = .human
                default:
                    guard let provider = lastDirectoryFacetSignature?.first(where: {
                        DirectoryHarnessSelection.plugin($0.id).controlID == id
                    }) else { return }
                    selection = .plugin(provider.id)
                }
                guard directoryHarnessFilter != selection else { return }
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

    private var matchesCurrentProjection: Bool {
        if activeDirectoryMode == .activity { return matchesActivityProjection }
        return matchesDirectoryProjection
    }

    func updateDirectoryFacetStyles() {
        guard directoryVisible || renderingForInspection else { directoryDirty = true; return }
        updateDirectoryShortcuts()
        for (id, intent) in [("activity_mark_all_read", ActivityBulkIntent.markRead), ("activity_clear", .clearHistory)] {
            let control = directoryFacetControls[id]
            control?.isEnabled = activityBulkCount(intent) > 0
            let compatible = activityProjection.protectedBulk?.supported == true
            let tip = compatible ? intent.title : "\(intent.title) requires a newer Cito daemon. Individual message actions remain available."
            control?.toolTip = tip
            control?.setAccessibilityLabel(tip)
        }
        let isActivity = activeDirectoryMode == .activity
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
            picker.select(picker.itemArray.first { $0.identifier?.rawValue == directoryHarnessFilter.controlID })
            picker.scrollReceiver = directoryScrollView
        }
        if let hub = bar.subviews.first(where: { $0.identifier?.rawValue == "directory_hub_picker" }) as? InventoryPicker {
            let names = enabledDirectoryHubs
            hub.isHidden = names.count <= 1
            hub.replaceChoices([.init("", "All Hubs")] + names.map { .init($0, $0) }, selected: directoryHub)
        }
        directoryFacetControls["activity_mark_all_read"]?.isHidden = !isActivity
        directoryFacetControls["activity_clear"]?.isHidden = !isActivity
        layoutComposer()
        layoutWorkspaceChrome()
        refreshMessageReader()
    }

    private func layoutDirectoryEmptyState(_ box: NSView, in bounds: NSRect, bottom: CGFloat, top: CGFloat) {
        let width = min(520, bounds.width)
        let labelWidth = max(0, width - 40)
        var y: CGFloat = 18
        // Mount order is heading, detail, recovery. Lay out from the bottom
        // so rewrapping text never pushes the recovery control out of reach.
        for child in box.subviews.reversed() {
            if let field = child as? NSTextField {
                let height = max(22, field.measuredHeight(forWidth: labelWidth))
                field.frame = NSRect(x: 20, y: y, width: labelWidth, height: height)
            } else {
                let buttonWidth = min(188, labelWidth)
                child.frame = NSRect(x: (width - buttonWidth) / 2, y: y, width: buttonWidth, height: 26)
            }
            y = child.frame.maxY + 10
        }
        let height = max(140, y + 8)
        box.frame = NSRect(x: bounds.midX - width / 2, y: bottom + max(0, (top - bottom - height) / 2),
                           width: width, height: height)
    }

    func updateDirectoryEmptyState() {
        guard let root = workspaceView else { return }
        updateDirectoryActionAvailability()
        root.subviews.first { $0.identifier?.rawValue == "directory_empty_state" }?.removeFromSuperview()
        let empty = activeDirectoryMode == .directory
            ? directoryFilteredPeers.isEmpty && localCandidates.isEmpty : activityFilteredItems.isEmpty
        let box = NSView()
        box.identifier = NSUserInterfaceItemIdentifier("directory_empty_state")
        box.isHidden = !empty
        root.addSubview(box)
        defer {
            layoutDirectoryEmptyState(box, in: root.bounds, bottom: directoryScrollView?.frame.minY ?? 28,
                                      top: directoryScrollView?.frame.maxY ?? root.bounds.height - 78)
        }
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
                                        .zero, size: 15, weight: .semibold)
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
        let heading = textLabel(title, .zero, size: 15, weight: .semibold,
                                color: unavailable?.readiness.color ?? .labelColor)
        let detail = textLabel(subtitle, .zero, size: 12, color: CitoPalette.secondaryText)
        detail.identifier = NSUserInterfaceItemIdentifier("directory_empty_detail")
        heading.identifier = NSUserInterfaceItemIdentifier("directory_empty_heading")
        heading.alignment = .center; detail.alignment = .center
        detail.maximumNumberOfLines = 2
        detail.lineBreakMode = .byWordWrapping
        detail.toolTip = subtitle
        box.addSubview(heading); box.addSubview(detail)
        let frame = NSRect(x: 0, y: 0, width: 188, height: 26)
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
            items.firstIndex { $0.activityIdentity == previous.activityIdentity }
        } ?? (items.isEmpty ? 0 : min(max(0, directorySelectedIndex), items.count - 1))
        let current = items.indices.contains(directorySelectedIndex) ? items[directorySelectedIndex] : nil
        let selectionChanged = selected?.activityIdentity != current?.activityIdentity
        let enteringActivity = mountedDirectoryMode != .activity
        let bodyChanged = if let selected, let current {
            selected.message_truncated != current.message_truncated || !selected.message.utf8.elementsEqual(current.message.utf8)
        } else { false }
        activityFilteredItems = items
        if selectionChanged || enteringActivity || bodyChanged {
            resetActivityTransfer()
            if selectionChanged { exitActivityReader() }
        }
        directoryDirty = false
        updateDirectoryEmptyState()
        let shown = activityFilteredItems.count
        let count = serverActivityHub == directoryHub ? max(shown, activityTotal ?? shown) : 0
        let unread = serverActivityHub == directoryHub ? activityUnreadCount : 0
        directorySummaryLabel?.stringValue = "\(count) message\(count == 1 ? "" : "s") · \(unread) unread"
        updateTableRows(from: previous, to: activityFilteredItems, id: { $0.activityIdentity },
            selectedRow: selectedDirectoryTableRow, revealSelection: mountedDirectoryMode == activeDirectoryMode && selectionChanged, offset: viewport.offset,
            anchorIndex: anchor.flatMap { previous in items.firstIndex { $0.activityIdentity == previous.activityIdentity } }, deltaY: viewport.deltaY)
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
        layoutComposer()
        updateDirectoryModePills()
        rebuildDirectoryFacetBar()
        updateDirectoryWarnings()
        if activeDirectoryMode == .activity { renderActivityRows() }
        else { renderDirectoryRows(resetViewport: resetDirectoryViewport) }
        refreshDirectoryRenameSheet()
    }

    #if CITO_HEADLESS_ORACLE
    func openDirectoryPanel(mode: String, session: DirectorySessionMode) {
        guard let mode = DirectoryMode(rawValue: mode) else { return }
        openDirectoryPanel(mode: mode, session: session)
    }
    #endif

    func focusDirectorySearch() {
        // An explicit refocus targets an existing workspace, not a newly
        // opened external picker. Keep that workspace open after copying.
        previousFrontmostApp = nil
        guard !activityClearConfirm, (directoryPanel?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true else { return }
        exitActivityReader()
        (directorySearchField as? DirectorySearchField)?.focusForSearch()
        layoutWorkspaceChrome()
    }

    func openDirectoryPanel(mode: DirectoryMode = .directory, session: DirectorySessionMode = .standard) {
        directorySessionMode = session
        if session == .standard { previousFrontmostApp = nil }
        ensureDirectoryPanel()
        if !directoryVisible || activeDirectoryMode != mode {
            prepareDirectoryMode(mode)
            dismissActivityBulkConfirmation()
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
        dismissDirectorySheet()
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
        let candidatesByHub = Dictionary(grouping: localCandidates, by: \.hub)
        var rows: [DirectoryRow] = []
        if !directoryFilteredPeers.isEmpty || !localCandidates.isEmpty {
            let networkSection = directoryFilteredPeers.isEmpty ? "network-empty" : "network"
            rows.append(.sectionHeader(id: networkSection, title: "In Network"))
            rows += directoryFilteredPeers.map(DirectoryRow.peer)
            if !localCandidates.isEmpty {
                if directoryHub.isEmpty && enabledDirectoryHubs.count > 1 {
                    for hub in candidatesByHub.keys.sorted() {
                        rows.append(.sectionHeader(id: "local:\(hub)", title: "Available on This Mac · \(hub)"))
                        rows += (candidatesByHub[hub] ?? []).map(DirectoryRow.candidate)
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
        if selectionChanged { listenAndCompose = nil; removeAddressFallback() }
        directoryDirty = false
        updateDirectoryEmptyState()
        let matched = serverDirectoryHub == directoryHub ? directoryMatchedCount : 0
        let online = serverDirectoryHub == directoryHub ? scopedDirectoryOnlineCount : 0
        // Older daemons omit the total. Their row count is exact only below the per-Hub cap.
        let uncappedCount = candidatesByHub.values.allSatisfy { $0.count < 50 } ? localCandidates.count : 0
        let localCount = serverDirectoryHub == directoryHub ? localCandidateTotal ?? uncappedCount : 0
        let local = localCount > 0 ? " · \(localCount) on this Mac" : ""
        directorySummaryLabel?.stringValue = "\(directoryFilteredPeers.count) shown · \(matched) matched · \(online) online\(local)"
        // An invalidated mount has no viewport. Keep the surviving selection,
        // but restore the top instead of scrolling past the section header.
        updateTableRows(from: canDiff ? previous : nil, to: rows, id: \.id, selectedRow: selectedDirectoryTableRow,
            revealSelection: !resetViewport && mountedDirectoryMode == activeDirectoryMode && selectionChanged, offset: viewport.offset,
            anchorIndex: anchor.flatMap { id in rows.firstIndex { $0.id == id } }, deltaY: viewport.deltaY)
        updateDirectoryShortcuts()
        updateDirectorySelectionActions()
    }

    var canDeleteActivity: Bool {
        canMarkActivityRead && activitySnapshot != nil
    }

    func deleteActivity(_ item: ActivityItem, from invoker: NSView? = nil) {
        guard directoryVisible, canDeleteActivity, let current = selectedActivity,
              current.activityIdentity == item.activityIdentity, let snapshot = activitySnapshot else { return }
        let action: [String: Any] = ["op":"clear_activity_history", "hub":current.hub,
            "signal_id":current.signal_id, "activity_snapshot":snapshot]
        guard current.isUnreadHuman else { emit(action, from: .directory); return }
        guard let window = directoryPanel else { return }
        let visit = directoryVisitGeneration
        let revision = workspaceNavigation.scopeRevision
        let alert = makeConfirmationAlert(title: "Remove unread message?",
            detail: "Remove this message from local history and mark it read across devices on \(current.hub).",
            confirm: "Remove and Mark Read", destructive: true)
        presentConfirmationSheet(alert, over: window, from: invoker) { [weak self] confirmed in
            guard let self else { return }
            // A projection received under the sheet may have disabled the reader actions.
            self.refreshMessageReader()
            guard confirmed else { return }
            guard self.directoryVisible, self.canDeleteActivity, self.directoryVisitGeneration == visit,
                  self.workspaceNavigation.scopeRevision == revision, self.activitySnapshot == snapshot,
                  self.selectedActivity?.activityIdentity == current.activityIdentity,
                  self.selectedActivity?.isUnreadHuman == true else {
                self.settleDirectoryAction("The message changed. Review it and try again.")
                return
            }
            self.emit(action, from: .directory)
        }
    }

    func handleDirectorySearchReturn(shift: Bool) {
        let editor = directorySearchField?.currentEditor() as? NSTextView
        guard directoryVisible, !activityClearConfirm, composerState.draft == nil, matchesCurrentProjection,
              editor?.hasMarkedText() != true, (directoryPanel?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true,
              (editor?.string ?? directorySearchField?.stringValue ?? directoryQuery).utf8.elementsEqual(directoryQuery.utf8) else { return }
        if activeDirectoryMode == .activity {
            if !shift, let row = selectedDirectoryTableRow { openActivitySelection(row, editing: true) }
            return
        }
        switch selectedDirectoryResult {
        case .peer(let peer) where shift:
            messageAction(for: peer)?()
        case .peer(let peer):
            directoryTableView?.scrollRowToVisible(directorySelectedIndex)
            let control = workspaceView?.selectionActions.subviews.first { $0.identifier?.rawValue == "copy_dir:\(peer.scoped_id)" } as? MenuControl
            guard copyPeer(peer, control: control) else { return }
            if directorySessionMode == .quickSelect, let previous = previousFrontmostApp {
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
        guard !activityClearConfirm else { return }
        guard allowPanelKey(key, in: directoryPanel), !handleTextEditShortcut(key, in: directoryPanel) else { return }
        if (key == "up" || key == "down"), let editor = composerInputField?.currentEditor(),
           directoryPanel?.firstResponder === editor { return }
        let searchFocused = directoryFocusIs(directorySearchField)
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
            if let focused = focusedDirectoryButton {
                if focused.isEnabled { focused.performClick(nil) }
                return
            }
            if composerState.draft != nil, directoryFocusIs(composerInputField) {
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
            if hasDirectorySearch && (searchFocused || composerState.draft == nil) {
                directorySearchField?.stringValue = ""
                if let editor = directorySearchField?.currentEditor() as? NSTextView, !editor.string.isEmpty {
                    editor.insertText("", replacementRange: NSRange(location: 0, length: editor.string.utf16.count))
                }
                if !directoryQuery.isEmpty { updateDirectoryQuery("") }
                else { updateDirectoryShortcuts() }
                return
            }
            if composerState.draft != nil {
                requestComposerDiscard()
                return
            }
            if showingCompactReader {
                backToActivityList()
            } else { closeDirectoryPanel() }
        default:
            break
        }
    }

    @discardableResult
    func copyPeer(_ peer: RemotePeer, control: MenuControl?) -> Bool {
        let address = peer.directoryCopyAddress
        guard !address.isEmpty else { return false }
        guard copyText(address, control: control, key: peer.copyFeedbackKey) else {
            showAddressFallback(address)
            return false
        }
        if workspaceView?.selectionActions.subviews.contains(where: { $0.identifier?.rawValue == "directory_copy_fallback" }) == true {
            removeAddressFallback()
            clearDirectoryActionError()
        }
        recordDirectoryReference(scopedID: peer.scoped_id)
        return true
    }

    private func setReaderCopyHelp(_ message: String?, for item: ActivityItem) {
        let button = workspaceView?.reader.copyButton(for: item.activityIdentity)
        button?.toolTip = message ?? "Copy message"
        button?.setAccessibilityHelp(message)
    }

    func copyReaderText(_ text: String, for item: ActivityItem) {
        let control = workspaceView?.reader.copyButton(for: item.activityIdentity)
        if !copyText(text, control: control, key: item.copyFeedbackKey) {
            let message = "Could not copy the message. Select and copy it in the reader."
            setReaderCopyHelp(message, for: item)
            settleDirectoryAction(message)
        } else { setReaderCopyHelp(nil, for: item) }
        refreshMessageReader()
    }

    func copyActivity(_ item: ActivityItem) {
        guard !activityClearConfirm, selectedActivity?.activityIdentity == item.activityIdentity, matchesActivityProjection,
              pendingMessageCopy == nil else { return }
        setReaderCopyHelp(nil, for: item)
        if item.message_truncated != true {
            directoryActionOwner = nil
            clearDirectoryActionError()
            copyReaderText(item.message, for: item)
            return
        }
        guard matchesActivityProjection, let snapshot = activitySnapshot else { return }
        let request = UUID().uuidString
        pendingMessageCopy = .init(requestId: request, identity: item.activityIdentity, changeCount: appPasteboard.changeCount)
        emit(["op":"copy_activity_message", "request_id":request, "hub":item.hub, "signal_id":item.signal_id, "activity_snapshot":snapshot], from: .directory)
        refreshMessageReader()
    }
    func requestActivityBody(_ item: ActivityItem) {
        guard directoryVisible, item.message_truncated == true, activityBody?.identity != item.activityIdentity,
              selectedActivity?.activityIdentity == item.activityIdentity, matchesActivityProjection,
              !activityClearConfirm, let snapshot = activitySnapshot else { return }
        let request = UUID().uuidString
        activityBody = .pending(identity: item.activityIdentity, request: request)
        emit(["op":"read_activity_message", "hub":item.hub, "signal_id":item.signal_id, "request_id":request, "activity_snapshot":snapshot], from: .directory)
    }

    var canMarkActivityRead: Bool {
        activeDirectoryMode == .activity && matchesActivityProjection && !activityClearConfirm
    }

    func markActivityRead(_ item: ActivityItem) {
        guard canMarkActivityRead, let current = selectedActivity, current.activityIdentity == item.activityIdentity,
              current.isUnreadHuman else { return }
        emit(["op":"ack_signals", "hub":item.hub, "signal_id":item.signal_id], from: .directory)
    }

    func presentedActivity(_ item: ActivityItem) -> ActivityItem {
        guard item.message_truncated == true, case let .expanded(identity, message) = activityBody,
              identity == item.activityIdentity else { return item }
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
        !activityClearConfirm && (activeDirectoryMode == .activity || directoryRow(at: row)?.isSection == false)
    }

    func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat {
        if activeDirectoryMode == .directory { return directoryRow(at: row)?.isSection == true ? 24 : 52 }
        return 52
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
                    guard let self, self.directoryActionsAvailable, self.localCandidates.contains(candidate),
                          let current = self.blockedDirectoryRoute(for: candidate) else { return false }
                    return (current.recovery ?? .hubSettings) == recovery
                }
            }
            let cell = DirectoryCandidateCellView(candidate, visual: resolveHarnessVisual(candidate.harness, harnesses: harnessMap), width: width,
                blockedRoute: blocked, recoveryControl: recoveryControl,
                onListen: { [weak self] in self?.listenFromDirectoryRow(candidate) },
                onCopy: { [weak self] command, control in
                    guard let self, self.directoryActionsAvailable, self.localCandidates.contains(candidate),
                          self.blockedDirectoryRoute(for: candidate) == nil else { return }
                    self.copyText(command, control: control)
                })
            updateDirectoryCandidateAction(cell, candidate: candidate)
            return cell
        default: break
        }
        if activeDirectoryMode == .activity {
            guard activityFilteredItems.indices.contains(row) else { return nil }
            let item = activityFilteredItems[row]
            let cell = tableView.makeView(withIdentifier: DirectoryActivityCellView.reuseID, owner: self) as? DirectoryActivityCellView
                ?? DirectoryActivityCellView(frame: NSRect(x: 0, y: 0, width: width, height: 52))
            cell.configure(with: item, harnesses: harnessMap)
            return cell
        }
        guard case .peer(let peer) = result else { return nil }
        let cell = tableView.makeView(withIdentifier: DirectoryNetworkPeerCellView.reuseID, owner: self) as? DirectoryNetworkPeerCellView
            ?? DirectoryNetworkPeerCellView(frame: NSRect(x: 0, y: 0, width: width, height: 52))
        // Resolve the menu on demand so a mounted cell never caches earlier Hub policy.
        cell.configure(with: peer, harnesses: harnessMap, showHub: showDirectoryRowHub) { [weak self] in
            self?.sessionMenu(for: peer)
        }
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
            let notice = textLabel("", NSRect(x: start, y: 3, width: max(0, width - start - 16), height: 18),
                                   size: 11, color: CitoPalette.secondaryText)
            notice.autoresizingMask = [.width]
            cell.addSubview(notice)
            updateDirectoryNetworkNotice(in: cell)
        } else {
            label.autoresizingMask = [.width]
        }
        return cell
    }

    private func updateDirectoryNetworkNotice(in cell: NSView) {
        guard let notice = cell.subviews.last as? NSTextField else { return }
        let incomplete = (serverDirectoryHub == directoryHub && !directoryWarnings.isEmpty) || hubs.contains {
            $0.enabled && (directoryHub.isEmpty || directoryHub == $0.name) && $0.readiness != .connected
        }
        let title = incomplete ? "Network results may be incomplete" : "No network matches"
        notice.stringValue = title
        notice.toolTip = title
        notice.identifier = NSUserInterfaceItemIdentifier(incomplete ? "dir_section:network_incomplete" : "dir_section:no_network_matches")
    }

    private func listenFromDirectoryRow(_ candidate: DirectoryCandidate) {
        guard canListenToDirectoryCandidate(candidate), let table = directoryTableView,
              let row = directoryRows.firstIndex(of: .candidate(candidate)) else { return }
        table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        listenToCandidate(candidate, compose: false)
    }

    private func sessionMenu(for peer: RemotePeer) -> NSMenu? {
        guard directoryActionsAvailable, let name = peer.hub,
              let hub = hubs.first(where: { $0.name == name && $0.enabled }), peer.is_self_principal == true else { return nil }
        let revision = workspaceNavigation.scopeRevision
        let visit = directoryVisitGeneration
        let menu = NSMenu()
        func add(_ title: String, canUse: @escaping (RemotePeer, Hub) -> Bool, run: @escaping (Companion, RemotePeer) -> Void) {
            guard canUse(peer, hub) else { return }
            let item = ActionMenuItem(title: title, action: #selector(ActionMenuItem.choose), keyEquivalent: "")
            item.target = item
            item.selected = { [weak self] in
                guard let self, self.directoryActionsAvailable, self.workspaceNavigation.scopeRevision == revision,
                      self.directoryVisitGeneration == visit,
                      let current = self.directoryFilteredPeers.first(where: {
                          $0.scoped_id == peer.scoped_id && $0.listener_id == peer.listener_id && $0.hub == name
                      }),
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
                $1.readiness == .connected && $0.scope == peer.scope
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

    private func canCommitDirectoryRename(_ rename: DirectoryRenameSheet) -> Bool {
        let hub = rename.authority.name
        return directoryVisible && activeDirectoryMode == .directory && !draftEditFenceActive &&
            (directoryHub.isEmpty || directoryHub == hub) && serverDirectoryHub == directoryHub &&
            rename.authority.sharesChannelAuthority(with: hubs.first { $0.name == hub && $0.enabled }) &&
            directoryFilteredPeers.contains {
                $0.hub == hub && $0.scoped_id == rename.peer.scoped_id && $0.listener_id == rename.peer.listener_id &&
                    $0.harness == rename.peer.harness && $0.session_id == rename.peer.session_id &&
                    $0.can_rename == true && $0.is_self_principal == true
            }
    }

    func refreshDirectoryRenameSheet() {
        guard let rename = directoryRenameSheet else { return }
        let enabled = canCommitDirectoryRename(rename)
        let prompt: String
        if draftEditFenceActive { prompt = "Rename is unavailable while Cito prepares to restart." }
        else if enabled { prompt = rename.validationError ?? "Enter a title with 1 to 128 characters." }
        else { prompt = "Rename is unavailable for this session. Copy your title or cancel to discard it." }
        if rename.alert.informativeText != prompt {
            rename.alert.informativeText = prompt
            rename.alert.layout()
        }
        rename.alert.buttons[0].isEnabled = enabled
    }

    private func renameDirectorySession(_ peer: RemotePeer, on hub: Hub) {
        guard !draftEditFenceActive, let window = directoryPanel, window.attachedSheet == nil,
              directoryRenameSheet == nil, peer.session_id != nil else { return }
        #if CITO_HEADLESS_ORACLE
        guard testWorkspaceSheet == nil else { return }
        #endif
        let alert = NSAlert()
        alert.messageText = "Rename session"
        alert.addButton(withTitle: "Rename").identifier = NSUserInterfaceItemIdentifier("directory_rename_commit")
        alert.addButton(withTitle: "Cancel").identifier = NSUserInterfaceItemIdentifier("directory_rename_cancel")
        let input = EntryField(string: peer.title)
        input.identifier = NSUserInterfaceItemIdentifier("directory_rename_title")
        input.delegate = self
        input.focusRingType = .none
        input.frame = NSRect(x: 0, y: 0, width: 270, height: 24)
        input.cell?.usesSingleLineMode = true
        input.setAccessibilityLabel("Conversation title")
        alert.accessoryView = input
        alert.window.initialFirstResponder = input
        directoryRenameSheet = .init(alert: alert, input: input, authority: hub, peer: peer)
        presentDirectoryRenameSheet(alert, for: window)
    }

    private func presentDirectoryRenameSheet(_ alert: NSAlert, for window: NSWindow) {
        refreshDirectoryRenameSheet()
        let finish: (NSApplication.ModalResponse) -> Void = { [weak self, weak alert] response in
            guard let self, let alert, let rename = self.directoryRenameSheet, rename.alert === alert else { return }
            guard response == .alertFirstButtonReturn else { self.directoryRenameSheet = nil; return }
            if self.canCommitDirectoryRename(rename), let session = rename.peer.session_id {
                let title = rename.input.currentEditor()?.string ?? rename.input.stringValue
                if !title.trimmedWhitespace.isEmpty, title.unicodeScalars.count <= 128 {
                    self.directoryRenameSheet = nil
                    self.emit(["op":"rename_session", "hub":rename.authority.name, "harness":rename.peer.harness, "session_id":session, "title":title], from: .directory)
                    return
                }
                let error = "Title must contain 1 to 128 characters."
                self.directoryRenameSheet?.validationError = error
            }
            // Re-present the editor with sheet-local validation or authority feedback.
            if let window = self.directoryPanel { self.presentDirectoryRenameSheet(alert, for: window) }
        }
        #if CITO_HEADLESS_ORACLE
        if headless { presentOffscreenWorkspaceSheet(alert, finish: finish); return }
        #endif
        alert.beginSheetModal(for: window, completionHandler: finish)
    }

    private func messageAction(for peer: RemotePeer) -> (() -> Void)? {
        guard peer.harness != "human" || peer.is_self_principal != true else { return nil }
        return { [weak self] in
            self?.openComposer(target: peer.scoped_id, hub: peer.hub ?? "", displayTarget: peer.display_address)
        }
    }

    private func resetActivityTransfer() {
        if let copy = pendingMessageCopy, copy.requestId == latestDirectoryActionRequestId { directoryActionOwner = nil }
        pendingMessageCopy = nil
        activityBody = nil
    }

    func tableViewSelectionDidChange(_ notification: Notification) {
        guard !restoringDirectorySelection,
              let table = notification.object as? NSTableView, table === directoryTableView else { return }
        let row = table.selectedRow
        guard row >= 0, row != directorySelectedIndex, self.tableView(table, shouldSelectRow: row) else { return }
        directorySelectedIndex = row
        listenAndCompose = nil
        removeAddressFallback()
        if activeDirectoryMode == .activity {
            resetActivityTransfer()
            exitActivityReader()
        }
        updateDirectoryFacetStyles()
        updateDirectorySelectionActions()
    }

    func replyToActivity(_ item: ActivityItem) {
        guard activeDirectoryMode == .activity, matchesActivityProjection, !activityClearConfirm,
              selectedActivity?.activityIdentity == item.activityIdentity, let target = item.replyTarget else { return }
        workspaceView?.reading = true
        openComposer(target: target, hub: item.hub, replySignalId: item.signal_id, displayTarget: item.from_display_address,
                     acknowledgeReply: item.isUnreadHuman)
    }
}
