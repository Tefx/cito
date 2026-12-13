import AppKit

final class WorkspaceView: NSView {
    let reader = MessageReaderView(frame: .zero)
    let selectionActions = NSView()
    let readerDivider = roundedView(.zero, radius: 0, color: .separatorColor)
    var onResize: (() -> Void)?
    var reading = false
    var compact: Bool { bounds.width < 720 }
    var listWidth: CGFloat { min(320, max(248, (bounds.width * 0.32).rounded())) }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        onResize?()
    }
}

extension Companion {
    var workspaceView: WorkspaceView? { directoryPanel?.contentView as? WorkspaceView }

    enum ActivityBulkIntent {
        case markRead, clearHistory

        var operation: String { self == .markRead ? "mark_activity_read" : "clear_activity_history_protected" }
        var title: String { self == .markRead ? "Mark All Read" : "Clear History" }

        func token(in bulk: ProtectedActivityBulk?) -> String? {
            self == .markRead ? bulk?.markReadToken : bulk?.clearHistoryToken
        }
    }

    private var activityAuthorities: [Hub] {
        hubs.filter { $0.enabled && (directoryHub.isEmpty || $0.name == directoryHub) }.sorted { $0.name < $1.name }
    }

    func activityBulkCount(_ intent: ActivityBulkIntent) -> Int {
        guard pendingBulkActivityRequest == nil, activeDirectoryMode == .activity, matchesActivityProjection,
              intent.token(in: activityProjection.protectedBulk) != nil else { return 0 }
        return intent == .markRead ? activityUnreadCount : activityTotal ?? 0
    }

    func confirmActivityBulk(_ intent: ActivityBulkIntent) {
        let invokerID = intent == .markRead ? "activity_mark_all_read" : "activity_clear"
        guard !activityClearConfirm, let bar = directoryFacetBar, let invoker = directoryFacetControls[invokerID],
              let snapshot = intent.token(in: activityProjection.protectedBulk),
              activityBulkCount(intent) > 0 else { return }
        let count = activityBulkCount(intent)
        let unread = activityUnreadCount
        let authorities = activityAuthorities
        let scope = workspaceNavigation.scope
        let revision = workspaceNavigation.scopeRevision
        let visit = directoryVisitGeneration
        let filter = scope.activeActivityFilter == .me ? "For Me" : scope.activeActivityFilter == .unread ? "Unread" : "All Activity"
        let accounts = authorities.map { hub in
            let user = hub.user.flatMap { $0.isEmpty ? nil : $0 } ?? (hub.is_builtin == true ? "local account" : "account not shown")
            return "\(hub.name) (\(user))"
        }
        let search = scope.directoryQuery.isEmpty ? "None" : scope.directoryQuery
        let consequence = intent == .markRead ? "Mark \(unread) unread inbox messages read across devices. No history will be removed." :
            "Remove \(count) local history records and mark \(unread) unread inbox messages read across devices. Agent work is not removed."
        let description = "Hub and account: \(accounts.isEmpty ? "Unavailable" : accounts.joined(separator: ", "))\nFilter: \(filter) · Search: \(search)\n\(consequence)"
        let viewport = NSScrollView()
        viewport.identifier = NSUserInterfaceItemIdentifier("activity_clear_confirm_viewport")
        viewport.drawsBackground = false
        viewport.hasVerticalScroller = true
        viewport.autohidesScrollers = true
        let label = textLabel(description, .zero, size: 12, weight: .medium)
        label.identifier = NSUserInterfaceItemIdentifier("activity_clear_confirm_label")
        label.isSelectable = true
        label.maximumNumberOfLines = 0
        label.lineBreakMode = .byWordWrapping
        label.toolTip = description
        let document = NSView()
        document.addSubview(label)
        viewport.documentView = document
        let cancel = MenuControl("Cancel", frame: NSRect(x: 0, y: 0, width: 0, height: 24))
        cancel.identifier = NSUserInterfaceItemIdentifier("activity_clear_confirm_cancel")
        cancel.pressed = { [weak self] in self?.handleDirectoryKey("escape") }
        let commit = MenuControl(intent.title, frame: NSRect(x: 0, y: 0, width: 0, height: 24))
        commit.identifier = NSUserInterfaceItemIdentifier("activity_clear_confirm_commit")
        if intent == .clearHistory { commit.style = .destructive }
        commit.pressed = { [weak self] in
            guard let self, self.activityClearConfirm else { return }
            self.dismissActivityBulkConfirmation()
            guard self.directoryVisible, self.matchesActivityProjection, self.workspaceNavigation.scopeRevision == revision,
                  self.directoryVisitGeneration == visit, self.pendingBulkActivityRequest == nil,
                  self.activityProjection.protectedBulk?.supported == true,
                  self.activityAuthorities.count == authorities.count,
                  zip(authorities, self.activityAuthorities).allSatisfy({ $0.name == $1.name && $0.sharesChannelAuthority(with: $1) }) else {
                self.settleDirectoryAction("The activity scope changed. Review it and confirm again.")
                return
            }
            self.submitActivityBulk(intent, snapshot: snapshot, scope: scope)
        }
        activityClearConfirmation = .init(invoker: invoker)
        for view in [viewport, cancel, commit] { bar.addSubview(view) }
        updateDirectoryFacetStyles()
        directoryPanel?.makeFirstResponder(cancel)
    }

    func dismissActivityBulkConfirmation() {
        guard let confirmation = activityClearConfirmation else { return }
        activityClearConfirmation = nil
        updateDirectoryFacetStyles()
        directoryPanel?.makeFirstResponder(confirmation.invoker)
    }

    private func submitActivityBulk(_ intent: ActivityBulkIntent, snapshot: String, scope: WorkspaceNavigation.Scope) {
        let request = UUID().uuidString
        pendingBulkActivityRequest = request
        emit(["op": intent.operation, "request_id": request, "hub": scope.directoryHub,
              "filter": scope.activeActivityFilter.rawValue, "query": scope.directoryQuery, "activity_snapshot": snapshot], from: .directory)
    }

    func layoutBulkConfirmation(in bar: NSView) {
        let id = "activity_clear_confirm"
        let mounted = bar.subviews.filter { $0.identifier?.rawValue.hasPrefix(id) == true }
        guard activityClearConfirm else { mounted.forEach { $0.removeFromSuperview() }; return }
        guard let viewport = mounted.first as? NSScrollView, let document = viewport.documentView,
              let label = document.subviews.first as? NSTextField else { return }
        layoutBar(in: bar, y: 4, height: 24, trailing: Array(mounted.dropFirst()))
        viewport.frame = NSRect(x: 16, y: 32, width: max(0, bar.bounds.width - 32), height: max(0, bar.bounds.height - 36))
        let width = viewport.contentSize.width
        let height = label.measuredHeight(forWidth: width)
        let initial = document.frame.isEmpty
        document.frame.size = NSSize(width: width, height: max(height, viewport.contentSize.height))
        label.frame = NSRect(x: 0, y: document.bounds.height - height, width: width, height: height)
        if initial { viewport.contentView.scroll(to: NSPoint(x: 0, y: document.bounds.height - viewport.contentSize.height)) }
    }

    var selectedActivity: ActivityItem? {
        guard activeDirectoryMode == .activity, activityFilteredItems.indices.contains(directorySelectedIndex) else { return nil }
        return activityFilteredItems[directorySelectedIndex]
    }

    var showingCompactReader: Bool {
        workspaceView?.compact == true && workspaceView?.reading == true && selectedActivity != nil && matchesActivityProjection
    }

    func exitActivityReader() {
        workspaceView?.reading = false
        if composerReplySignalId != nil, !hasUnsavedComposerText { closeComposer(restoringFocus: false) }
    }

    func backToActivityList() {
        guard (directoryPanel?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true else { return }
        exitActivityReader()
        layoutWorkspaceChrome()
        if let table = directoryTableView, selectedActivity != nil {
            table.scrollRowToVisible(directorySelectedIndex)
            directoryPanel?.makeFirstResponder(table)
        }
    }

    func openActivitySelection(_ row: Int, editing: Bool) {
        guard activeDirectoryMode == .activity, matchesActivityProjection, !activityClearConfirm,
              activityFilteredItems.indices.contains(row), row == directorySelectedIndex,
              let item = selectedActivity else { return }
        workspaceView?.reading = true
        if item.message_truncated == true, activityBody?.identity != item.activityIdentity { requestActivityBody(item) }
        refreshMessageReader()
        layoutWorkspaceChrome()
        if editing && item.replyTarget != nil && !hasUnsavedComposerText { replyToActivity(item) }
        else if workspaceView?.compact == true { directoryPanel?.makeFirstResponder(workspaceView?.reader.back) }
    }

    func refreshMessageReader() {
        guard directoryVisible || renderingForInspection, let reader = workspaceView?.reader else { return }
        guard let selected = selectedActivity, matchesActivityProjection else {
            reader.show(nil, waiting: false, commands: [])
            return
        }
        let item = presentedActivity(selected)
        let identity = item.activityIdentity
        func command(_ name: String, _ id: String, enabled: Bool = true,
                     run: @escaping (Companion, ActivityItem, MenuControl) -> Void) -> MessageReaderView.Action {
            .init(title: name, id: "\(id):\(identity.controlID)", enabled: enabled && !activityClearConfirm) { [weak self] control in
                guard let self, self.directoryVisible, self.matchesActivityProjection, !self.activityClearConfirm,
                      let current = self.selectedActivity, current.activityIdentity == identity else { return }
                run(self, self.presentedActivity(current), control)
            }
        }
        var commands = [
            command("Copy", "reader_copy", enabled: pendingMessageCopy == nil && (item.message_truncated != true || activitySnapshot != nil)) { app, item, _ in app.copyActivity(item) },
            command("Details", "activity_details") { app, item, _ in app.showActivityDetails(item) },
            command("Remove", "reader_remove", enabled: canDeleteActivity) { app, item, _ in app.deleteActivity(item) }
        ]
        if item.isIncomingHuman {
            commands.insert(command("Reply", "reader_reply", enabled: item.replyTarget != nil) { app, item, _ in app.replyToActivity(item) }, at: 0)
        }
        if item.isUnreadHuman {
            commands.insert(command("Mark Read", "mark_read_activity", enabled: canMarkActivityRead) { app, item, _ in app.markActivityRead(item) }, at: 2)
        }
        var waiting = false
        if item.message_truncated == true {
            if case .pending = activityBody { waiting = true }
            commands.append(command("Load Full Message", "expand_activity", enabled: !waiting && activitySnapshot != nil) { app, item, _ in app.requestActivityBody(item) })
        }
        reader.show(item, waiting: waiting, commands: commands)
        reader.copyButton(for: identity)?.showFeedback(key: item.copyFeedbackKey)
    }

    private func showActivityDetails(_ item: ActivityItem) {
        let address = item.target_display_address.flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 }
        let scopedID = item.target_scoped_id.flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 }
        let details = ["Hub: \(item.hub)", "Signal ID: \(item.signal_id)", "From: \(item.from_scoped_id ?? item.readerSender)",
                       "To: \(address ?? scopedID ?? item.readerDestination)",
                       address != nil && scopedID != address ? scopedID.map { "Target ID: \($0)" } : nil,
                       "Time: \(item.created_at)",
                       item.in_reply_to.map { "Parent: \($0.wrappedValue)" }].compactMap { $0 }.joined(separator: "\n")
        let recovery: (() -> Void)?
        if item.activityHeldReason != nil || item.replyUnavailable {
            // Retained mail may outlive the live connection or the configured profile.
            let hub = resolvedSettingsHubs.first { $0.name == item.hub }
            let live = hubs.first { $0.name == item.hub }
            func unchanged(_ before: Hub?, _ after: Hub?) -> Bool {
                guard let before, let after else { return before == nil && after == nil }
                return before.enabled == after.enabled && before.sharesChannelAuthority(with: after)
            }
            let visit = directoryVisitGeneration
            let revision = workspaceNavigation.scopeRevision
            recovery = { [weak self] in
                guard let self, self.directoryVisible, self.directoryVisitGeneration == visit,
                      self.workspaceNavigation.scopeRevision == revision, self.matchesActivityProjection,
                      self.selectedActivity?.activityIdentity == item.activityIdentity else { return }
                let current = self.resolvedSettingsHubs.first { $0.name == item.hub }
                guard unchanged(hub, current), unchanged(live, self.hubs.first { $0.name == item.hub }) else { return }
                if let current {
                    self.openHubSettings(hub: current.name, edit: current.readiness.recovery == .editHub)
                } else {
                    self.openSettingsPanel(tab: .hubs)
                }
            }
        } else { recovery = nil }
        showWorkspaceText(title: "Message Details", text: details, recovery: recovery)
    }
}
