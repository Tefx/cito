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

struct DirectoryRenameSheet {
    let alert: NSAlert
    let input: EntryField
    let authority: Hub
    let peer: RemotePeer
    var validationError: String?
}

extension Companion: NSTableViewDataSource, NSTableViewDelegate {
    func updateDirectorySelectionActions() {
        guard let root = workspaceView else { return }
        let bar = root.selectionActions
        guard case .peer(let peer) = selectedDirectoryResult else {
            bar.subviews.filter { $0 !== root.selectionTitle }.forEach { $0.removeFromSuperview() }
            return
        }
        let id = peer.directoryControlID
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
                      current.directoryControlID == id else { return }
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
                      current.directoryControlID == id, current.directoryCopyAddress.utf8.elementsEqual(address.utf8) else { return }
                self.copyPeer(current, control: button)
            }
        }
        if menu != nil, !existing.contains(where: { $0.identifier?.rawValue == moreID }) {
            let more = mount("Actions…", id: moreID)
            more.pressed = { [weak self] in
                guard let self, case .peer(let current) = self.selectedDirectoryResult, current.directoryControlID == id else { return }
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
                control.isEnabled = enabled && (control.identifier?.rawValue != "copy_dir:\(peer.directoryControlID)" || !peer.directoryCopyAddress.isEmpty)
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

    func showDirectorySelectionMenu() -> Bool {
        if activeDirectoryMode == .activity {
            guard let item = selectedActivity, let table = directoryTableView, !table.isHiddenOrHasHiddenAncestor,
                  let menu = activityMenu(for: item) else { return false }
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
              let more = workspaceView?.selectionActions.subviews.first(where: { $0.identifier?.rawValue == "more_dir:\(peer.directoryControlID)" }) as? MenuControl,
              let menu = more.menu else { return false }
        more.popUpActionMenu(menu)
        return true
    }

    func removeAddressFallback() {
        workspaceView?.selectionActions.subviews.first { $0.identifier?.rawValue == "directory_copy_fallback" }?.removeFromSuperview()
    }

    func showAddressFallback(_ address: String) {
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
        cell.currentMenu = { [weak self] in self?.activityMenu(for: item) }
    }

    private func activityMenu(for row: ActivityItem) -> NSMenu? {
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
        if canMarkActivityRead, activityAcknowledgement(for: row) != nil {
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
                          $0.scoped_id.utf8.elementsEqual(peer.scoped_id.utf8) && $0.listener_id == peer.listener_id && $0.hub == name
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
        add("Rename…", canUse: { row, currentHub in
            row.can_rename == true && row.session_id != nil && currentHub.enabled &&
                OptionalOpaqueString(wrappedValue: row.session_id) == .init(wrappedValue: peer.session_id) &&
                (hub.action_authority == nil || peer.local_binding != nil)
        }) { app, _ in app.renameDirectorySession(peer, on: hub) }
        add(peer.listen_mode == "manual" ? "Unpin" : "Pin", canUse: {
            $0.can_pin == true && $1.auto_listen == true && $0.listen_mode == peer.listen_mode
        }) { app, row in
            submit(app, ["op":"set_listen_mode", "listen_mode":row.listen_mode == "manual" ? "auto" : "manual"])
        }
        add(peer.scope == "workspace" ? "Only Me" : "Everyone", canUse: {
            $0.can_set_scope == true && $1.auth_mode == "oidc" && $1.supports_workspace_scope == true &&
                $1.readiness == .connected && $0.scope == peer.scope &&
                $0.scope_generation == peer.scope_generation && (peer.scope_generation != nil || hub.action_authority == nil)
        }) { app, row in
            var action: [String: Any] = ["op":"set_scope", "scope":row.scope == "workspace" ? "self" : "workspace"]
            action["expected_scope_generation"] = peer.scope_generation
            submit(app, action)
        }
        add("Stop", canUse: { row, currentHub in
            row.can_stop == true && row.session_id != nil && currentHub.enabled &&
                OptionalOpaqueString(wrappedValue: row.session_id) == .init(wrappedValue: peer.session_id)
        }) { app, row in
            guard let session = row.session_id else { return }
            submit(app, ["op":"unlisten_session", "harness":row.harness, "session_id":session])
        }
        return menu.items.isEmpty ? nil : menu
    }

    private func canCommitDirectoryRename(_ rename: DirectoryRenameSheet) -> Bool {
        let hub = rename.authority.name
        return directoryResultsUsable && !draftEditFenceActive &&
            (directoryHub.isEmpty || directoryHub == hub) && serverDirectoryHub == directoryHub &&
            hubs.contains { $0.name == hub && $0.enabled && $0.action_authority == rename.authority.action_authority &&
                rename.authority.sharesChannelAuthority(with: $0) } &&
            directoryFilteredPeers.contains {
                $0.hub == hub && $0.scoped_id.utf8.elementsEqual(rename.peer.scoped_id.utf8) && $0.listener_id == rename.peer.listener_id &&
                    $0.harness == rename.peer.harness && OptionalOpaqueString(wrappedValue: $0.session_id) == .init(wrappedValue: rename.peer.session_id) &&
                    $0.local_binding == rename.peer.local_binding &&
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
                    var action: [String: Any] = ["op":"rename_session", "hub":rename.authority.name,
                        "harness":rename.peer.harness, "session_id":session, "title":title]
                    if let authority = rename.authority.action_authority, let binding = rename.peer.local_binding {
                        action["listener_id"] = rename.peer.listener_id
                        action["expected_authority"] = authority.wireValue
                        action["expected_binding"] = binding.wireValue
                    }
                    self.emit(action, from: .directory)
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

    func messageAction(for peer: RemotePeer) -> (() -> Void)? {
        guard peer.harness != "human" || peer.is_self_principal != true else { return nil }
        return { [weak self] in
            self?.openComposer(target: peer.scoped_id, hub: peer.hub ?? "", displayTarget: peer.display_address)
        }
    }

    // Selection and visit changes never settle submitted daemon mutations.
}
