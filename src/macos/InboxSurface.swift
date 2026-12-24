import AppKit

final class WorkspaceView: NSView {
    let reader = MessageReaderView(frame: .zero)
    let emptyState = WorkspaceEmptyState()
    let inspector = DirectoryInspector()
    let inspect = MenuControl("Inspect…", frame: NSRect(x: 0, y: 0, width: 0, height: 22))
    let addressFallback = DirectoryCopyField(string: "")
    let approvals = InboxApprovalsView()
    let composerScroll = WorkspaceScrollView(id: "directory_composer")
    let cancelComposer = MenuControl("Cancel", frame: NSRect(x: 0, y: 0, width: 0, height: 24), radius: 6)
    let focusComposer = MenuControl("Message", frame: NSRect(x: 0, y: 0, width: 0, height: 24), leadingSymbol: "bubble.left")
    let readerDivider = roundedView(.zero, radius: 0, color: .separatorColor)
    var onResize: (() -> Void)?
    var onWindowUpdate: (() -> Void)?
    var reading = false
    var inspecting = false
    var onInspectShortcut: (() -> Bool)?
    var managementObservation: NSObjectProtocol?
    private weak var revealedFocus: NSView?
    #if CITO_HEADLESS_ORACLE
    var detailScrollViews: [OracleScrollView] { [inspector, composerScroll, approvals, reader.scroll] }
    #endif

    deinit {
        if let managementObservation { NotificationCenter.default.removeObserver(managementObservation) }
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection([.command, .shift, .control, .option])
        if flags == [.command], event.charactersIgnoringModifiers?.lowercased() == "i",
           onInspectShortcut?() == true { return true }
        return super.performKeyEquivalent(with: event)
    }
    var activityContinuationRequest: String?
    // One automatic attempt per selection presentation; failures leave a manual retry.
    var attemptedActivityBody: ActivityIdentity?
    var compact: Bool { bounds.width < 720 }
    var compactDirectory: Bool { bounds.width < 600 }
    var listWidth: CGFloat { min(480, max(308, (bounds.width * 0.43).rounded())) }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        let center = NotificationCenter.default
        if let window { center.removeObserver(self, name: NSWindow.didUpdateNotification, object: window) }
        if let newWindow {
            center.addObserver(self, selector: #selector(windowDidUpdate), name: NSWindow.didUpdateNotification, object: newWindow)
        }
        super.viewWillMove(toWindow: newWindow)
    }

    @objc private func windowDidUpdate() {
        onWindowUpdate?()
        revealFocusedControl()
    }

    func revealFocusedControl() {
        let focus = window?.firstResponder as? NSView
        let ownField = (focus as? NSTextView)?.delegate as? NSTextField
        let view = ownField ?? focus
        guard view !== revealedFocus else { return }
        revealedFocus = view
        if let view, view.enclosingScrollView is WorkspaceScrollView { view.scrollToVisible(view.bounds) }
    }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        onResize?()
    }
}

// The cards are a sibling of the history list and reader, never an Activity row.
final class InboxApprovalsView: WorkspaceScrollView {
    private let content = WorkspaceDocument()
    private let heading = NSTextField(labelWithString: "Management Approvals")
    private var cards: [ManagementApproval.ID: ApprovalCardView] = [:]

    init() {
        super.init(id: "inbox_approvals")
        documentView = content
        isHidden = true
        setAccessibilityLabel("Management Approvals")
        heading.font = .systemFont(ofSize: 13, weight: .semibold)
        content.addSubview(heading)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    func removeCards() {
        cards.values.forEach { $0.removeFromSuperview() }
        cards.removeAll()
    }

    func layoutCards(_ approvals: [ManagementApproval], pendingCount: Int, focusReturn: NSView?,
                     inFlight: (ManagementApproval) -> Bool,
                     decide: @escaping (ManagementApproval, ApprovalDecision) -> Bool) -> CGFloat {
        let inset = CitoMetrics.sectionGap
        let width = max(1, viewportWidth - 2 * inset)
        var next: [ManagementApproval.ID: ApprovalCardView] = [:]
        heading.stringValue = "Management Approvals · \(pendingCount) pending"
        heading.frame = NSRect(x: inset, y: 4, width: width, height: 20)
        var y = heading.frame.maxY + CitoMetrics.relatedGap
        for approval in approvals where next[approval.id] == nil {
            let deciding = inFlight(approval)
            let card: ApprovalCardView
            if let existing = cards[approval.id], existing.frame.width == width, existing.approval.sameReview(as: approval) {
                card = existing
                card.focusReturnView = focusReturn
                card.update(settlement: approval.settlement, decisionInFlight: deciding)
            } else {
                card = ApprovalCardView(approval: approval, width: width,
                    decisionInFlight: deciding, focusReturnView: focusReturn, decide: decide)
            }
            if card.superview == nil { content.addSubview(card) }
            card.frame.origin = NSPoint(x: inset, y: y)
            next[approval.id] = card
            y = card.frame.maxY + CitoMetrics.relatedGap
        }
        content.frame.size = NSSize(width: viewportWidth, height: y)
        for (id, card) in cards where next[id] !== card {
            if let window, let focus = window.focusedView as? MenuControl, focus.isDescendant(of: card) {
                if let replacement = next[id], replacement.approval.sameReview(as: card.approval),
                   let action = replacement.subviews.first(where: { $0.identifier == focus.identifier }),
                   window.focusIfAvailable(action) {
                    action.scrollToVisible(action.bounds)
                } else {
                    window.focusIfAvailable(focusReturn)
                }
            }
            card.removeFromSuperview()
        }
        cards = next
        return y
    }
}

extension Companion {
    var workspaceView: WorkspaceView? { directoryPanel?.contentView as? WorkspaceView }

    func layoutInboxApprovals(in root: WorkspaceView, top: CGFloat, bottom: CGFloat) -> CGFloat {
        let offers = approvalProjection.offers.filter { directoryHub.isEmpty || $0.hub == directoryHub }
        let recent = recentApprovals.filter { directoryHub.isEmpty || $0.hub == directoryHub }
        let show = activeDirectoryMode == .activity && (!offers.isEmpty || !recent.isEmpty)
        let surface = root.approvals
        if !show, !surface.isHidden, let focus = directoryPanel?.firstResponder as? NSView,
           focus.isDescendant(of: surface) {
            directoryPanel?.focusIfAvailable(directorySearchField)
        }
        surface.isHidden = !show
        guard show else {
            if offers.isEmpty && recent.isEmpty { surface.removeCards() }
            return top
        }
        let cap = min(150, max(0, (top - bottom) * 0.42))
        surface.frame = NSRect(x: 0, y: top - cap, width: root.bounds.width, height: cap)
        let focus: NSView? = showingCompactReader ? root.reader.back : directorySearchField
        let count = directoryHub.isEmpty ? pendingApprovalCount : pendingApprovals.filter { $0.hub == directoryHub }.count
        let height = surface.layoutCards(offers + recent, pendingCount: count, focusReturn: focus,
            inFlight: { approval in
                isManagementPending(.approvalDecide, authority: approval.hub_authority,
                    subject: .approval(.init(wrappedValue: approval.settlement.approval_id)))
            }, decide: { [weak self] approval, decision in
                guard let self, directoryVisible, activeDirectoryMode == .activity, !activityClearConfirm,
                      directoryHub.isEmpty || directoryHub == approval.hub else { return false }
                return decideApproval(approval, decision: decision, from: .directory) != nil
            })
        surface.frame.size.height = min(cap, height)
        surface.frame.origin.y = top - surface.frame.height
        return surface.frame.minY
    }

    struct PendingActivityMutation {
        enum Phase { case submitted, awaitingRefresh(minQuerySeq: UInt64) }
        let target: ActivityMutationTarget
        var phase = Phase.submitted

        func refreshSequence(coveredBy hub: String) -> UInt64? {
            guard hub.isEmpty || hub == target.hub, case .awaitingRefresh(let minimum) = phase else { return nil }
            return minimum
        }
    }

    enum ActivityMutationTarget {
        case exact(ActivityIdentity)
        case bulk(ActivityBulkIntent, hub: String, filter: ActivityFilter)

        var hub: String {
            switch self {
            case .exact(let identity): return identity.hub
            case .bulk(_, let hub, _): return hub
            }
        }

        var operation: String {
            switch self {
            case .exact: return "clear_activity_history"
            case .bulk(let intent, _, _): return intent.operation
            }
        }

        var isBulk: Bool {
            if case .bulk = self { return true }
            return false
        }

        var removesHistory: Bool {
            if case .bulk(.markRead, _, _) = self { return false }
            return true
        }

        func overlaps(hub other: String) -> Bool { hub.isEmpty || other.isEmpty || hub == other }

        func covers(_ item: ActivityItem) -> Bool {
            switch self {
            case .exact(let identity): return identity == item.activityIdentity
            case .bulk(.markRead, _, _): return false
            case .bulk(.clearHistory, _, let filter):
                guard overlaps(hub: item.hub) else { return false }
                switch filter {
                case .all: return true
                case .me: return item.isIncomingHuman
                case .unread: return item.isUnreadHuman
                }
            }
        }
    }

    enum ActivityBulkIntent {
        case markRead, clearHistory

        var operation: String { self == .markRead ? "mark_activity_read" : "clear_activity_history_protected" }
        var title: String { self == .markRead ? "Mark All Read" : "Clear History" }

        func token(in bulk: ProtectedActivityBulk?) -> String? {
            self == .markRead ? bulk?.markReadToken : bulk?.clearHistoryToken
        }

        func accounts(in bulk: ProtectedActivityBulk?) -> [ProtectedActivityBulk.Account]? {
            self == .markRead ? bulk?.mark_read_accounts : bulk?.clear_history_accounts
        }
    }

    private var activityAuthorities: [Hub] {
        hubs.filter { $0.enabled && $0.hasEstablishedAuthority && (directoryHub.isEmpty || $0.name == directoryHub) }.sorted { $0.name < $1.name }
    }

    var hasPendingBulkInActivityScope: Bool {
        pendingActivityMutations.values.contains { $0.target.isBulk && $0.target.overlaps(hub: directoryHub) }
    }

    var activityNeedsFreshPage: Bool {
        pendingActivityMutations.values.contains { $0.refreshSequence(coveredBy: directoryHub) != nil }
    }

    func retireActivityMutation(_ request: String) {
        pendingActivityMutations.removeValue(forKey: request)
        receiptTimers.removeValue(forKey: request)?.invalidate()
        if request == latestDirectoryActionRequestId { directoryActionOwner = nil }
        if request == directoryActionNotice?.owner?.requestID { directoryActionNotice = nil }
    }

    private struct ActivityBulkAvailability {
        let snapshot: String
        let count: Int
        let unread: Int
        let skipped: Int
        let authorities: [Hub]
        let accounts: [ProtectedActivityBulk.Account]?
    }

    private var canUseActivityBulk: Bool {
        activeDirectoryMode == .activity && directoryVisible && activityResultsUsable &&
            !showingCompactReader && !hasPendingBulkInActivityScope
    }

    private func bulkActionAvailability(_ intent: ActivityBulkIntent) -> ActivityBulkAvailability? {
        guard canUseActivityBulk, let bulk = activityProjection.protectedBulk, let snapshot = intent.token(in: bulk) else { return nil }
        let skipped = bulk.skipped_unread_count ?? 0
        let count = intent == .markRead ? bulk.mark_read_count ?? max(0, activityUnreadCount - skipped) : activityTotal ?? 0
        let accounts = intent.accounts(in: bulk)
        let authorities = activityAuthorities.filter { hub in accounts?.contains { $0.hub == hub.name } ?? true }
        guard count > 0, hasActivityAuthorities(authorities, accounts: accounts) else { return nil }
        return .init(snapshot: snapshot, count: count, unread: activityUnreadCount, skipped: skipped, authorities: authorities, accounts: accounts)
    }

    var activityClearHistoryHelp: String? {
        let bulk = activityProjection.protectedBulk
        guard activeDirectoryMode == .activity, directoryHub.isEmpty, activityResultsUsable,
              bulk?.supported == true, bulk?.clearHistoryToken == nil, (activityTotal ?? 0) > 0 else { return nil }
        return "Clear History is unavailable across all Hubs while inactive Hubs have retained messages. Select an active Hub or remove retained messages individually."
    }

    func updateActivityBulkMenu(_ control: MenuControl) {
        let menu = NSMenu(title: "List Actions")
        let scope = workspaceNavigation.scope
        let revision = workspaceNavigation.scopeRevision
        let visit = directoryVisitGeneration
        let bulk = activityProjection.protectedBulk
        let skipped = bulk?.skipped_unread_count ?? 0
        let skippedHelp = skipped > 0 && (bulk?.mark_read_count ?? 0) == 0 && activityResultsUsable
            ? "\(skipped) unread on inactive Hubs will be skipped by Mark All Read. You can mark retained messages read individually."
            : nil
        let clearHelp = activityClearHistoryHelp
        for intent: ActivityBulkIntent in [.markRead, .clearHistory] {
            let available = bulkActionAvailability(intent)
            let help = available == nil ? [skippedHelp, intent == .clearHistory ? clearHelp : nil].compactMap { $0 }.joined(separator: " ") : ""
            menu.addCommand(intent.title, enabled: available != nil, help: help.isEmpty ? nil : help) { [weak self, weak control] in
                guard let self, let available else { return }
                let isCurrent = { [weak self] in
                    guard let self else { return false }
                    return canUseActivityBulk && directoryVisitGeneration == visit && workspaceNavigation.scopeRevision == revision &&
                        activityProjection.protectedBulk?.supported == true && hasActivityAuthorities(available.authorities, accounts: available.accounts)
                }
                guard isCurrent(), bulkActionAvailability(intent)?.snapshot == available.snapshot else {
                    showStaleActivityBulkNotice()
                    if directoryVisible { queryDirectory() }
                    return
                }
                confirmActivityBulk(intent, available: available, scope: scope, isCurrent: isCurrent, invoker: control)
            }
        }
        control.menu = menu
        control.isEnabled = menu.items.contains(where: \.isEnabled)
        let help = skippedHelp ?? clearHelp ?? (bulk?.supported == true ? nil :
            "List actions require a newer Cito daemon. Individual message actions remain available.")
        control.toolTip = help ?? "List Actions"
        control.setAccessibilityHelp(help)
    }

    private func hasActivityAuthorities(_ authorities: [Hub], accounts: [ProtectedActivityBulk.Account]?) -> Bool {
        guard !authorities.isEmpty else { return false }
        let current = activityAuthorities
        guard let accounts else {
            return current.count == authorities.count && zip(authorities, current).allSatisfy {
                $0.name == $1.name && $0.sharesChannelAuthority(with: $1)
            }
        }
        return accounts.allSatisfy { account in
            guard let before = authorities.first(where: { $0.name == account.hub }),
                  let live = current.first(where: { $0.name == account.hub }), before.sharesChannelAuthority(with: live) else { return false }
            // Bulk accounts describe the slot, not the account-info overlay.
            return live.action_authority?.principal_id.map { $0.utf8.elementsEqual(account.principal_id.utf8) } ?? true
        }
    }

    private func showStaleActivityBulkNotice() {
        showDirectoryActionError("The activity scope changed. Review it and confirm again.")
    }

    private func confirmActivityBulk(_ intent: ActivityBulkIntent, available: ActivityBulkAvailability,
                                     scope: WorkspaceNavigation.Scope, isCurrent: @escaping () -> Bool, invoker: NSView?) {
        guard let window = directoryPanel, confirmationSheet == nil else { return }
        let filter = scope.activeActivityFilter == .me ? "For Me" : scope.activeActivityFilter == .unread ? "Unread" : "All Activity"
        let names = available.accounts?.map { "\($0.hub) (\($0.user.isEmpty ? "account not shown" : $0.user))" } ?? available.authorities.map { hub in
            let user = hub.user.flatMap { $0.isEmpty ? nil : $0 } ?? (hub.is_builtin == true ? "local account" : "account not shown")
            return "\(hub.name) (\(user))"
        }
        let search = scope.activity.query.isEmpty ? "None" : scope.activity.query
        let consequence = intent == .markRead ? "Mark \(available.count) unread inbox messages read across devices. No history will be removed." :
            "Remove \(available.count) local history records and mark \(available.unread) unread inbox messages read across devices. Agent work is not removed."
        let retained = intent == .markRead && available.skipped > 0 ? "\nSkipped: \(available.skipped) unread on inactive Hubs will stay unread." : ""
        let description = "Hub and account: \(names.isEmpty ? "Unavailable" : names.joined(separator: ", "))\nFilter: \(filter) · Search: \(search)\n\(consequence)\(retained)"
        let alert = makeConfirmationAlert(title: "\(intent.title)?", detail: description,
            confirm: intent.title, destructive: intent == .clearHistory)
        let binding = ConfirmationSheet.Binding(isCurrent: isCurrent, showStaleNotice: { [weak self] in
            self?.showStaleActivityBulkNotice()
        })
        presentConfirmationSheet(alert, over: window, from: invoker, binding: binding) { [weak self] confirmed in
            guard let self else { return }
            if confirmed { submitActivityBulk(intent, snapshot: available.snapshot, scope: scope) }
            refreshMessageReader()
            loadVisibleActivityBody()
        }
    }

    func dismissActivityBulkConfirmation() {
        cancelConfirmationSheet(for: directoryPanel)
    }

    private func submitActivityBulk(_ intent: ActivityBulkIntent, snapshot: String, scope: WorkspaceNavigation.Scope) {
        emit(["op": intent.operation, "hub": scope.activity.hub,
              "filter": scope.activeActivityFilter.rawValue, "query": scope.activity.query, "activity_snapshot": snapshot], from: .directory,
             activityMutation: .bulk(intent, hub: scope.activity.hub, filter: scope.activeActivityFilter))
    }

    var canNavigateActivityPages: Bool {
        guard directoryVisible, activeDirectoryMode == .activity, activityResultsUsable, !activityClearConfirm,
              !showingCompactReader, !hasPendingBulkInActivityScope,
              let request = directoryQueryState.owner?.requestID else { return false }
        return !directoryQueryState.attempt.isPending(request)
    }

    func navigateActivityPage(first: Bool) {
        guard canNavigateActivityPages else { return }
        if first {
            guard (activityProjection.activityOffset ?? 0) > 0 else { return }
            queryDirectory(activityOffset: 0)
        } else if let current = activityProjection.activityOffset, let next = activityProjection.activityNextOffset,
                  next > current, activitySnapshot != nil {
            queryDirectory(activityOffset: next)
        }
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
        layoutWorkspaceChrome()
        refreshMessageReader()
        if composerRepliesToSelection { directoryPanel?.makeFirstResponder(composerInputField) }
        else if editing && item.replyTarget != nil && !hasUnsavedComposerText { replyToActivity(item) }
        else if workspaceView?.compact == true { directoryPanel?.makeFirstResponder(workspaceView?.reader.back) }
        updateDirectoryShortcuts()
    }

    func activityActionOwner(for item: ActivityItem) -> MessageReaderView.ActionOwner {
        .init(visit: directoryVisitGeneration, scopeRevision: workspaceNavigation.scopeRevision,
              hub: hubs.first { $0.name == item.hub && $0.enabled }, rowGeneration: item.row_generation)
    }

    func activityDeletionPending(for item: ActivityItem) -> Bool {
        pendingActivityMutations.values.contains { $0.target.covers(item) }
    }

    func canCopyActivity(_ item: ActivityItem) -> Bool {
        pendingMessageCopy == nil && (item.message_truncated != true || activitySnapshot != nil)
    }

    func loadVisibleActivityBody() {
        guard let workspace = workspaceView, !workspace.reader.isHidden, let item = selectedActivity,
              workspace.attemptedActivityBody != item.activityIdentity else { return }
        requestActivityBody(item)
    }

    func refreshMessageReader() {
        guard directoryVisible || renderingForInspection, let reader = workspaceView?.reader else { return }
        guard let selected = selectedActivity, matchesActivityProjection else {
            reader.show(nil, waiting: false, commands: [], list: directoryTableView)
            return
        }
        let item = presentedActivity(selected)
        let identity = item.activityIdentity
        let owner = activityActionOwner(for: selected)
        func command(_ name: String, _ id: String, enabled: Bool = true, style: MenuControl.Style = .neutral,
                     run: @escaping (Companion, ActivityItem, MenuControl) -> Void) -> MessageReaderView.Action {
            .init(title: name, id: "\(id):\(identity.controlID)", enabled: enabled && activityResultsUsable, style: style) { [weak self] control in
                guard let self, self.directoryVisible, self.activityResultsUsable, !self.activityClearConfirm,
                      let current = self.selectedActivity, current.activityIdentity == identity,
                      owner == self.activityActionOwner(for: current) else { return }
                run(self, self.presentedActivity(current), control)
            }
        }
        var commands: [MessageReaderView.Action] = []
        if item.isIncomingHuman && !composerRepliesToSelection {
            commands.append(command("Reply", "reader_reply", enabled: item.replyTarget != nil, style: .prominent) { app, item, _ in app.replyToActivity(item) })
        }
        commands.append(command("Copy", "reader_copy", enabled: canCopyActivity(item)) { app, item, _ in app.copyActivity(item) })
        if item.isUnreadHuman {
            let canAcknowledge = canMarkActivityRead && activityAcknowledgement(for: item) != nil
            commands.append(command("Mark Read", "mark_read_activity", enabled: canAcknowledge) { app, _, _ in app.markActivityRead(selected) })
        }
        var messageActions = command("Message Actions…", "reader_actions") { _, _, control in
            if let menu = control.menu { control.popUpActionMenu(menu) }
        }
        let menu = NSMenu(title: "Message Actions")
        let menuID = messageActions.id
        let details = command("Details…", "activity_details") { app, item, _ in app.showActivityDetails(item) }
        menu.addCommand(details.title, enabled: details.enabled) { [weak reader] in
            if let control = reader?.commandControl(menuID) { details.run(control) }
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
            commands.append(command("Load Full Message", "expand_activity", enabled: !waiting && activitySnapshot != nil && !activityDeletionPending(for: item)) { app, item, _ in app.requestActivityBody(item) })
        }
        reader.show(item, waiting: waiting, commands: commands, owner: owner, list: directoryTableView)
        reader.copyButton(for: identity)?.showFeedback(key: item.copyFeedbackKey)
    }

    func showActivityDetails(_ item: ActivityItem) {
        let address = item.target_display_address.flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 }
        let scopedID = item.target_scoped_id.flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 }
        let details = ["Hub: \(item.hub)", "Signal ID: \(item.signal_id)", item.seq.map { "Sequence: \($0)" },
                       "From: \(item.from_scoped_id ?? item.readerSender)",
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
