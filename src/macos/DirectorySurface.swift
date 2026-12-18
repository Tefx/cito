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
                    a.action_authority == b.action_authority && a.sharesChannelAuthority(with: b)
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
        listenAndCompose = nil
        removeAddressFallback()
        resetActivitySelection()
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
        guard directoryActionOwner?.op != "read_activity_message", directoryActionOwner?.op != "copy_activity_message" else { return }
        directoryActionNotice = nil
        updateDirectoryWarnings()
    }

    func showDirectoryActionError(_ message: String) {
        directoryActionNotice = .init(message)
        updateDirectoryWarnings()
    }

    enum DirectoryActionOutcome { case committed, rejected, timedOut }

    func settleDirectoryAction(request: String, operation: String?, outcome: DirectoryActionOutcome, message: String?) -> Bool {
        // A later copy or read may own the banner without settling an earlier delete.
        let owner = request == latestDirectoryActionRequestId ? directoryActionOwner : nil
        let bulk = request == pendingBulkActivityRequest
        let deletion = pendingActivityDeletions[request]
        guard let expected = owner?.op ?? deletion?.target.operation ?? (bulk ? ActivityBulkIntent.markRead.operation : nil),
              operation == nil || operation == expected else { return false }
        if deletion != nil {
            switch outcome {
            case .timedOut:
                pendingActivityDeletions[request]?.phase = .awaitingRefresh(minQuerySeq: directoryQueryAttempt.nextQuerySeq)
            case .committed, .rejected:
                // Retire the pre-commit snapshot before any repaint can fetch a removed row.
                if outcome == .committed { activitySnapshot = nil }
                pendingActivityDeletions.removeValue(forKey: request)
            }
        }
        if bulk, outcome != .timedOut { pendingBulkActivityRequest = nil }
        if let owner {
            if outcome != .timedOut { directoryActionOwner = nil }
            if owner.op == "read_activity_message" || owner.op == "copy_activity_message" {
                if let item = selectedActivity { workspaceView?.reader.setTransferNotice(message, for: item.activityIdentity) }
                refreshMessageReader()
            } else {
                directoryActionNotice = message.map { .init($0, owner: owner, advisory: outcome == .committed) }
                updateDirectoryWarnings()
            }
        }
        if deletion != nil, outcome == .rejected {
            loadVisibleActivityBody()
        } else if deletion != nil || bulk {
            if deletion != nil, outcome == .committed { updateDirectoryFacetStyles() }
            if directoryVisible, activeDirectoryMode == .activity { queryDirectory() }
            else { directoryDirty = true }
        }
        return true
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
        if activeDirectoryMode == .activity {
            if let bulk = directoryFacetControls["activity_list_actions"] { updateActivityBulkMenu(bulk) }
            refreshMessageReader()
        }
        return true
    }

    func invalidateDirectoryAuthority(_ hub: String) {
        let watched = directoryWatch.includes(hub)
        // Fence the open draft even if live Hub metadata has not caught up to Settings.
        if composerState.draft?.hub == hub {
            composerState.draft?.authority = nil
            layoutComposer()
        }
        func belongs(_ peer: RemotePeer) -> Bool { peer.hub == hub || (peer.hub == nil && peer.scoped_id.hasPrefix(hub + ":")) }
        for peer in directoryAllPeers where belongs(peer) { feedback.expire(peer.copyFeedbackKey) }
        for item in activityAllItems where item.hub == hub { feedback.expire(item.copyFeedbackKey) }
        directoryAllPeers.removeAll(where: belongs)
        directoryFilteredPeers.removeAll(where: belongs)
        refreshDirectoryRenameSheet()
        activityAllItems.removeAll { $0.hub == hub }
        activityFilteredItems.removeAll { $0.hub == hub }
        if watched && (serverDirectoryHub == hub || serverDirectoryHub.isEmpty) {
            directoryProjectionRevision = nil
            directoryMatchedCount = directoryAllPeers.count
            scopedDirectoryOnlineCount = directoryAllPeers.count
            directoryWarnings = []
            directoryWarningKinds = [:]
        }
        if serverActivityHub.isEmpty || serverActivityHub == hub {
            serverActivityFilter = nil
            activitySnapshot = nil
            activityTotal = nil
            activityUnreadCount = activityAllItems.count(where: \.unread)
        }
        guard watched else { return }
        // Unscoped sheets and bulk Activity context still expire across All Hubs.
        // Rename only owns its sheet and the authority of its destination Hub.
        // Bound sheets revalidate after the entire projection and visit reset,
        // so cleanup cannot erase the stale-target notice.
        if directoryRenameSheet == nil && confirmationSheet?.binding == nil { dismissDirectorySheet() }
        directoryViewports.removeAll()
        mountedDirectoryMode = nil // Do not recapture the invalidated mounted viewport.
        directoryDirty = true
        endDirectoryVisit() // Also retires the visit's local candidates and count.
    }

    private var directoryResultsUsable: Bool { directoryActionsAvailable && currentDirectoryQueryNotice == nil }
    var activityResultsUsable: Bool { matchesActivityProjection && currentDirectoryQueryNotice == nil }

    private struct NetworkCoverage {
        var status: DirectoryCoverage.Status
        var failedHubs: [String] = []
        var statuses: Set<DirectoryCoverage.Status> = []
        var detail: String?
    }

    private var networkCoverage: NetworkCoverage? {
        guard activeDirectoryMode == .directory, matchesDirectoryProjection, currentDirectoryQueryNotice == nil else { return nil }
        guard let coverage = directoryCoverage else {
            // Older daemons provide opaque warnings and, optionally, typed kinds keyed by Hub.
            let blocked = hubs.filter { $0.enabled && (directoryHub.isEmpty || $0.name == directoryHub) && $0.readiness.recovery != nil }
            let kinds = Set(directoryWarningKinds.values.compactMap(DirectoryCoverage.Status.init(rawValue:)))
            let statuses = kinds.isEmpty ? Set(blocked.map { $0.readiness.requiresAuthentication ? .auth_required : .unavailable }) : kinds
            return .init(status: directoryWarnings.isEmpty && blocked.isEmpty ? .ok : .partial,
                         failedHubs: blocked.map(\.name), statuses: statuses,
                         detail: directoryWarnings.isEmpty ? nil : directoryWarnings.joined(separator: "\n"))
        }
        switch coverage.scope.constraint {
        case .unknown: return .init(status: .unknown, detail: coverage.outcome.detail)
        case .conflict: return .init(status: .conflict, detail: coverage.outcome.detail)
        case .resolved: break
        }
        let searched = Set(coverage.scope.searched_hubs)
        let byHub = Dictionary(coverage.hubs.map { ($0.hub, $0) }, uniquingKeysWith: { _, last in last })
        let failures = coverage.scope.hubs.compactMap { hub -> DirectoryCoverage.HubOutcome? in
            if let outcome = byHub[hub], outcome.status != .ok { return outcome }
            return searched.contains(hub) ? nil : .init(hub: hub, status: .unknown, detail: nil)
        }
        let details = failures.map { "\($0.hub): \($0.detail ?? "Search coverage could not be verified.")" }
        let status: DirectoryCoverage.Status = failures.isEmpty ? coverage.outcome.status :
            coverage.outcome.status == .ok ? .partial : coverage.outcome.status
        let detail = ([coverage.outcome.detail].compactMap { $0 } + details).joined(separator: "\n")
        return .init(status: status, failedHubs: failures.map(\.hub), statuses: Set(failures.map(\.status)),
                     detail: detail.isEmpty ? nil : detail)
    }

    private func networkTitle(_ coverage: NetworkCoverage) -> String? {
        switch coverage.status {
        case .ok: return nil
        case .unknown: return "The search Hub could not be resolved."
        case .conflict: return "The search Hub conflicts with the selected Hub."
        case .missing_slot: return "The configured Hub has no active connection slot."
        case .auth_required: return "Some Hubs require authentication. Results may be incomplete."
        case .unavailable, .partial:
            if coverage.statuses == [.auth_required] { return "Some Hubs require authentication. Results may be incomplete." }
            if coverage.statuses == [.unavailable] { return "Some Hubs are unavailable. Results may be incomplete." }
            if coverage.statuses.contains(.auth_required) {
                return "Some Hubs are unavailable or require authentication. Results may be incomplete."
            }
            return "Some Hubs could not be searched. Results may be incomplete."
        }
    }

    func layoutWorkspaceChrome(reconcileEmptyState: Bool = true) {
        guard let root = workspaceView, let searchBar = directorySearchField?.superview, let facets = directoryFacetBar else { return }
        let width = root.bounds.width
        directorySearchField?.setEntryPlaceholder(directorySearchPlaceholder)
        searchBar.frame = NSRect(x: 0, y: root.bounds.height - 46, width: width, height: 46)
        searchBar.subviews.first(where: { $0 is SurfaceView })?.frame.size.width = width
        if let track = searchBar.subviews.first(where: { $0 is SegmentBar }), let field = directorySearchField {
            layoutBar(in: searchBar, insetLeft: 78, insetRight: 14, y: 9, height: 28, leading: [track], flexible: field)
        }
        let reading = showingCompactReader
        let hub = facets.subviews.first { $0.identifier?.rawValue == "directory_hub_picker" } as? InventoryPicker
        let trailing: [NSView] = [hub as NSView?, directoryFacetControls["activity_list_actions"]].compactMap { $0 }
        let height: CGFloat = reading ? 0 : Self.facetRowHeight
        facets.isHidden = height == 0
        facets.frame = NSRect(x: 0, y: searchBar.frame.minY - height, width: width, height: height)
        layoutBar(in: facets, insetRight: 16, y: 5, height: 22, spacing: 4, trailing: trailing)
        if let warning = directoryWarningLabel?.superview { warning.frame.size.width = width }
        if let picker = facets.subviews.first(where: { $0.identifier?.rawValue == "directory_type_picker" }) as? InventoryPicker {
            let right = hub.flatMap { $0.isHidden ? nil : $0.frame.minX - 6 } ?? width - 16
            let available = right - picker.frame.minX
            picker.frame.size.width = min(250, max(0, available))
        }
        updateDirectoryShortcuts()
        updateDirectoryWarnings(reconcileEmptyState: reconcileEmptyState)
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
        let actionsVisible = !hasComposer && !activity && actionBar.subviews.count > 1 // title plus at least one action
        actionBar.isHidden = !actionsVisible
        let fallback = actionBar.subviews.first { $0 is DirectoryCopyField }
        let selection = root.selectionTitle
        actionBar.frame = NSRect(x: 0, y: composerTop, width: width, height: actionsVisible ? (fallback == nil ? 36 : 64) : 0)
        if actionsVisible {
            let controls = actionBar.subviews.filter { $0 is MenuControl }
            selection.frame.size.height = selection.measuredIntrinsicHeight
            layoutBar(in: actionBar, insetLeft: CitoMetrics.sectionGap, insetRight: CitoMetrics.sectionGap, y: 6, height: 24,
                      spacing: CitoMetrics.relatedGap, flexible: selection, trailing: controls)
            layoutBar(in: actionBar, insetLeft: 16, insetRight: 16, y: 34, height: 24, flexible: fallback)
        }
        let listBottom = composerX > 0 ? footer : actionBar.frame.maxY
        scroll.isHidden = reading || workspaceListIsEmpty
        root.emptyState.isHidden = !showsWorkspaceEmptyState
        if !root.emptyState.isHidden { layoutDirectoryEmptyState(root.emptyState, in: root.bounds, bottom: listBottom, top: top) }
        scroll.frame = NSRect(x: 0, y: listBottom, width: listWidth, height: max(0, top - listBottom))
        let readerWasHidden = root.reader.isHidden
        root.reader.isHidden = !(reading || split)
        root.reader.back.isHidden = !reading
        root.reader.frame = NSRect(x: readerX, y: composerTop, width: width - readerX, height: max(0, top - composerTop))
        root.reader.layoutReader()
        root.readerDivider.isHidden = !split
        root.readerDivider.frame = NSRect(x: listWidth, y: listBottom, width: 1, height: max(0, top - listBottom))
        if root.reader.isHidden { root.attemptedActivityBody = nil }
        else if readerWasHidden { loadVisibleActivityBody() }
    }

    func updateDirectoryWarnings(reconcileEmptyState: Bool = true) {
        guard directoryVisible || renderingForInspection else { directoryDirty = true; return }
        guard let label = directoryWarningLabel, let warning = label.superview, let scroll = directoryScrollView,
              let retry = warning.subviews.first(where: { $0.identifier?.rawValue == "directory_query_retry" }) else { return }
        let queryNotice = currentDirectoryQueryNotice
        guard let actionLabel = warning.subviews.first(where: { $0.identifier?.rawValue == "directory_action_notice" }) as? NSTextField else { return }
        let network = networkCoverage
        let coverage = queryNotice == nil ? ((directoryCoverage != nil || !directoryWarnings.isEmpty) ? network.flatMap(networkTitle) : nil) :
            "Cannot refresh \(activeDirectoryMode == .activity ? "Activity" : "Directory"). Previous results are stale."
        retry.isHidden = queryNotice == nil
        if let retry = retry as? MenuControl, let request = directoryQueryOwner?.requestID {
            retry.isEnabled = !directoryQueryAttempt.isPending(request)
        }
        let action = directoryActionNotice.flatMap { notice -> Diagnostic? in
            guard let owner = notice.owner else { return notice }
            return owner.scope == .directory(activeDirectoryMode, hub: directoryHub, visit: directoryVisitGeneration) ? notice : nil
        }
        let top = directoryFacetBar?.frame.minY ?? 362
        let bottom = max(28, directoryComposerBar?.isHidden == false ? directoryComposerBar?.frame.maxY ?? 28 : 28)
        var height: CGFloat = 0
        for (field, text, tooltip, color, controls) in [
            (actionLabel, coverage == nil ? nil : action?.message, action?.message,
             action?.advisory == true ? CitoPalette.Status.warning : .danger, [] as [NSView]),
            (label, coverage ?? action?.message, coverage != nil ? queryNotice?.message ?? network?.detail : action?.message,
             (queryNotice != nil || (coverage == nil && action?.advisory == false)) ? CitoPalette.Status.danger : .warning, [retry])
        ] {
            field.isHidden = text == nil
            if let text {
                field.stringValue = text
                field.toolTip = tooltip
                field.textColor = color.textColor
            }
            let available = min(34, max(22, top - bottom - height - 8))
            let details = layoutWorkspaceDiagnostic(field, text: tooltip ?? text ?? "", in: warning,
                                                    y: height, height: available, trailing: controls)
            guard !field.isHidden else { continue }
            let buttons = (controls + [details].compactMap { $0 }).filter { !$0.isHidden }
            let row = max(buttons.isEmpty ? 20 : 22, field.frame.height) + 8
            let shift = (row - available) / 2
            field.frame.origin.y += shift
            for button in buttons { button.frame.origin.y += shift }
            height += row
        }
        warning.isHidden = height == 0
        warning.frame.origin.y = top - height
        warning.frame.size.height = height
        layoutWorkspaceContent(in: scroll, top: warning.frame.minY)
        updateDirectorySummary()
        if reconcileEmptyState {
            updateDirectoryEmptyState()
        }
        refreshDirectoryRenameSheet()
    }

    // Keep the workspace usable even for diagnostics with many lines. The
    // inline label is a summary; the details sheet owns the entire text.
    @discardableResult
    private func layoutWorkspaceDiagnostic(_ field: NSTextField, text: String, in container: NSView,
                                           y: CGFloat, height: CGFloat, trailing: [NSView]) -> MenuControl? {
        let id = (field.identifier?.rawValue ?? "diagnostic") + "_details"
        let existing = container.subviews.first { $0.identifier?.rawValue == id } as? MenuControl
        existing?.isHidden = true
        guard !field.isHidden else { return nil }
        layoutBar(in: container, insetLeft: 16, insetRight: 16, y: y, height: height, flexible: field, trailing: trailing)
        let font = field.font ?? .systemFont(ofSize: 11)
        guard field.measuredHeight(forWidth: field.frame.width) > height ||
              measureWrappedHeight(text, width: field.frame.width, font: font) > height else { return nil }
        let details = existing ?? MenuControl("Details…", frame: NSRect(x: 0, y: 0, width: 0, height: 22))
        if existing == nil {
            details.identifier = NSUserInterfaceItemIdentifier(id)
            container.addSubview(details)
        }
        details.isHidden = false
        details.pressed = { [weak self] in self?.showWorkspaceText(title: "Diagnostic Details", text: text) }
        layoutBar(in: container, insetLeft: 16, insetRight: 16, y: y, height: height, flexible: field, trailing: [details] + trailing)
        if field.measuredHeight(forWidth: field.frame.width) > height {
            let firstLine = field.stringValue.singleLineActivityText
            field.stringValue = measureWrappedHeight(firstLine, width: field.frame.width, font: font) <= height ? firstLine :
                "Open Details for the full diagnostic."
            layoutBar(in: container, insetLeft: 16, insetRight: 16, y: y, height: height, flexible: field, trailing: [details] + trailing)
        }
        return details
    }

    private func updateDirectorySelectionActions() {
        guard let root = workspaceView else { return }
        let bar = root.selectionActions
        guard case .peer(let peer) = selectedDirectoryResult else {
            bar.subviews.filter { $0 !== root.selectionTitle }.forEach { $0.removeFromSuperview() }
            return
        }
        let id = peer.scoped_id
        let address = peer.directoryCopyAddress
        let shownAddress = showDirectoryRowHub ? address : peer.display_address
        let copyID = "copy_dir:\(id)"
        let existing = bar.subviews.compactMap { $0 as? MenuControl }
        let copy = existing.first { $0.identifier?.rawValue == copyID && $0.toolTip == address }
        let menu = sessionMenu(for: peer)
        let messageID = "msg_dir:\(id)", moreID = "more_dir:\(id)"
        let canMessage = messageAction(for: peer) != nil
        let expectedIDs = [canMessage ? messageID : nil, copyID, menu == nil ? nil : moreID].compactMap { $0 }
        for button in existing where !expectedIDs.contains(button.identifier?.rawValue ?? "") ||
            (button.identifier?.rawValue == copyID && button !== copy) {
            button.removeFromSuperview()
        }
        if copy == nil { removeAddressFallback() }
        func mount(_ name: String, id: String, symbol: String? = nil) -> MenuControl {
            let button = MenuControl(name, frame: NSRect(x: 0, y: 0, width: 0, height: 24), leadingSymbol: symbol)
            button.identifier = NSUserInterfaceItemIdentifier(id)
            let following = expectedIDs.drop { $0 != id }.dropFirst()
            if let next = bar.subviews.first(where: { following.contains($0.identifier?.rawValue ?? "") }) {
                bar.addSubview(button, positioned: .below, relativeTo: next)
            } else { bar.addSubview(button) }
            return button
        }
        if canMessage, !existing.contains(where: { $0.identifier?.rawValue == messageID }) {
            let message = mount("Message", id: messageID, symbol: "bubble.left")
            message.style = .prominent
            message.pressed = { [weak self] in
                guard let self, self.directoryResultsUsable, case .peer(let current) = self.selectedDirectoryResult,
                      current.scoped_id == id else { return }
                self.messageAction(for: current)?()
            }
        }
        if copy == nil {
            let font = NSFont.monospacedSystemFont(ofSize: CitoMetrics.supportingText, weight: .medium)
            let display = compactAddressLabel(shownAddress, maxWidth: 220, font: font, paddingX: 11)
            let button = mount(display, id: copyID, symbol: "doc.on.doc")
            button.label.font = font
            button.toolTip = address
            button.setAccessibilityLabel("Copy address")
            button.reservedTitles = [(display, "doc.on.doc"), ("✓ Copied", nil)]
            button.showFeedback(key: peer.copyFeedbackKey)
            button.pressed = { [weak self, weak button] in
                guard let self, self.directoryResultsUsable, case .peer(let current) = self.selectedDirectoryResult,
                      current.scoped_id == id, current.directoryCopyAddress == address else { return }
                self.copyPeer(current, control: button)
            }
        }
        if menu != nil, !existing.contains(where: { $0.identifier?.rawValue == moreID }) {
            let more = mount("Actions…", id: moreID)
            more.pressed = { [weak self] in
                guard let self, self.selectedDirectoryResult?.id == .peer(id) else { return }
                _ = self.showDirectorySelectionMenu()
            }
        }
        let visual = resolveHarnessVisual(peer.harness, harnesses: harnessMap)
        let title = normalizedSessionTitle(peer.title, displayTitle: peer.display_title,
            useAppTitle: peer.use_app_title, appName: visual.name)
        root.selectionTitle.stringValue = "Selected: \(title.isEmpty ? shownAddress : title)"
        root.selectionTitle.toolTip = root.selectionTitle.stringValue
        if let more = bar.subviews.first(where: { $0.identifier?.rawValue == moreID }) as? MenuControl { more.menu = menu }
    }

    func updateDirectoryActionAvailability() {
        let enabled = directoryResultsUsable
        if !enabled { removeAddressFallback() }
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
        cell.updateActionAvailability(current: directoryResultsUsable && localCandidates.contains(candidate),
            canListen: directoryResultsUsable && canListenToDirectoryCandidate(candidate), signingIn: hubSignInPending(candidate.hub))
    }

    private func showDirectorySelectionMenu() -> Bool {
        if activeDirectoryMode == .activity {
            guard let item = selectedActivity, let table = directoryTableView, !table.isHiddenOrHasHiddenAncestor,
                  let menu = activityMenu(for: item.activityIdentity) else { return false }
            #if CITO_HEADLESS_ORACLE
            if headless {
                // The offscreen window can't track a popup. Report the actual
                // menu reached through AppKit's key dispatch instead.
                diagnostic("directory-selection-menu \(item.activityIdentity.controlID) \(menu.items.map(\.title).joined(separator: ", "))")
                return true
            }
            #endif
            let row = table.rect(ofRow: directorySelectedIndex)
            menu.popUp(positioning: nil, at: NSPoint(x: row.minX, y: row.maxY), in: table)
            return true
        }
        guard directoryResultsUsable, case .peer(let peer) = selectedDirectoryResult,
              let more = workspaceView?.selectionActions.subviews.first(where: { $0.identifier?.rawValue == "more_dir:\(peer.scoped_id)" }) as? MenuControl,
              let menu = more.menu else { return false }
        more.popUpActionMenu(menu)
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
        field.toolTip = "Could not copy automatically. Select and copy this address manually.\n\(address)"
        field.setAccessibilityLabel("Address to copy manually")
        bar.addSubview(field)
        field.setAccessibilityHelp("Could not copy the address. Select and copy it manually.")
        layoutWorkspaceChrome()
        directoryPanel?.recalculateKeyViewLoop()
    }

    func showWorkspaceText(title: String, text value: String, recovery: (() -> Void)? = nil) {
        guard let panel = directoryPanel, panel.attachedSheet == nil else { return }
        let alert = NSAlert()
        alert.messageText = title
        let scroll = NSScrollView(frame: NSRect(x: 0, y: 0, width: 340, height: 128))
        scroll.identifier = NSUserInterfaceItemIdentifier("workspace_details_scroll")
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
        scroll.tile()
        text.frame.size.width = scroll.contentSize.width
        text.sizeToFit()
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
        pendingMessageCopy = nil
        if let copy, copy.requestId == latestDirectoryActionRequestId { directoryActionOwner = nil }
        if activityResultsUsable, let copy, let item = selectedActivity, item.activityIdentity == copy.identity {
            setReaderCopyHelp(message, for: item)
        }
        refreshMessageReader()
    }
    func queryDirectory(op: String = "query_directory") {
        revalidateConfirmationSheet(for: directoryPanel)
        let directoryRequestId = UUID().uuidString
        directoryQueryOwner = bannerOwner(surface: .directory, op: op, hub: directoryHub,
                                          requestID: directoryRequestId, inlineTarget: .directoryQuery)
        directoryQuerySynchronized = false
        layoutComposer()
        updateDirectoryActionAvailability()
        updateDirectoryShortcuts()
        emit(["op":op,"request_id":directoryRequestId,"hub":directoryHub,"query":directoryQuery,"scope":activeDirectoryScope.rawValue,"harness":directoryHarnessFilter.wireHarness,"harness_mode":directoryHarnessFilter.wireMode,"mode":activeDirectoryMode.rawValue,"filter":activeActivityFilter.rawValue])
        updateDirectoryWarnings()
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
              let input = composerInputField as? DirectoryComposerField, let send = composerSendButton,
              let cancel: MenuControl = findView(in: destination, id: "composer_cancel") else { return }
        let draft = composerState.draft
        bar.isHidden = draft == nil
        guard let draft else { return }
        let canEdit = !draftEditFenceActive
        cancel.isEnabled = canEdit
        let cancelTitle = draft.replySignalId == nil ? "Close" : "Cancel"
        if cancel.label.stringValue != cancelTitle {
            cancel.clearFeedback(title: cancelTitle, accessibilityLabel: cancelTitle)
        }
        cancel.toolTip=composerReplySignalId == nil ? "Close draft (Esc)" : "Cancel reply (Esc)"
        let availabilityError = composerAvailabilityError(at: composerNow())
        let authorityChanged = draft.authority?.sharesChannelAuthority(with: hubs.first { $0.name == draft.hub && $0.enabled }) != true
        if authorityChanged, input.currentEditor() != nil { directoryPanel?.makeFirstResponder(nil) }
        if input.isHidden != authorityChanged { input.isHidden = authorityChanged }
        if input.isEditable != (!authorityChanged && canEdit) { input.isEditable = !authorityChanged && canEdit }
        let otherReply = draft.replySignalId != nil && !composerRepliesToSelection
        let error = availabilityError ?? draft.error
        let message = error.isEmpty && otherReply ? "This reply belongs to a different message. The destination has not changed." : error
        composerErrorLabel?.textColor = error.isEmpty ? CitoPalette.secondaryText : CitoPalette.dangerText
        let left = CitoMetrics.sectionGap, right = CitoMetrics.groupGap, gap = CitoMetrics.relatedGap
        let width = max(0, bar.bounds.width - left - right)
        let detailHeight = message.isEmpty ? 0 : min(34, max(22, measureWrappedHeight(message, width: width,
            font: composerErrorLabel?.font ?? .systemFont(ofSize: CitoMetrics.supportingText))))
        let y = gap + (detailHeight == 0 ? 0 : detailHeight + CitoMetrics.inlineGap)
        let inputWidth = max(0, width - send.reservedWidth - gap)
        let inputHeight = input.isHidden ? 28 : input.draftHeight(forWidth: inputWidth)
        // Resizing the active AppKit editor is safe; bouncing it through a
        // temporary single-line frame on every projection is not necessary.
        let inputFrame = NSRect(x: left, y: y, width: inputWidth, height: inputHeight)
        if input.frame != inputFrame { input.frame = inputFrame }
        layoutBar(in: bar, insetLeft: left, insetRight: right, y: y, height: inputHeight, trailing: [send])
        let destinationY = y + inputHeight + gap
        let destinationHeight: CGFloat = 24
        destination.frame = NSRect(x: 0, y: destinationY, width: bar.bounds.width, height: destinationHeight)
        layoutBar(in: destination, insetLeft: left, insetRight: right, y: 0, height: destinationHeight, spacing: gap,
                  flexible: target, trailing: [cancel])
        if let label = composerTargetLabel {
            let inset = CitoMetrics.relatedGap
            let height = label.measuredIntrinsicHeight
            label.frame = NSRect(x: inset, y: floor((target.bounds.height - height) / 2),
                                 width: max(0, target.bounds.width - 2 * inset), height: height)
        }
        bar.frame.size.height = destinationY + destinationHeight + gap
        if let field = composerErrorLabel {
            field.stringValue = message
            field.toolTip = message
            field.isHidden = message.isEmpty
            layoutWorkspaceDiagnostic(field, text: message, in: bar, y: gap, height: detailHeight, trailing: [])
        }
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
        searchField.font = .systemFont(ofSize: CitoMetrics.rowText)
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
        let facetSeparator = separator(NSRect(x: scopeTrack.frame.maxX + 6, y: 9, width: 1, height: 14))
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
        let listActions = MenuControl("List Actions…", frame: NSRect(x: 0, y: 0, width: 0, height: 22))
        listActions.identifier = NSUserInterfaceItemIdentifier("activity_list_actions")
        listActions.isHidden = true
        listActions.pressed = { [weak listActions] in
            guard let listActions else { return }
            if let menu = listActions.menu { listActions.popUpActionMenu(menu) }
        }
        facetBar.addSubview(listActions)
        directoryFacetControls["activity_list_actions"] = listActions

        let facetDivider = roundedView(NSRect(x: 0, y: 0, width: width, height: 1), radius: 0, color: .separatorColor)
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
        table.openClickedMessage = { [weak self] row in self?.openActivitySelection(row, editing: false) }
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
        let divider = roundedView(NSRect(x: 0, y: 43, width: width, height: 1), radius: 0, color: .separatorColor)
        divider.autoresizingMask = [.width, .minYMargin]
        divider.identifier = NSUserInterfaceItemIdentifier("composer_divider")
        composer.addSubview(divider)

        let targetPill = roundedView(NSRect(x:12,y:10,width:120,height:24),radius:6,color:.labelColor.withAppearanceAlpha(0.08),border:.labelColor.withAppearanceAlpha(0.14))
        targetPill.identifier = NSUserInterfaceItemIdentifier("composer_target")
        let targetLabel = textLabel("", .zero, size: CitoMetrics.sectionFont.pointSize, weight: .semibold)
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
        inputField.font = .systemFont(ofSize: CitoMetrics.rowText)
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

        let composerError = textLabel("", .zero, size: CitoMetrics.supportingText, color: CitoPalette.dangerText)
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
        let footerDivider = roundedView(NSRect(x: 0, y: 27, width: width, height: 1), radius: 0, color: .separatorColor)
        footerDivider.autoresizingMask = [.width]
        footerBar.addSubview(footerDivider)
        let shortcuts = textLabel("", NSRect(x: 16, y: 6, width: 0, height: 16), size: 11, color: CitoPalette.secondaryText)
        shortcuts.identifier = NSUserInterfaceItemIdentifier("directory_shortcuts")
        directoryShortcutsLabel = shortcuts
        footerBar.addSubview(shortcuts)
        let summary = textLabel("", NSRect(x: 0, y: 6, width: 0, height: 16), size: 11, color: CitoPalette.secondaryText)
        summary.alignment = .right
        summary.identifier = NSUserInterfaceItemIdentifier("directory_summary")
        footerBar.addSubview(summary)
        directorySummaryLabel = summary
        let historyHelp = MenuControl("History Help…", frame: NSRect(x: 0, y: 0, width: 0, height: 22), paddingX: 6)
        historyHelp.identifier = NSUserInterfaceItemIdentifier("activity_history_help")
        historyHelp.isHidden = true
        historyHelp.pressed = { [weak self] in
            guard let self, let help = activityClearHistoryHelp else { return }
            showWorkspaceText(title: "Clear History", text: help)
        }
        footerBar.addSubview(historyHelp)
        updateDirectoryShortcuts()
        root.addSubview(footerBar)

        root.readerDivider.isHidden = true
        root.reader.isHidden = true
        root.selectionActions.isHidden = true
        root.addSubview(root.emptyState)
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
        root.onResize = { [weak self] in self?.layoutWorkspaceChrome(reconcileEmptyState: false) }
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
            enter = matchesActivityProjection && selectedActivity != nil ? "↵ Read" : nil
        } else {
            switch directoryResultsUsable ? selectedDirectoryResult : nil {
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
              let footer = shortcuts.superview,
              let historyHelp = footer.subviews.first(where: { $0.identifier?.rawValue == "activity_history_help" }) as? MenuControl else { return }
        let help = showingCompactReader ? nil : activityClearHistoryHelp
        let window = historyHelp.window
        let losingFocus = help == nil && window?.firstResponder === historyHelp
        if let help, historyHelp.toolTip != help { historyHelp.setHelp(help) }
        historyHelp.isHidden = help == nil
        shortcuts.frame.size.width = min(272, ceil(shortcuts.requiredSingleLineWidth) + 4)
        layoutBar(in: footer, insetLeft: 16, insetRight: 16, y: 6, height: 16,
                  leading: [shortcuts], flexible: summary, trailing: [historyHelp])
        if losingFocus, window?.focusIfAvailable(directoryFacetControls["activity_list_actions"]) != true {
            window?.focusIfAvailable(directorySearchField)
        }
    }

    private func directoryFacetPill(_ title: String, id: String, action: @escaping () -> Void) -> MenuControl {
        let font = NSFont.systemFont(ofSize: CitoMetrics.supportingBodyText, weight: .medium)
        let width = MenuControl.intrinsicWidth(title, font: font, paddingX: CitoMetrics.relatedGap)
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

    private var matchesCurrentProjection: Bool {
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

    private func layoutDirectoryEmptyState(_ box: WorkspaceEmptyState, in bounds: NSRect, bottom: CGFloat, top: CGFloat) {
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

    private var workspaceListIsEmpty: Bool {
        activeDirectoryMode == .directory ? directoryRows.isEmpty : activityFilteredItems.isEmpty
    }

    private var showsWorkspaceEmptyState: Bool {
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
            switch coverage.status {
            case .unknown: title = "Search Hub not resolved"
            case .conflict: title = "Conflicting Hub filters"
            case .missing_slot: title = "Hub connection not available"
            default: title = "Directory results may be incomplete"
            }
            subtitle = issue
            id = "dir_empty_retry"; label = "Retry Search"
            action = { [weak self] in self?.queryDirectory() }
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
                button = makeHubRecoveryControl(hub: hub.name, recovery: recovery, id: id, frame: .zero, from: .directory) { [weak self, weak box] in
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
        selectedRow: Int?, revealSelection: Bool, offset: NSPoint?, anchorIndex: Int?, deltaY: CGFloat,
        sectioned: Bool = false,
        reconfigure: (NSView, Row) -> Bool) {
        guard let table = directoryTableView else { return }
        // AppKit can choose a temporary selection while rows are being replaced.
        restoringDirectorySelection = true
        defer { restoringDirectorySelection = false }
        if let previous, previous.count == table.numberOfRows {
            let oldIDs = previous.map(id), newIDs = rows.map(id)
            if Set(oldIDs).count == oldIDs.count, Set(newIDs).count == newIDs.count {
                // In a sectioned table, swapping equal-height slots avoids
                // AppKit retaining stale row frames during structural moves.
                let replaceSlots = sectioned && oldIDs.count == newIDs.count
                var removed = IndexSet(), inserted = IndexSet()
                if !replaceSlots {
                    for change in newIDs.difference(from: oldIDs) {
                        switch change {
                        case .remove(let offset, _, _): removed.insert(offset)
                        case .insert(let offset, _, _): inserted.insert(offset)
                        }
                    }
                }
                if !removed.isEmpty || !inserted.isEmpty {
                    table.beginUpdates()
                    table.removeRows(at: removed, withAnimation: [])
                    table.insertRows(at: inserted, withAnimation: [])
                    table.endUpdates()
                }
                let oldByID = Dictionary(uniqueKeysWithValues: previous.map { (id($0), $0) })
                let replaced = IndexSet(replaceSlots ? rows.indices.filter { oldIDs[$0] != newIDs[$0] } : [])
                let changed = rows.indices.filter {
                    !inserted.contains($0) && !replaced.contains($0) && (directoryDirty || oldByID[newIDs[$0]] != rows[$0])
                }
                var reload = replaced
                for index in changed {
                    if let cell = table.view(atColumn: 0, row: index, makeIfNecessary: false), !reconfigure(cell, rows[index]) {
                        reload.insert(index)
                    }
                }
                if !reload.isEmpty { table.reloadData(forRowIndexes: reload, columnIndexes: IndexSet(integer: 0)) }
                if !removed.isEmpty || !inserted.isEmpty || !replaced.isEmpty || !changed.isEmpty { directoryReloadCount += 1 }
            } else {
                table.reloadData()
                directoryReloadCount += 1
            }
        } else {
            table.reloadData()
            directoryReloadCount += 1
        }
        if let selectedRow {
            if table.selectedRow != selectedRow { table.selectRowIndexes(IndexSet(integer: selectedRow), byExtendingSelection: false) }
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
        let previous = mountedDirectoryMode == .activity ? activityFilteredItems : nil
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
            resetActivitySelection()
            if selectionChanged { exitActivityReader() }
        }
        updateTableRows(from: previous, to: activityFilteredItems, id: { $0.activityIdentity },
            selectedRow: selectedDirectoryTableRow, revealSelection: mountedDirectoryMode == activeDirectoryMode && selectionChanged, offset: viewport.offset,
            anchorIndex: anchor.flatMap { previous in items.firstIndex { $0.activityIdentity == previous.activityIdentity } }, deltaY: viewport.deltaY) { cell, item in
            guard let cell = cell as? DirectoryActivityCellView else { return false }
            configureActivityCell(cell, item: item)
            return true
        }
        directoryDirty = false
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
        guard directoryVisible || renderingForInspection else { directoryDirty = true; return }
        updateDirectoryModePills()
        if activeDirectoryMode == .activity { renderActivityRows() }
        else { renderDirectoryRows(resetViewport: resetDirectoryViewport) }
        rebuildDirectoryFacetBar()
        // A new projection can replace the selection. Repainting controls for
        // a pending bulk removal alone must not start a read of its target.
        loadVisibleActivityBody()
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
        guard !activityClearConfirm, (directoryPanel?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true else { return }
        previousFrontmostApp = nil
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
        directoryVisible = false
        dismissDirectorySheet()
        MenuControl.clearHoverWhere { $0.window === self.directoryPanel }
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
        let candidates = serverDirectoryHub == directoryHub ? localCandidates : []
        let candidatesByHub = Dictionary(grouping: candidates, by: \.hub)
        var rows: [DirectoryRow] = []
        if !directoryFilteredPeers.isEmpty || !candidates.isEmpty {
            let networkSection = directoryFilteredPeers.isEmpty ? "network-empty" : "network"
            rows.append(.sectionHeader(id: networkSection, title: "In Network"))
            rows += directoryFilteredPeers.map(DirectoryRow.peer)
            if !candidates.isEmpty {
                if directoryHub.isEmpty && enabledDirectoryHubs.count > 1 {
                    for hub in candidatesByHub.keys.sorted() {
                        rows.append(.sectionHeader(id: "local:\(hub)", title: "Available on This Mac · \(hub)"))
                        rows += (candidatesByHub[hub] ?? []).map(DirectoryRow.candidate)
                    }
                } else {
                    rows.append(.sectionHeader(id: "local:", title: "Available on This Mac"))
                    rows += candidates.map(DirectoryRow.candidate)
                }
            }
        }
        // A variable-height structural edit can leave AppKit with overlapping
        // row frames in a scrolled table. Keep the native row update where
        // heights are unchanged or the existing rows form an untouched prefix.
        let sameSlots = previous.count == rows.count && zip(previous, rows).allSatisfy { old, new in
            old.isSection == new.isSection
        }
        let appending = rows.count > previous.count && rows.prefix(previous.count).elementsEqual(previous) { $0.id == $1.id } &&
            rows.dropFirst(previous.count).allSatisfy { !$0.isSection }
        let canDiff = mountedDirectoryMode == .directory && (sameSlots || appending)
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
        // An invalidated mount has no viewport. Keep the surviving selection,
        // but restore the top instead of scrolling past the section header.
        updateTableRows(from: canDiff ? previous : nil, to: rows, id: \.id, selectedRow: selectedDirectoryTableRow,
            revealSelection: !resetViewport && mountedDirectoryMode == .directory && selectionChanged, offset: viewport.offset,
            anchorIndex: anchor.flatMap { id in rows.firstIndex { $0.id == id } }, deltaY: viewport.deltaY,
            sectioned: true) { cell, row in
            switch row {
            case .peer(let peer):
                guard let cell = cell as? DirectoryNetworkPeerCellView else { return false }
                configureDirectoryPeer(cell, peer: peer)
                return true
            case .sectionHeader: return true
            case .candidate: return false
            }
        }
        directoryDirty = false
        updateDirectorySelectionActions()
    }

    private func updateDirectorySummary() {
        let stale = !matchesCurrentProjection || currentDirectoryQueryNotice != nil
        let summary: String
        if activeDirectoryMode == .activity {
            let shown = activityFilteredItems.count
            let count = serverActivityHub == directoryHub ? max(shown, activityTotal ?? shown) : 0
            let unread = serverActivityHub == directoryHub ? activityUnreadCount : 0
            summary = "\(count) message\(count == 1 ? "" : "s") · \(unread) unread"
        } else {
            let matched = serverDirectoryHub == directoryHub ? directoryMatchedCount : 0
            let online = serverDirectoryHub == directoryHub ? scopedDirectoryOnlineCount : 0
            let local: String
            if serverDirectoryHub != directoryHub { local = "" }
            else if let total = localCandidateTotal { local = total > 0 ? " · \(total) on this Mac" : "" }
            else if Dictionary(grouping: localCandidates, by: \.hub).values.contains(where: { $0.count >= 50 }) {
                local = " · \(localCandidates.count) local shown"
            } else { local = localCandidates.isEmpty ? "" : " · \(localCandidates.count) on this Mac" }
            summary = "\(directoryFilteredPeers.count) shown · \(matched) matched · \(online) online\(local)"
        }
        directorySummaryLabel?.stringValue = stale ? "Stale · \(summary)" : summary
    }

    // An open sheet blocks another command, not validation of its own target.
    private var hasDeletionProjection: Bool {
        activeDirectoryMode == .activity && activityResultsUsable && activitySnapshot != nil
    }

    var canDeleteActivity: Bool { hasDeletionProjection && !activityClearConfirm }

    func deleteActivity(_ item: ActivityItem, from invoker: NSView? = nil) {
        guard directoryVisible, canDeleteActivity, let current = selectedActivity,
              current.activityIdentity == item.activityIdentity, let snapshot = activitySnapshot else { return }
        func submit(_ app: Companion) {
            app.emit(["op":"clear_activity_history", "hub":current.hub, "signal_id":current.signal_id,
                      "activity_snapshot":snapshot], from: .directory, deletion: .exact(current.activityIdentity))
        }
        guard current.isUnreadHuman else { submit(self); return }
        guard let window = directoryPanel else { return }
        let visit = directoryVisitGeneration
        let revision = workspaceNavigation.scopeRevision
        let authority = hubs.first { $0.name == current.hub && $0.enabled }
        let alert = makeConfirmationAlert(title: "Remove unread message?",
            detail: "Remove this message from local history and mark it read across devices on \(current.hub).",
            confirm: "Remove and Mark Read", destructive: true)
        let binding = ConfirmationSheet.Binding(isCurrent: { [weak self] in
            guard let self, directoryVisible, hasDeletionProjection, directoryVisitGeneration == visit,
                  workspaceNavigation.scopeRevision == revision, let selected = selectedActivity,
                  selected.activityIdentity == current.activityIdentity, selected.listener_id == current.listener_id,
                  selected.isUnreadHuman else { return false }
            // The original snapshot bounds the submitted delete, not unrelated page arrivals.
            let live = hubs.first { $0.name == current.hub && $0.enabled }
            return authority.map { $0.sharesChannelAuthority(with: live) } ?? (live == nil)
        }, showStaleNotice: { [weak self] in
            self?.showDirectoryActionError("The message changed. Review it and try again.")
        })
        presentConfirmationSheet(alert, over: window, from: invoker, binding: binding) { [weak self] confirmed in
            self?.refreshMessageReader()
            if confirmed, let self { submit(self) }
        }
    }

    func handleDirectorySearchReturn(shift: Bool) {
        let editor = directorySearchField?.currentEditor() as? NSTextView
        guard directoryVisible, !activityClearConfirm, matchesCurrentProjection,
              editor?.hasMarkedText() != true, (directoryPanel?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true,
              (editor?.string ?? directorySearchField?.stringValue ?? directoryQuery).utf8.elementsEqual(directoryQuery.utf8) else { return }
        if activeDirectoryMode == .activity {
            if let row = selectedDirectoryTableRow { openActivitySelection(row, editing: shift) }
            return
        }
        guard directoryResultsUsable, composerState.draft == nil else { return }
        switch selectedDirectoryResult {
        case .peer(let peer) where shift:
            messageAction(for: peer)?()
        case .peer(let peer):
            directoryTableView?.scrollRowToVisible(directorySelectedIndex)
            let control = workspaceView?.selectionActions.subviews.first { $0.identifier?.rawValue == "copy_dir:\(peer.scoped_id)" } as? MenuControl
            guard copyPeer(peer, control: control) else { return }
            if directorySessionMode == .quickSelect, let previous = previousFrontmostApp {
                closeDirectoryPanel()
                if !previous.isTerminated {
                    previous.activate(options: [])
                    #if CITO_HEADLESS_ORACLE
                    if headless { lastReactivatedPID = previous.processIdentifier }
                    #endif
                }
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
            if let fallback = workspaceView?.selectionActions.subviews.first(where: { $0 is DirectoryCopyField }) as? NSTextField,
               directoryFocusIs(fallback) {
                directoryPanel?.makeFirstResponder(directoryTableView)
                removeAddressFallback()
                layoutWorkspaceChrome()
                return
            }
            if searchFocused && hasDirectorySearch {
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
            } else if hasDirectorySearch {
                directorySearchField?.stringValue = ""
                updateDirectoryQuery("")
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
            layoutWorkspaceChrome()
        }
        recordDirectoryReference(scopedID: peer.scoped_id)
        return true
    }

    private func setReaderCopyHelp(_ message: String?, for item: ActivityItem) {
        let button = workspaceView?.reader.copyButton(for: item.activityIdentity)
        button?.toolTip = message ?? "Copy message"
        button?.setAccessibilityHelp(message)
        workspaceView?.reader.setTransferNotice(message, for: item.activityIdentity)
    }

    func copyReaderText(_ text: String, for item: ActivityItem) {
        guard activityResultsUsable, selectedActivity?.activityIdentity == item.activityIdentity else { return }
        let control = workspaceView?.reader.copyButton(for: item.activityIdentity)
        if !copyText(text, control: control, key: item.copyFeedbackKey) {
            let message = "Could not copy the message. Select and copy it in the reader."
            setReaderCopyHelp(message, for: item)
        } else { setReaderCopyHelp(nil, for: item) }
        refreshMessageReader()
    }

    func copyActivity(_ item: ActivityItem) {
        guard !activityClearConfirm, selectedActivity?.activityIdentity == item.activityIdentity, activityResultsUsable,
              pendingMessageCopy == nil else { return }
        setReaderCopyHelp(nil, for: item)
        if item.message_truncated != true {
            copyReaderText(item.message, for: item)
            return
        }
        guard let snapshot = activitySnapshot else { return }
        let request = UUID().uuidString
        pendingMessageCopy = .init(requestId: request, identity: item.activityIdentity, changeCount: appPasteboard.changeCount)
        emit(["op":"copy_activity_message", "request_id":request, "hub":item.hub, "signal_id":item.signal_id, "activity_snapshot":snapshot], from: .directory)
        refreshMessageReader()
    }
    func requestActivityBody(_ item: ActivityItem) {
        guard directoryVisible, item.message_truncated == true, activityBody?.identity != item.activityIdentity,
              selectedActivity?.activityIdentity == item.activityIdentity, activityResultsUsable,
              !activityClearConfirm, let snapshot = activitySnapshot else { return }
        workspaceView?.attemptedActivityBody = item.activityIdentity
        workspaceView?.reader.setTransferNotice(nil, for: item.activityIdentity)
        let request = UUID().uuidString
        activityBody = .pending(identity: item.activityIdentity, request: request)
        emit(["op":"read_activity_message", "hub":item.hub, "signal_id":item.signal_id, "request_id":request, "activity_snapshot":snapshot], from: .directory)
    }

    var canMarkActivityRead: Bool {
        activeDirectoryMode == .activity && activityResultsUsable && !activityClearConfirm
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
                    guard let self, self.directoryResultsUsable, self.localCandidates.contains(candidate),
                          let current = self.blockedDirectoryRoute(for: candidate) else { return false }
                    return (current.recovery ?? .hubSettings) == recovery
                }
            }
            let cell = DirectoryCandidateCellView(candidate, visual: resolveHarnessVisual(candidate.harness, harnesses: harnessMap), width: width,
                blockedRoute: blocked, recoveryControl: recoveryControl,
                onListen: { [weak self] in self?.listenFromDirectoryRow(candidate) },
                onCopy: { [weak self] command, control in
                    guard let self, self.directoryResultsUsable, self.localCandidates.contains(candidate),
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
            configureActivityCell(cell, item: item)
            return cell
        }
        guard case .peer(let peer) = result else { return nil }
        let cell = tableView.makeView(withIdentifier: DirectoryNetworkPeerCellView.reuseID, owner: self) as? DirectoryNetworkPeerCellView
            ?? DirectoryNetworkPeerCellView(frame: NSRect(x: 0, y: 0, width: width, height: 52))
        configureDirectoryPeer(cell, peer: peer)
        return cell
    }

    private func configureActivityCell(_ cell: DirectoryActivityCellView, item: ActivityItem) {
        cell.configure(with: item, harnesses: harnessMap)
        let identity = item.activityIdentity
        cell.currentMenu = { [weak self] in self?.activityMenu(for: identity) }
    }

    private func activityMenu(for identity: ActivityIdentity) -> NSMenu? {
        guard directoryVisible, activeDirectoryMode == .activity, activityResultsUsable, !activityClearConfirm,
              let row = activityFilteredItems.first(where: { $0.activityIdentity == identity }) else { return nil }
        let owner = activityActionOwner(for: identity)
        let menu = NSMenu(title: "Message Actions")
        func add(_ title: String, when available: @escaping (Companion, ActivityItem) -> Bool = { _, _ in true },
                 run: @escaping (Companion, ActivityItem, NSView?) -> Void) {
            menu.addCommand(title, enabled: available(self, presentedActivity(row))) { [weak self] in
                guard let self, directoryVisible, activeDirectoryMode == .activity, activityResultsUsable,
                      !activityClearConfirm, owner == activityActionOwner(for: identity),
                      let index = activityFilteredItems.firstIndex(where: { $0.activityIdentity == identity }),
                      available(self, presentedActivity(activityFilteredItems[index])), let table = directoryTableView else { return }
                // Right-click can target a row other than the current reader selection.
                table.selectRowIndexes(IndexSet(integer: index), byExtendingSelection: false)
                guard let current = selectedActivity, current.activityIdentity == identity else { return }
                run(self, presentedActivity(current), table)
            }
        }
        if row.replyTarget != nil {
            add("Reply", when: { _, item in item.replyTarget != nil }) { app, item, _ in app.replyToActivity(item) }
        }
        if row.isUnreadHuman && canMarkActivityRead {
            add("Mark Read", when: { app, item in app.canMarkActivityRead && item.isUnreadHuman }) { app, item, _ in app.markActivityRead(item) }
        }
        add("Copy", when: { $0.canCopyActivity($1) }) { app, item, _ in app.copyActivity(item) }
        add("Details…") { app, item, _ in app.showActivityDetails(item) }
        add("Remove…", when: { app, _ in app.canDeleteActivity }) { app, item, invoker in app.deleteActivity(item, from: invoker) }
        return menu
    }

    private func configureDirectoryPeer(_ cell: DirectoryNetworkPeerCellView, peer: RemotePeer) {
        // Resolve the menu on demand so a mounted cell never caches earlier Hub policy.
        cell.configure(with: peer, harnesses: harnessMap, showHub: showDirectoryRowHub) { [weak self] in
            self?.sessionMenu(for: peer)
        }
    }

    private func directorySectionCell(id: String, title: String, width: CGFloat) -> NSView {
        let cell = NSTableCellView(frame: NSRect(x: 0, y: 0, width: width, height: 24))
        cell.identifier = NSUserInterfaceItemIdentifier("directory_section")
        let hasNotice = id == "network-empty"
        let inset = CitoMetrics.sectionGap
        let font = CitoMetrics.sectionFont
        let label = textLabel(title, .zero, size: font.pointSize, weight: .semibold)
        let height = label.measuredIntrinsicHeight
        let titleWidth = hasNotice ? ceil(label.requiredSingleLineWidth) + CitoMetrics.inlineGap : max(0, width - 2 * inset)
        label.frame = NSRect(x: inset, y: floor((cell.bounds.height - height) / 2), width: titleWidth, height: height)
        label.identifier = NSUserInterfaceItemIdentifier("dir_section:\(hasNotice ? "network" : id)")
        label.toolTip = title
        cell.addSubview(label)
        if hasNotice {
            let start = label.frame.maxX + CitoMetrics.groupGap
            let notice = textLabel("", .zero, size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
            let noticeHeight = notice.measuredIntrinsicHeight
            notice.frame = NSRect(x: start, y: floor((cell.bounds.height - noticeHeight) / 2),
                                  width: max(0, width - start - inset), height: noticeHeight)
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
        let coverage = networkCoverage
        let title: String
        switch coverage?.status {
        case .ok: title = "No network matches"
        case .unknown, .conflict, .missing_slot: title = coverage.flatMap(networkTitle) ?? "Network search unavailable"
        case nil: title = "Previous network results are stale"
        default: title = "Network results may be incomplete"
        }
        notice.stringValue = title
        notice.toolTip = coverage?.detail ?? title
        notice.identifier = NSUserInterfaceItemIdentifier(coverage?.status == .ok ? "dir_section:no_network_matches" : "dir_section:network_incomplete")
    }

    private func listenFromDirectoryRow(_ candidate: DirectoryCandidate) {
        guard directoryResultsUsable, canListenToDirectoryCandidate(candidate), let table = directoryTableView,
              let row = directoryRows.firstIndex(of: .candidate(candidate)) else { return }
        table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        listenToCandidate(candidate, compose: false)
    }

    private func sessionMenu(for peer: RemotePeer) -> NSMenu? {
        guard directoryResultsUsable, let name = peer.hub,
              let hub = hubs.first(where: { $0.name == name && $0.enabled }), peer.is_self_principal == true else { return nil }
        let revision = workspaceNavigation.scopeRevision
        let visit = directoryVisitGeneration
        let menu = NSMenu()
        func add(_ title: String, canUse: @escaping (RemotePeer, Hub) -> Bool, run: @escaping (Companion, RemotePeer) -> Void) {
            guard canUse(peer, hub) else { return }
            menu.addCommand(title) { [weak self] in
                guard let self, self.directoryResultsUsable, self.workspaceNavigation.scopeRevision == revision,
                      self.directoryVisitGeneration == visit,
                      let current = self.directoryFilteredPeers.first(where: {
                          $0.scoped_id == peer.scoped_id && $0.listener_id == peer.listener_id && $0.hub == name
                      }),
                      let currentHub = self.hubs.first(where: { $0.name == name && $0.enabled }),
                      current.is_self_principal == true, current.local_binding == peer.local_binding,
                      currentHub.action_authority == hub.action_authority, currentHub.sharesChannelAuthority(with: hub),
                      canUse(current, currentHub) else { return }
                run(self, current)
            }
        }
        func submit(_ app: Companion, _ fields: [String: Any]) {
            var action = fields
            action["hub"] = name
            action["listener_id"] = peer.listener_id
            action["expected_authority"] = hub.action_authority?.wireValue
            // A remote scope change has no local binding. Capture that absence
            // explicitly rather than substituting a newer local listener.
            action["expected_binding"] = peer.local_binding?.wireValue as Any? ?? NSNull()
            app.emit(action, from: .directory)
        }
        add("Rename…", canUse: { $0.can_rename == true && $0.session_id != nil && $1.enabled }) { $0.renameDirectorySession($1, on: hub) }
        add(peer.listen_mode == "manual" ? "Unpin" : "Pin", canUse: {
            $0.can_pin == true && $1.auto_listen == true && $0.listen_mode == peer.listen_mode
        }) { app, row in
            submit(app, ["op":"set_listen_mode", "listen_mode":row.listen_mode == "manual" ? "auto" : "manual"])
        }
        add(peer.scope == "workspace" ? "Only Me" : "Everyone", canUse: {
            $0.can_set_scope == true && $1.auth_mode == "oidc" && $1.supports_workspace_scope == true &&
                $1.readiness == .connected && $0.scope == peer.scope
        }) { app, row in
            submit(app, ["op":"set_scope", "scope":row.scope == "workspace" ? "self" : "workspace"])
        }
        add("Stop", canUse: { $0.can_stop == true && $0.session_id != nil && $1.enabled }) { app, row in
            guard let session = row.session_id else { return }
            submit(app, ["op":"unlisten_session", "harness":row.harness, "session_id":session])
        }
        return menu.items.isEmpty ? nil : menu
    }

    private func canCommitDirectoryRename(_ rename: DirectoryRenameSheet) -> Bool {
        let hub = rename.authority.name
        return directoryResultsUsable && !draftEditFenceActive &&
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
        else if currentDirectoryQueryNotice != nil { prompt = "Directory results are stale. Wait for fresh results or cancel. Your title is preserved while this sheet is open." }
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

    // Selection and visit changes never settle submitted daemon mutations.
    private func resetActivitySelection() {
        if let copy = pendingMessageCopy, copy.requestId == latestDirectoryActionRequestId { directoryActionOwner = nil }
        pendingMessageCopy = nil
        workspaceView?.attemptedActivityBody = nil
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
            resetActivitySelection()
            exitActivityReader()
        }
        updateDirectorySelectionActions()
        updateDirectoryFacetStyles()
        loadVisibleActivityBody()
    }

    func replyToActivity(_ item: ActivityItem) {
        guard activeDirectoryMode == .activity, activityResultsUsable, !activityClearConfirm,
              selectedActivity?.activityIdentity == item.activityIdentity, let target = item.replyTarget else { return }
        workspaceView?.reading = true
        openComposer(target: target, hub: item.hub, replySignalId: item.signal_id, displayTarget: item.from_display_address,
                     acknowledgeReply: item.isUnreadHuman)
    }
}
