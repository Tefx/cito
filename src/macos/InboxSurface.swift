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
        guard !activityClearConfirm, let bar = directoryFacetBar, let snapshot = intent.token(in: activityProjection.protectedBulk),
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
        label.lineBreakMode = .byCharWrapping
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
            self.activityClearConfirmation = nil
            defer { self.updateDirectoryFacetStyles() }
            guard self.directoryVisible, self.workspaceNavigation.scopeRevision == revision,
                  self.directoryVisitGeneration == visit, self.pendingBulkActivityRequest == nil,
                  self.activityProjection.protectedBulk?.supported == true,
                  self.activityAuthorities.count == authorities.count,
                  zip(authorities, self.activityAuthorities).allSatisfy({ $0.name == $1.name && $0.sharesChannelAuthority(with: $1) }) else {
                self.settleDirectoryAction("The activity scope changed. Review it and confirm again.")
                return
            }
            self.submitActivityBulk(intent, snapshot: snapshot, scope: scope)
        }
        activityClearConfirmation = .init(snapshot: snapshot, count: count)
        for view in [viewport, cancel, commit] { bar.addSubview(view) }
        updateDirectoryFacetStyles()
        directoryPanel?.makeFirstResponder(cancel)
    }

    private func submitActivityBulk(_ intent: ActivityBulkIntent, snapshot: String, scope: WorkspaceNavigation.Scope) {
        let request = UUID().uuidString
        pendingBulkActivityRequest = request
        directoryActionOwner = bannerOwner(surface: .directory, op: intent.operation, hub: scope.directoryHub,
                                           requestID: request, inlineTarget: .directoryAction)
        clearDirectoryActionError()
        emit(["op": intent.operation, "request_id": request, "hub": scope.directoryHub,
              "filter": scope.activeActivityFilter.rawValue, "query": scope.directoryQuery, "activity_snapshot": snapshot], from: .directory)
        // [DEFER_TO_CONSOLIDATE] Add both protected operations to Companion's
        // receipt-expiry registry and remove this step-local deadline.
        let timeout = headless ? ProcessInfo.processInfo.environment["CITO_UI_RECEIPT_TIMEOUT"].flatMap(Double.init) ?? 120 : 120
        DispatchQueue.main.asyncAfter(deadline: .now() + (timeout.isFinite && timeout > 0 ? timeout : 120)) { [weak self] in
            guard let self, self.pendingBulkActivityRequest == request else { return }
            self.pendingBulkActivityRequest = nil
            guard self.latestDirectoryActionRequestId == request else { return }
            self.settleDirectoryAction("No confirmation was received. Check Activity before retrying.")
        }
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

    func backToActivityList() {
        workspaceView?.reading = false
        layoutWorkspaceChrome()
        if let table = directoryTableView, let item = selectedActivity,
           let index = activityFilteredItems.firstIndex(where: { $0.activityIdentity == item.activityIdentity }) {
            table.scrollRowToVisible(index)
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
            .init(title: name, id: "\(id):\(identity)", enabled: enabled) { [weak self] control in
                guard let self, self.directoryVisible, self.matchesActivityProjection, !self.activityClearConfirm,
                      let current = self.selectedActivity, current.activityIdentity == identity else { return }
                run(self, self.presentedActivity(current), control)
            }
        }
        var commands = [
            command("Reply", "reader_reply", enabled: item.replyTarget != nil) { app, item, _ in app.replyToActivity(item) },
            command("Copy", "reader_copy") { $0.copyActivity($1, control: $2) },
            command("Details", "activity_details") { app, item, _ in app.showActivityDetails(item) },
            command("Remove", "reader_remove", enabled: canDeleteActivity) { app, item, _ in app.deleteActivity(item) }
        ]
        if item.isUnreadHuman {
            commands.insert(command("Mark Read", "mark_read_activity", enabled: canMarkActivityRead) { app, item, _ in app.markActivityRead(item) }, at: 2)
        }
        var waiting = false
        if item.message_truncated == true {
            if case .pending = activityBody { waiting = true }
            commands.append(command("Load Full Message", "expand_activity", enabled: !waiting && activitySnapshot != nil) { app, item, _ in app.requestActivityBody(item) })
        }
        reader.show(item, waiting: waiting, commands: commands)
    }

    private func showActivityDetails(_ item: ActivityItem) {
        let details = ["Hub: \(item.hub)", "Signal ID: \(item.signal_id)", "From: \(item.from_scoped_id ?? item.readerSender)",
                       "To: \(item.target_scoped_id ?? item.readerDestination)", "Time: \(item.created_at)",
                       item.in_reply_to.map { "Parent: \($0)" }].compactMap { $0 }.joined(separator: "\n")
        let recovery: (() -> Void)?
        if item.activityHeldReason != nil, let hub = activityAuthorities.first(where: { $0.name == item.hub }) {
            let visit = directoryVisitGeneration
            let revision = workspaceNavigation.scopeRevision
            recovery = { [weak self] in
                guard let self, self.directoryVisible, self.directoryVisitGeneration == visit,
                      self.workspaceNavigation.scopeRevision == revision, self.selectedActivity?.activityIdentity == item.activityIdentity,
                      let current = self.activityAuthorities.first(where: { $0.name == hub.name }),
                      hub.sharesChannelAuthority(with: current) else { return }
                self.openHubSettings(hub: current.name, edit: current.readiness.recovery == .editHub)
            }
        } else { recovery = nil }
        showWorkspaceText(title: "Message Details", text: details, recovery: recovery)
    }
}
