import AppKit

final class WorkspaceView: NSView {
    let reader = MessageReaderView(frame: .zero)
    let emptyState = WorkspaceEmptyState()
    let selectionActions = NSView()
    let selectionTitle = textLabel("", .zero, size: CitoMetrics.sectionFont.pointSize, weight: .semibold)
    let readerDivider = roundedView(.zero, radius: 0, color: .separatorColor)
    var onResize: (() -> Void)?
    var onWindowUpdate: (() -> Void)?
    var reading = false
    var compact: Bool { bounds.width < 720 }
    var listWidth: CGFloat { min(480, max(308, (bounds.width * 0.43).rounded())) }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        let center = NotificationCenter.default
        if let window { center.removeObserver(self, name: NSWindow.didUpdateNotification, object: window) }
        if let newWindow {
            center.addObserver(self, selector: #selector(windowDidUpdate), name: NSWindow.didUpdateNotification, object: newWindow)
        }
        super.viewWillMove(toWindow: newWindow)
    }

    @objc private func windowDidUpdate() { onWindowUpdate?() }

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
        guard pendingBulkActivityRequest == nil, activeDirectoryMode == .activity, activityResultsUsable,
              intent.token(in: activityProjection.protectedBulk) != nil else { return 0 }
        return intent == .markRead ? activityUnreadCount : activityTotal ?? 0
    }

    func updateActivityBulkMenu(_ control: MenuControl) {
        let menu = NSMenu(title: "List Actions")
        let authorities = activityAuthorities
        let scope = workspaceNavigation.scope
        let revision = workspaceNavigation.scopeRevision
        let visit = directoryVisitGeneration
        let unread = activityUnreadCount
        for intent: ActivityBulkIntent in [.markRead, .clearHistory] {
            let count = activityBulkCount(intent)
            let snapshot = intent.token(in: activityProjection.protectedBulk)
            menu.addCommand(intent.title, enabled: count > 0 && snapshot != nil) { [weak self, weak control] in
                guard let self, let snapshot, self.activeDirectoryMode == .activity,
                      self.directoryVisible, self.directoryVisitGeneration == visit, self.workspaceNavigation.scopeRevision == revision,
                      self.activityResultsUsable, !self.showingCompactReader, self.pendingBulkActivityRequest == nil,
                      self.activityProjection.protectedBulk?.supported == true, self.hasActivityAuthorities(authorities) else { return }
                self.confirmActivityBulk(intent, snapshot: snapshot, count: count, unread: unread, authorities: authorities,
                                         scope: scope, revision: revision, visit: visit, invoker: control)
            }
        }
        control.menu = menu
        control.isEnabled = menu.items.contains(where: \.isEnabled)
        control.toolTip = activityProjection.protectedBulk?.supported == true ? "List Actions" :
            "List actions require a newer Cito daemon. Individual message actions remain available."
    }

    private func hasActivityAuthorities(_ authorities: [Hub]) -> Bool {
        let current = activityAuthorities
        return current.count == authorities.count &&
            zip(authorities, current).allSatisfy { $0.name == $1.name && $0.sharesChannelAuthority(with: $1) }
    }

    private func confirmActivityBulk(_ intent: ActivityBulkIntent, snapshot: String, count: Int, unread: Int,
                                     authorities: [Hub], scope: WorkspaceNavigation.Scope, revision: Int, visit: Int,
                                     invoker: NSView?) {
        guard let window = directoryPanel, confirmationSheet == nil else { return }
        let filter = scope.activeActivityFilter == .me ? "For Me" : scope.activeActivityFilter == .unread ? "Unread" : "All Activity"
        let accounts = authorities.map { hub in
            let user = hub.user.flatMap { $0.isEmpty ? nil : $0 } ?? (hub.is_builtin == true ? "local account" : "account not shown")
            return "\(hub.name) (\(user))"
        }
        let search = scope.directoryQuery.isEmpty ? "None" : scope.directoryQuery
        let consequence = intent == .markRead ? "Mark \(unread) unread inbox messages read across devices. No history will be removed." :
            "Remove \(count) local history records and mark \(unread) unread inbox messages read across devices. Agent work is not removed."
        let description = "Hub and account: \(accounts.isEmpty ? "Unavailable" : accounts.joined(separator: ", "))\nFilter: \(filter) · Search: \(search)\n\(consequence)"
        let alert = makeConfirmationAlert(title: "\(intent.title)?", detail: description,
            confirm: intent.title, destructive: intent == .clearHistory)
        let binding = ConfirmationSheet.Binding(isCurrent: { [weak self] in
            guard let self else { return false }
            return directoryVisible && activityResultsUsable && workspaceNavigation.scopeRevision == revision &&
                directoryVisitGeneration == visit && pendingBulkActivityRequest == nil &&
                activityProjection.protectedBulk?.supported == true && hasActivityAuthorities(authorities)
        }, showStaleNotice: { [weak self] in
            self?.settleDirectoryAction("The activity scope changed. Review it and confirm again.")
        })
        presentConfirmationSheet(alert, over: window, from: invoker, binding: binding) { [weak self] confirmed in
            self?.refreshMessageReader()
            if confirmed { self?.submitActivityBulk(intent, snapshot: snapshot, scope: scope) }
        }
    }

    func dismissActivityBulkConfirmation() {
        cancelConfirmationSheet(for: directoryPanel)
    }

    private func submitActivityBulk(_ intent: ActivityBulkIntent, snapshot: String, scope: WorkspaceNavigation.Scope) {
        let request = UUID().uuidString
        pendingBulkActivityRequest = request
        emit(["op": intent.operation, "request_id": request, "hub": scope.directoryHub,
              "filter": scope.activeActivityFilter.rawValue, "query": scope.directoryQuery, "activity_snapshot": snapshot], from: .directory)
    }

    var selectedActivity: ActivityItem? {
        guard activeDirectoryMode == .activity, activityFilteredItems.indices.contains(directorySelectedIndex) else { return nil }
        return activityFilteredItems[directorySelectedIndex]
    }

    var composerRepliesToSelection: Bool {
        guard let selectedActivity else { return false }
        return composerState.draft?.replyIdentity == selectedActivity.activityIdentity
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
        workspaceView?.reading = false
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
        directoryTableView?.scrollRowToVisible(row)
        workspaceView?.reading = true
        if activityResultsUsable, item.message_truncated == true, activityBody?.identity != item.activityIdentity { requestActivityBody(item) }
        refreshMessageReader()
        layoutWorkspaceChrome()
        if composerRepliesToSelection { directoryPanel?.makeFirstResponder(composerInputField) }
        else if editing && item.replyTarget != nil && !hasUnsavedComposerText { replyToActivity(item) }
        else if workspaceView?.compact == true { directoryPanel?.makeFirstResponder(workspaceView?.reader.back) }
        updateDirectoryShortcuts()
    }

    func refreshMessageReader() {
        guard directoryVisible || renderingForInspection, let reader = workspaceView?.reader else { return }
        guard let selected = selectedActivity, matchesActivityProjection else {
            reader.show(nil, waiting: false, commands: [])
            return
        }
        let item = presentedActivity(selected)
        let identity = item.activityIdentity
        let visit = directoryVisitGeneration
        let revision = workspaceNavigation.scopeRevision
        let authority = hubs.first { $0.name == identity.hub && $0.enabled }
        func command(_ name: String, _ id: String, enabled: Bool = true, style: MenuControl.Style = .neutral,
                     run: @escaping (Companion, ActivityItem, MenuControl) -> Void) -> MessageReaderView.Action {
            .init(title: name, id: "\(id):\(identity.controlID)", enabled: enabled && activityResultsUsable, style: style) { [weak self] control in
                guard let self, self.directoryVisible, self.activityResultsUsable, !self.activityClearConfirm,
                      self.directoryVisitGeneration == visit, self.workspaceNavigation.scopeRevision == revision,
                      let current = self.selectedActivity, current.activityIdentity == identity else { return }
                let live = self.hubs.first { $0.name == identity.hub && $0.enabled }
                guard authority.map({ $0.sharesChannelAuthority(with: live) }) ?? (live == nil) else { return }
                run(self, self.presentedActivity(current), control)
            }
        }
        var commands: [MessageReaderView.Action] = []
        if item.isIncomingHuman && !composerRepliesToSelection {
            commands.append(command("Reply", "reader_reply", enabled: item.replyTarget != nil, style: .prominent) { app, item, _ in app.replyToActivity(item) })
        }
        let canCopy = pendingMessageCopy == nil && (item.message_truncated != true || activitySnapshot != nil)
        commands.append(command("Copy", "reader_copy", enabled: canCopy) { app, item, _ in app.copyActivity(item) })
        commands.append(command("Details", "activity_details") { app, item, _ in app.showActivityDetails(item) })
        var messageActions = command("Message Actions…", "reader_actions") { _, _, control in
            if let menu = control.menu { control.popUpActionMenu(menu) }
        }
        let menu = NSMenu(title: "Message Actions")
        let menuID = messageActions.id
        if item.isUnreadHuman {
            let mark = command("Mark Read", "mark_read_activity", enabled: canMarkActivityRead) { app, item, _ in app.markActivityRead(item) }
            menu.addCommand(mark.title, enabled: mark.enabled) { [weak reader] in
                if let control = reader?.commandControl(menuID) { mark.run(control) }
            }
        }
        let remove = command("Remove…", "reader_remove", enabled: canDeleteActivity) { app, item, control in
            app.deleteActivity(item, from: control)
        }
        menu.addCommand(remove.title, enabled: remove.enabled) { [weak reader] in
            if let control = reader?.commandControl(menuID) { remove.run(control) }
        }
        messageActions.menu = menu
        messageActions.enabled = menu.items.contains(where: \.isEnabled)
        commands.append(messageActions)
        let waiting: Bool
        if case .pending(let pendingIdentity, _) = activityBody { waiting = pendingIdentity == identity }
        else { waiting = false }
        if item.message_truncated == true {
            commands.append(command("Load Full Message", "expand_activity", enabled: !waiting && activitySnapshot != nil) { app, item, _ in app.requestActivityBody(item) })
        }
        reader.show(item, waiting: waiting, commands: commands,
                    owner: .init(visit: visit, scopeRevision: revision, hub: authority))
        reader.copyButton(for: identity)?.showFeedback(key: item.copyFeedbackKey)
    }

    private func showActivityDetails(_ item: ActivityItem) {
        let address = item.target_display_address.flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 }
        let scopedID = item.target_scoped_id.flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 }
        let details = ["Hub: \(item.hub)", "Signal ID: \(item.signal_id)", "From: \(item.from_scoped_id ?? item.readerSender)",
                       "To: \(address ?? scopedID ?? item.readerDestination)",
                       address != nil && scopedID != address ? scopedID.map { "Target ID: \($0)" } : nil,
                       item.from_scoped_id == nil ? nil : "Sender: \(item.readerSender)",
                       item.from_host_name.isEmpty ? nil : "From device: \(item.from_host_name)",
                       "Time: \(item.created_at)",
                       item.in_reply_to.map { "Parent: \($0.wrappedValue)" },
                       item.message_truncated == true ? "\nMessage preview:" : "\nOriginal message:",
                       item.message].compactMap { $0 }.joined(separator: "\n")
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
