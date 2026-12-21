import AppKit

extension Companion {
    var canDeleteActivity: Bool { hasDeletionProjection && !activityClearConfirm }

    func deleteActivity(_ item: ActivityItem, from invoker: NSView? = nil) {
        guard directoryVisible, canDeleteActivity, let current = selectedActivity,
              current.activityIdentity == item.activityIdentity, let snapshot = activitySnapshot else { return }
        func submit(_ app: Companion) {
            app.emit(["op":"clear_activity_history", "hub":current.hub, "signal_id":current.signal_id,
                      "activity_snapshot":snapshot], from: .directory, deletion: .exact(current.activityIdentity))
            app.refreshMessageReader()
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

    func setReaderCopyHelp(_ message: String?, for item: ActivityItem) {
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
              !activityClearConfirm, !activityDeletionPending(for: item), let snapshot = activitySnapshot else { return }
        workspaceView?.attemptedActivityBody = item.activityIdentity
        workspaceView?.reader.setTransferNotice(nil, for: item.activityIdentity)
        let request = UUID().uuidString
        activityBody = .pending(identity: item.activityIdentity, request: request)
        emit(["op":"read_activity_message", "hub":item.hub, "signal_id":item.signal_id, "request_id":request, "activity_snapshot":snapshot], from: .directory)
    }

    var canMarkActivityRead: Bool {
        activeDirectoryMode == .activity && activityResultsUsable && !activityClearConfirm
    }

    func activityAcknowledgement(for item: ActivityItem) -> [String: Any]? {
        guard !activityDeletionPending(for: item) else { return nil }
        if let action = item.unreadAcknowledgement { return action }
        // Only a legacy projection lacks the page coordinates and row fences.
        guard activityProjection.activityOffset == nil, item.isUnreadHuman else { return nil }
        return item.activityIdentity.acknowledgement(expectedRowGeneration: nil)
    }

    func markActivityRead(_ item: ActivityItem) {
        guard canMarkActivityRead, let current = selectedActivity, current.activityIdentity == item.activityIdentity,
              current.isUnreadHuman, current.row_generation == item.row_generation,
              let action = activityAcknowledgement(for: item) else { return }
        emit(action, from: .directory)
    }

    func presentedActivity(_ item: ActivityItem) -> ActivityItem {
        guard item.message_truncated == true, case let .expanded(identity, message) = activityBody,
              identity == item.activityIdentity else { return item }
        var result = item
        result.message = message
        result.message_truncated = false
        return result
    }

    func resetActivitySelection() {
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
