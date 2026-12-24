import AppKit

extension DirectoryRow {
    enum ID: Hashable {
        case section(String), peer(OpaqueString), candidate(hub: String, harness: String, session: OpaqueString, endpoint: UInt64?)
    }

    var id: ID {
        switch self {
        case .sectionHeader(let id, _): return .section(id)
        case .peer(let peer): return .peer(.init(wrappedValue: peer.scoped_id))
        case .candidate(let candidate):
            return .candidate(hub: candidate.hub, harness: candidate.harness,
                              session: .init(wrappedValue: candidate.session_id), endpoint: candidate.endpoint_pid)
        }
    }

    var isSection: Bool {
        if case .sectionHeader = self { return true }
        return false
    }

    func promotes(_ candidate: DirectoryCandidate) -> Bool {
        guard case .peer(let peer) = self else { return false }
        return peer.is_self_principal == true && peer.hub == candidate.hub &&
            peer.harness == candidate.harness && peer.session_id?.utf8.elementsEqual(candidate.session_id.utf8) == true
    }
}

// Flipped, native scrolling keeps the first control at the top and lets AppKit
// reveal descendants, including when Full Keyboard Access or VoiceOver is used.
final class WorkspaceDocument: NSView {
    override var isFlipped: Bool { true }
}

class WorkspaceScrollView: OracleScrollView {
    init(id: String) {
        super.init(frame: .zero)
        identifier = .init(id)
        drawsBackground = false
        automaticallyAdjustsContentInsets = false
        hasVerticalScroller = true
        autohidesScrollers = false
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    // AppKit can defer tiling until after the current window resize callback.
    var viewportWidth: CGFloat {
        NSScrollView.contentSize(forFrameSize: frame.size, horizontalScrollerClass: nil,
            verticalScrollerClass: NSScroller.self, borderType: borderType,
            controlSize: verticalScroller?.controlSize ?? .regular, scrollerStyle: scrollerStyle).width
    }
}

struct DirectorySessionOwner: Equatable {
    let id: SessionActionBuilder.Target.ID
    let hub: Hub
    let binding: LocalBinding?
    let harness: String
    let session: OpaqueString?
    let visit: Int
    let revision: Int

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.id == rhs.id && lhs.binding == rhs.binding && lhs.harness == rhs.harness && lhs.session == rhs.session &&
            lhs.visit == rhs.visit && lhs.revision == rhs.revision && lhs.hub.sharesChannelAuthority(with: rhs.hub) &&
            lhs.hub.action_authority == rhs.hub.action_authority
    }
}

final class DirectoryInspector: WorkspaceScrollView {
    let content = WorkspaceDocument()
    let back = MenuControl("Back", frame: .zero, leadingSymbol: "chevron.left")
    let heading = NSTextField(wrappingLabelWithString: "Directory Inspector")
    let title = EntryField(string: "")
    let copy = MenuControl("Copy Address", frame: .zero, leadingSymbol: "doc.on.doc")
    let save = MenuControl("Save Title", frame: .zero)
    let visibilityLabel = NSTextField(labelWithString: SessionVisibility.label)
    let visibility: SegmentBar
    let pin = MenuControl("Pin Session", frame: .zero)
    let trust = NSTextField(wrappingLabelWithString: "")
    let checkTrust = MenuControl("Check Trusted Manager Status", frame: .zero)
    let stop = MenuControl("Stop Session", frame: .zero)
    var owner: DirectorySessionOwner?
    var baseline = ""
    var titleText: String { title.currentEditor()?.string ?? title.stringValue }
    var titleChanged: Bool { !titleText.utf8.elementsEqual(baseline.utf8) }

    init() {
        let options = SessionVisibility.allCases.map { choice in
            let option = MenuControl(choice.title, frame: NSRect(x: 0, y: 0,
                width: MenuControl.intrinsicWidth(choice.title), height: 26))
            option.identifier = .init("directory_visibility:\(choice.rawValue)")
            return option
        }
        // Mount the track between its caption and the attachment controls, in keyboard order.
        visibility = SegmentBar.mount(in: content, frame: NSRect(x: 0, y: 0, width: 240, height: 26),
                                      id: "directory_visibility", segments: options, selected: nil)
        super.init(id: "directory_inspector")
        documentView = content
        isHidden = true
        setAccessibilityLabel("Directory Inspector")
        heading.font = .systemFont(ofSize: 15, weight: .semibold)
        title.identifier = .init("directory_rename_title")
        title.setAccessibilityLabel("Title")
        title.cell?.usesSingleLineMode = true
        title.cell?.isScrollable = true
        trust.identifier = .init("directory_trusted_manager")
        visibility.setAccessibilityLabel(SessionVisibility.label)
        for (button, id) in [(back, "directory_inspector_back"), (save, "directory_rename_commit"),
                             (pin, "directory_pin"), (checkTrust, "directory_check_trust"), (stop, "directory_stop")] {
            button.identifier = .init(id)
        }
        stop.style = .destructive
        visibility.removeFromSuperview()
        for view in [back, heading, title, save, copy, visibilityLabel, visibility, pin, trust, checkTrust, stop] as [NSView] {
            content.addSubview(view)
        }
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    func layoutContent() {
        let width = viewportWidth
        let inset = CitoMetrics.sectionGap
        let available = max(1, width - 2 * inset)
        var y = inset
        for view in content.subviews where !view.isHidden {
            let size: NSSize
            if let button = view as? MenuControl {
                button.maximumWidth = available
                size = NSSize(width: button.reservedWidth, height: 26)
            } else if view === visibility { size = visibility.frame.size }
            else if view === title { size = NSSize(width: available, height: 26) }
            else if let label = view as? NSTextField {
                size = NSSize(width: available, height: label.measuredHeight(forWidth: available))
            } else { continue }
            view.frame = NSRect(origin: NSPoint(x: inset, y: y), size: size)
            (view as? MenuControl)?.layoutContents()
            y += size.height + CitoMetrics.relatedGap
        }
        content.frame.size = NSSize(width: width, height: max(contentSize.height, y + inset))
    }
}

extension Companion: NSTableViewDataSource, NSTableViewDelegate {
    func updateDirectoryActionAvailability() {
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
    func saveDirectoryViewport() {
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
        if selectionChanged {
            workspaceView?.inspecting = false
            listenAndCompose = nil
            removeAddressFallback()
        }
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
    }

    func updateDirectorySummary() {
        let stale = !matchesCurrentProjection || currentDirectoryQueryNotice != nil
        let summary: String
        if activeDirectoryMode == .activity {
            let shown = activityFilteredItems.count
            let count = serverActivityHub == directoryHub ? max(shown, activityTotal ?? shown) : 0
            let unread = serverActivityHub == directoryHub ? activityUnreadCount : 0
            let offset = activityProjection.activityOffset ?? 0
            if matchesActivityProjection, shown > 0, let total = activityTotal, let end = UInt64(exactly: total),
               offset < end, UInt64(shown) <= end - offset, offset > 0 || activityProjection.activityNextOffset != nil {
                summary = "\(offset + 1)–\(offset + UInt64(shown)) of \(total) · \(unread) unread"
            } else {
                summary = "\(count) message\(count == 1 ? "" : "s") · \(unread) unread"
            }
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
        let value = stale ? "Stale · \(summary)" : summary
        if let label = directorySummaryLabel, label.stringValue != value {
            label.stringValue = value
            label.toolTip = activeDirectoryMode == .directory ? value : nil
            label.setAccessibilityValue(value)
            updateDirectoryShortcuts()
        }
    }

    // An open sheet blocks another command, not validation of its own target.
    var hasDeletionProjection: Bool {
        activeDirectoryMode == .activity && activityResultsUsable && activitySnapshot != nil
    }

    func directoryRow(at index: Int) -> DirectoryRow? {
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
            let displayedHub = hubs.first { $0.name == candidate.hub }
            let blocked = candidate.blockedRoute(displayedHub?.readiness)
            let recoveryControl = blocked.map { route in
                let recovery = route.recovery ?? .hubSettings
                let session = "\(candidate.hub):\(candidate.harness):\(candidate.session_id)"
                let id = candidate.endpoint_pid.map { "\(session)@\($0)" } ?? session
                return makeHubRecoveryControl(hub: candidate.hub, recovery: recovery, id: "recover_directory:\(id)",
                    frame: .zero, from: .directory, displayedHub: displayedHub) { [weak self] in
                    guard let self, self.directoryResultsUsable, self.localCandidates.contains(candidate),
                          self.hubs.first(where: { $0.name == candidate.hub })?.profile_generation == displayedHub?.profile_generation,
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
    }

    fileprivate func activityMenu(for row: ActivityItem) -> NSMenu? {
        let identity = row.activityIdentity
        guard directoryVisible, activeDirectoryMode == .activity, activityResultsUsable, !activityClearConfirm,
              activityFilteredItems.contains(where: { $0.activityIdentity == identity && $0.row_generation == row.row_generation }) else { return nil }
        let owner = activityActionOwner(for: row)
        let menu = NSMenu(title: "Message Actions")
        func add(_ title: String, when available: @escaping (Companion, ActivityItem) -> Bool = { _, _ in true },
                 run: @escaping (Companion, ActivityItem, NSView?) -> Void) {
            menu.addCommand(title, enabled: available(self, presentedActivity(row))) { [weak self] in
                guard let self, directoryVisible, activeDirectoryMode == .activity, activityResultsUsable,
                      !activityClearConfirm,
                      let index = activityFilteredItems.firstIndex(where: { $0.activityIdentity == identity }),
                      owner == activityActionOwner(for: activityFilteredItems[index]),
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
        if row.isUnreadHuman {
            add("Mark Read", when: { app, item in app.canMarkActivityRead && app.activityAcknowledgement(for: item) != nil }) { app, _, _ in
                app.markActivityRead(row)
            }
        }
        add("Copy", when: { $0.canCopyActivity($1) }) { app, item, _ in app.copyActivity(item) }
        add("Details…") { app, item, _ in app.showActivityDetails(item) }
        add("Remove…", when: { app, _ in app.canDeleteActivity }) { app, item, invoker in app.deleteActivity(item, from: invoker) }
        return menu
    }

    private func configureDirectoryPeer(_ cell: DirectoryNetworkPeerCellView, peer: RemotePeer) {
        cell.configure(with: peer, harnesses: harnessMap, showHub: showDirectoryRowHub)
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

    var selectedDirectoryPeer: RemotePeer? {
        if case .peer(let peer) = selectedDirectoryResult { return peer }
        return nil
    }

    func directoryMenu(_ invocation: SessionActionBuilder.Invocation, clickedRow: Int, selectedRow: Int) -> NSMenu? {
        guard !activityClearConfirm else { return nil }
        if activeDirectoryMode == .activity {
            let row = invocation == .pointer ? clickedRow : selectedRow
            guard activityFilteredItems.indices.contains(row) else { return nil }
            return activityMenu(for: activityFilteredItems[row])
        }
        guard directoryResultsUsable else { return nil }
        func rowTarget(_ index: Int) -> SessionActionBuilder.Target? {
            guard case .peer(let peer) = directoryRow(at: index) else { return nil }
            return directorySession(peer)?.target
        }
        guard let target = SessionActionBuilder.target(for: invocation, clicked: rowTarget(clickedRow), selected: rowTarget(selectedRow)),
              let session = currentDirectorySession(target.id) else { return nil }
        return SessionActionBuilder.menu(for: target, current: { [weak self] id in
            guard let current = self?.currentDirectorySession(id), current.owner == session.owner else { return nil }
            return current.target
        }, isEnabled: { [weak self] action in
            guard let self else { return false }
            return action != .rename || !draftEditFenceActive
        }, perform: { [weak self] action, _ in
            self?.performDirectoryAction(action, session: session)
        })
    }

    private struct DirectorySession {
        let peer: RemotePeer
        let owner: DirectorySessionOwner
        let target: SessionActionBuilder.Target
    }

    private func directorySession(_ peer: RemotePeer) -> DirectorySession? {
        guard let hub = hubs.first(where: { $0.name == peer.hub && $0.enabled }) else { return nil }
        var row = peer
        // Legacy projections did not carry a message capability bit.
        row.can_message = canMessageDirectoryPeer(peer)
        if peer.is_self_principal != true {
            row.can_rename = false
            row.can_set_scope = false
            row.can_pin = false
            row.can_stop = false
        }
        let target = SessionActionBuilder.Target(directory: row, hub: hub)
        return .init(peer: peer, owner: .init(id: target.id, hub: hub, binding: target.binding, harness: peer.harness,
            session: peer.session_id.map { .init(wrappedValue: $0) }, visit: directoryVisitGeneration,
            revision: workspaceNavigation.scopeRevision), target: target)
    }

    private func currentDirectorySession(_ id: SessionActionBuilder.Target.ID) -> DirectorySession? {
        guard directoryResultsUsable, !activityClearConfirm else { return nil }
        return directoryFilteredPeers.lazy.filter {
            $0.hub == id.hub && $0.listener_id.utf8.elementsEqual(id.listenerID.utf8) &&
                $0.scoped_id.utf8.elementsEqual(id.scopedID.utf8)
        }.compactMap { self.directorySession($0) }.first { $0.target.id == id }
    }

    private func selectDirectoryPeer(_ peer: RemotePeer) {
        guard let row = directoryRows.firstIndex(where: { $0.id == DirectoryRow.peer(peer).id }) else { return }
        directoryTableView?.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        directoryTableView?.scrollRowToVisible(row)
    }

    private func performDirectoryAction(_ action: SessionActionBuilder.Action, session: DirectorySession) {
        guard let current = currentDirectorySession(session.target.id), current.owner == session.owner,
              let item = SessionActionBuilder.items(for: current.target).first(where: { $0.action == action }), !item.checked else { return }
        let peer = current.peer, hub = current.owner.hub
        switch action {
        case .copyAddress:
            copyPeer(peer, control: selectedDirectoryPeer?.directoryControlID == peer.directoryControlID ? workspaceView?.inspector.copy : nil)
        case .message:
            selectDirectoryPeer(peer)
            focusDirectoryComposer()
        case .rename:
            selectDirectoryPeer(peer)
            if openDirectoryInspector(), let title = workspaceView?.inspector.title {
                title.scrollToVisible(title.bounds)
                title.selectText(nil)
            }
        case .visibility(let choice):
            guard current.target.visibility == session.target.visibility,
                  current.target.scopeGeneration == session.target.scopeGeneration else { return }
            // This endpoint carries the visibility CAS generation, unlike the generic command.
            var fields = directorySessionFields(current)
            fields["op"] = "set_scope"
            fields["scope"] = choice.rawValue
            fields["expected_scope_generation"] = current.target.scopeGeneration
            emit(fields, from: .directory)
            updateDirectoryInspector()
        case .attachment(let verb):
            guard current.target.listenMode == session.target.listenMode else { return }
            if hub.supports_remote_management == true, let authority = current.target.authority,
               let command = action.controlCommand(for: current.target) {
                emitControl(command, authority: authority, expectedBinding: current.target.binding.map { .bound($0) } ?? .absent, from: .directory)
            } else {
                // Legacy daemons still support local pin/unpin and stop.
                var fields = directorySessionFields(current)
                switch verb {
                case .pin, .unpin:
                    fields["op"] = "set_listen_mode"
                    fields["listen_mode"] = verb == .pin ? "manual" : "auto"
                case .stop:
                    guard let id = peer.session_id else { return }
                    fields["op"] = "unlisten_session"
                    fields["session_id"] = id
                    fields["harness"] = peer.harness
                }
                emit(fields, from: .directory)
            }
        }
    }

    private func directorySessionFields(_ session: DirectorySession) -> [String: Any] {
        var fields: [String: Any] = ["hub": session.target.id.hub, "listener_id": session.target.id.listenerID]
        fields["expected_authority"] = session.target.authority?.wireValue
        fields["expected_binding"] = session.target.binding?.wireValue as Any? ?? NSNull()
        return fields
    }

    func canMessageDirectoryPeer(_ peer: RemotePeer) -> Bool {
        peer.can_message ?? (peer.harness != "human" || peer.is_self_principal != true)
    }

    var showingCompactInspector: Bool {
        activeDirectoryMode == .directory && workspaceView?.compactDirectory == true &&
            workspaceView?.inspecting == true && selectedDirectoryPeer != nil
    }

    @discardableResult
    func openDirectoryInspector() -> Bool {
        guard activeDirectoryMode == .directory, selectedDirectoryPeer != nil, let root = workspaceView,
              allowPanelKey("command-i", in: directoryPanel), !activityClearConfirm else { return false }
        root.inspecting = true
        layoutWorkspaceChrome()
        directoryPanel?.recalculateKeyViewLoop()
        let inspector = root.inspector
        let entry: NSView = root.compactDirectory ? inspector.back : (inspector.title.isEditable ? inspector.title : inspector.copy)
        entry.scrollToVisible(entry.bounds)
        directoryPanel?.focusIfAvailable(entry)
        return true
    }

    func backToDirectoryList() {
        guard let root = workspaceView, allowPanelKey("escape", in: directoryPanel) else { return }
        root.inspecting = false
        layoutWorkspaceChrome()
        directoryPanel?.recalculateKeyViewLoop()
        directoryPanel?.focusIfAvailable(directoryTableView)
        if let row = selectedDirectoryTableRow { directoryTableView?.scrollRowToVisible(row) }
    }

    func removeAddressFallback() {
        workspaceView?.addressFallback.isHidden = true
    }

    func showAddressFallback(for peer: RemotePeer) {
        selectDirectoryPeer(peer)
        guard let field = workspaceView?.addressFallback else { return }
        field.stringValue = peer.directoryCopyAddress
        field.toolTip = "Could not copy automatically. Select and copy this address manually.\n\(peer.directoryCopyAddress)"
        field.isHidden = false
        updateDirectoryWarnings()
        directoryPanel?.recalculateKeyViewLoop()
        field.selectText(nil)
    }

    func updateDirectoryInspector() {
        guard let root = workspaceView else { return }
        let inspector = root.inspector
        let session = selectedDirectoryPeer.flatMap(directorySession)
        if inspector.owner != session?.owner {
            if inspector.title.currentEditor() != nil { directoryPanel?.makeFirstResponder(nil) }
            inspector.owner = session?.owner
            inspector.baseline = session?.peer.title ?? ""
            inspector.title.stringValue = inspector.baseline
            removeAddressFallback()
            inspector.contentView.scroll(to: .zero)
        }
        guard let session else {
            inspector.copy.identifier = nil
            return
        }
        let peer = session.peer
        let live = currentDirectorySession(session.target.id) != nil
        let actions = SessionActionBuilder.items(for: session.target)
        let rename = actions.contains { $0.action == .rename }
        if !inspector.titleChanged || inspector.titleText.utf8.elementsEqual(peer.title.utf8) {
            if inspector.title.currentEditor() == nil, !inspector.title.stringValue.utf8.elementsEqual(peer.title.utf8) {
                inspector.title.stringValue = peer.title
            }
            inspector.baseline = peer.title
        }
        inspector.title.isHidden = !rename && !inspector.titleChanged
        inspector.title.isEditable = live && rename && !draftEditFenceActive
        inspector.save.isHidden = inspector.title.isHidden
        inspector.save.isEnabled = inspector.title.isEditable
        let help = draftEditFenceActive ? "Rename is unavailable while Cito prepares to restart." : nil
        inspector.title.toolTip = help
        inspector.title.setAccessibilityHelp(help)
        inspector.save.toolTip = help
        inspector.save.setAccessibilityHelp(help)
        inspector.save.pressed = { [weak self] in self?.commitDirectoryTitle() }
        let visual = resolveHarnessVisual(peer.harness, harnesses: harnessMap)
        let name = normalizedSessionTitle(peer.title, displayTitle: peer.display_title,
            useAppTitle: peer.use_app_title, appName: visual.name)
        inspector.heading.stringValue = name.isEmpty ? "Directory Inspector" : name
        let copyID = NSUserInterfaceItemIdentifier("copy_dir:\(peer.directoryControlID)")
        let address = peer.directoryCopyAddress
        if inspector.copy.identifier != copyID || inspector.copy.toolTip?.utf8.elementsEqual(address.utf8) != true {
            let font = NSFont.monospacedSystemFont(ofSize: CitoMetrics.supportingText, weight: .medium)
            let display = compactAddressLabel(showDirectoryRowHub ? address : peer.display_address,
                                              maxWidth: 220, font: font, paddingX: 11)
            inspector.copy.identifier = copyID
            inspector.copy.label.font = font
            inspector.copy.clearFeedback(title: display, accessibilityLabel: "Copy address")
            inspector.copy.toolTip = address
            inspector.copy.reservedTitles = [(display, "doc.on.doc"), ("✓ Copied", nil)]
        }
        inspector.copy.isEnabled = live && !peer.directoryCopyAddress.isEmpty
        inspector.copy.showFeedback(key: peer.copyFeedbackKey)
        inspector.copy.pressed = { [weak self, weak inspector] in
            guard let self, let current = currentDirectorySession(session.target.id), current.owner == session.owner,
                  selectedDirectoryPeer?.directoryControlID == peer.directoryControlID else { return }
            copyPeer(current.peer, control: inspector?.copy)
        }
        let visible = actions.filter { if case .visibility = $0.action { return true }; return false }
        var selected: MenuControl?
        for (choice, button) in zip(SessionVisibility.allCases, inspector.visibility.subviews.compactMap { $0 as? MenuControl }) {
            let item = visible.first { $0.action == .visibility(choice) }
            button.isEnabled = live && item != nil
            if session.target.visibility == choice { selected = button }
            button.pressed = { [weak self] in self?.performDirectoryAction(.visibility(choice), session: session) }
        }
        inspector.visibility.select(selected)
        inspector.visibilityLabel.isHidden = selected == nil
        inspector.visibility.isHidden = selected == nil
        for (button, verb) in [(inspector.pin, peer.listen_mode == "manual" ? ControlCommand.AttachmentAction.unpin : .pin),
                               (inspector.stop, .stop)] {
            let action = SessionActionBuilder.Action.attachment(verb)
            button.isHidden = !actions.contains { $0.action == action }
            button.isEnabled = live
            if button === inspector.pin {
                let title = verb == .pin ? "Pin Session" : "Unpin Session"
                if button.label.stringValue != title { button.clearFeedback(title: title, accessibilityLabel: title) }
            }
            button.pressed = { [weak self] in self?.performDirectoryAction(action, session: session) }
        }
        let hub = session.owner.hub
        let state = hubManagement[hub.name].flatMap { $0.authority == session.target.authority ? $0 : nil }
        // The Hub aggregate does not identify the selected session. Do not
        // keep showing a grant from an inventory known to be out of date.
        let matchingGrants = state?.grants.flatMap { grants in
            hub.active_grant_count.map { $0 != grants.count } == true ? nil : grants
        }
        let explicit = matchingGrants.map { grants in
            grants.contains { grant in
                grant.listener_id.utf8.elementsEqual(peer.listener_id.utf8) &&
                    (grant.kind == .hosted || (grant.host_id != nil &&
                        OptionalOpaqueString(wrappedValue: grant.host_id) == .init(wrappedValue: peer.host_id)))
            }
        } ?? peer.trusted_manager
        let policy = hub.management_policy ?? state?.policy
        let grant = explicit.map { $0 ? "Granted" : "Not granted" } ?? "Unknown"
        let effective: String
        switch policy {
        case .off: effective = "Off — management blocked"
        case .allow: effective = "Allow — approval not required"
        case .ask:
            effective = explicit == true ? "Ask — explicit grant bypasses approval" :
                (explicit == false ? "Ask — approval required" : "Ask — depends on the explicit grant")
        case nil: effective = "Unknown"
        }
        let total = hub.activeManagers ?? state?.grants.map { String($0.count) } ?? "Unknown"
        inspector.trust.stringValue = "Trusted Manager\nExplicit grant: \(grant)\nEffective Hub policy: \(effective)\nActive grants on this Hub: \(total)"
        inspector.checkTrust.isHidden = peer.can_manage_trust != true || hub.can_manage_trust != true || session.target.authority == nil
        inspector.checkTrust.isEnabled = live && session.target.authority.map {
            !isManagementPending(.sessionGrants, authority: $0)
        } == true
        inspector.checkTrust.pressed = { [weak self] in
            guard let self, let current = currentDirectorySession(session.target.id), current.owner == session.owner,
                  let authority = current.target.authority, !isManagementPending(.sessionGrants, authority: authority) else { return }
            requestSessionGrants(authority: authority, from: .directory)
            updateDirectoryInspector()
        }
    }

    func commitDirectoryTitle() {
        guard !draftEditFenceActive, let inspector = workspaceView?.inspector, let owner = inspector.owner,
              let current = currentDirectorySession(owner.id), current.owner == owner,
              current.target.canRename, inspector.titleChanged,
              (inspector.title.currentEditor() as? NSTextInputClient)?.hasMarkedText() != true else { return }
        let title = inspector.titleText
        guard !title.trimmedWhitespace.isEmpty, title.unicodeScalars.count <= 128 else {
            showDirectoryActionError("Title must contain 1 to 128 characters.")
            return
        }
        if current.owner.hub.supports_remote_management == true, let authority = current.target.authority {
            emitControl(.node(listenerID: owner.id.listenerID, action: .rename(title: title)), authority: authority,
                        expectedBinding: current.target.binding.map { .bound($0) } ?? .absent, from: .directory)
        } else if let session = current.peer.session_id {
            var fields: [String: Any] = ["op": "rename_session", "hub": owner.id.hub,
                "harness": current.peer.harness, "session_id": session, "title": title]
            if let authority = current.target.authority, let binding = current.target.binding {
                fields["listener_id"] = owner.id.listenerID
                fields["expected_authority"] = authority.wireValue
                fields["expected_binding"] = binding.wireValue
            } else if current.target.authority != nil { return }
            emit(fields, from: .directory)
        }
    }

    // Selection and visit changes never settle submitted daemon mutations.
}
