import AppKit

enum DirectorySessionMode { case standard, quickSelect }

struct WorkspaceNavigation {
    struct Scope: Equatable {
        var activeDirectoryMode: DirectoryMode = .directory
        var activeActivityFilter: ActivityFilter = .me
        var directoryQuery: String = ""
        var activeDirectoryScope: DirectoryScopeFilter = .all
        var directoryHarnessFilter: DirectoryHarnessSelection = .all
        var directoryHub: String = ""
    }
    private(set) var scope = Scope()
    private(set) var scopeRevision = 0
    var visit = 0
    var viewports: [DirectoryMode: Companion.DirectoryViewport] = [:]

    func selecting(_ requested: Scope) -> Self? {
        guard scope != requested else { return nil }
        var next = self
        next.scope = requested
        next.scopeRevision += 1
        return next
    }
}

struct ActivityProjection {
    var scopeRevision: Int?
    var visit: Int?
    var activityAllItems: [ActivityItem] = []
    var activityTotal: Int?
    var activityUnreadCount: Int = 0
    var serverActivityHub: String = ""
    var serverActivityFilter: ActivityFilter?
    var serverActivityQuery: String = ""
    var activitySnapshot: String?
    var protectedBulk: ProtectedActivityBulk?

    func applying(_ frame: Frame, in navigation: WorkspaceNavigation) -> (Self, Bool) {
        let scope = navigation.scope
        let hub = frame.activity_hub ?? ""
        let query = frame.activity_query ?? ""
        guard let items = frame.activity, hub == scope.directoryHub else { return (self, false) }
        // Legacy frames without these coordinates can only supply all-Hubs history.
        if frame.activity_hub != nil {
            guard frame.activity_filter == scope.activeActivityFilter.rawValue,
                  query == (scope.activeDirectoryMode == .activity ? scope.directoryQuery : "") else { return (self, false) }
        }
        let next = Self(scopeRevision: navigation.scopeRevision, visit: navigation.visit, activityAllItems: items, activityTotal: frame.activity_total,
                        activityUnreadCount: frame.activity_unread_count ?? 0, serverActivityHub: hub,
                        serverActivityFilter: frame.activity_filter.flatMap(ActivityFilter.init(rawValue:)),
                        serverActivityQuery: query, activitySnapshot: frame.activity_snapshot,
                        protectedBulk: frame.activity_bulk.flatMap { $0.supported ? $0 : nil })
        let changed = scopeRevision != next.scopeRevision || visit != next.visit || activityAllItems != items || activityTotal != next.activityTotal || activityUnreadCount != next.activityUnreadCount ||
            serverActivityHub != hub || serverActivityFilter != next.serverActivityFilter || serverActivityQuery != query ||
            activitySnapshot != next.activitySnapshot || protectedBulk != next.protectedBulk
        return (next, changed)
    }
}

struct ComposerAttempts {
    var pending: Companion.PendingComposerSend?
    private var uncertain: Companion.PendingComposerSend?
    struct ScopedReference {
        let value: ComposerReference
        let scope: Companion.BannerScope
        let revision: Int
    }
    private(set) var reference: ScopedReference?

    enum Event {
        case timeout(request: String, deadline: Date)
        case receipt(ReceiptEnvelope, hubs: [Hub])
    }
    enum Effect {
        case unknown(Companion.PendingComposerSend)
        case accepted(Companion.PendingComposerSend, reference: ComposerReference?, warning: String?)
        case settledOutsideAuthority
        case rejected(Companion.PendingComposerSend, String?)
    }

    func reducing(_ event: Event, now: Date) -> (Self, Effect?) {
        var next = self
        switch event {
        case let .timeout(request, deadline):
            guard now >= deadline, let pending, pending.requestId == request else { return (self, nil) }
            next.pending = nil
            next.uncertain = pending
            return (next, .unknown(pending))
        case let .receipt(receipt, hubs):
            guard let request = receipt.request_id,
                  receipt.operation == nil || receipt.operation == "send_signal" else { return (self, nil) }
            let succeeded = receipt.ok == true || receipt.committed == true
            guard receipt.failed || receipt.op == "composer_result" || (receipt.operation == "send_signal" && succeeded)
            else { return (self, nil) }
            let submission: Companion.PendingComposerSend
            if let pending, pending.requestId == request {
                submission = pending
                next.pending = nil
            } else if let uncertain, uncertain.requestId == request {
                submission = uncertain
            } else { return (self, nil) }
            if uncertain?.requestId == request || (succeeded && uncertain?.composerDraftIdempotencyKey == submission.composerDraftIdempotencyKey) {
                next.uncertain = nil
            }
            let message = (receipt.error ?? receipt.warning).flatMap { $0.isEmpty ? nil : $0 }
            let ownsAuthority = receipt.authority_changed != true && submission.authority.map { authority in
                authority.sharesChannelAuthority(with: hubs.first { $0.name == authority.name && $0.enabled })
            } == true
            guard ownsAuthority else { return (next, .settledOutsideAuthority) }
            guard succeeded else { return (next, .rejected(submission, message)) }
            let reference = receipt.composerReference.flatMap { $0.hub == submission.owner.hub ? $0 : nil }
            if submission.authority != nil, pending?.requestId == request || next.reference == nil {
                next.reference = reference.map { .init(value: $0, scope: submission.owner.scope, revision: submission.scopeRevision) }
            }
            return (next, .accepted(submission, reference: reference, warning: message))
        }
    }

    mutating func invalidate(hub: String) {
        if reference?.value.hub == hub { reference = nil }
        if pending?.owner.hub == hub { pending?.replyAck = nil; pending?.authority = nil }
        if uncertain?.owner.hub == hub { uncertain?.replyAck = nil; uncertain?.authority = nil }
    }
}

extension Companion {
    private func selectWorkspace<Value>(_ key: WritableKeyPath<WorkspaceNavigation.Scope, Value>, _ value: Value) {
        var scope = workspaceNavigation.scope
        scope[keyPath: key] = value
        guard let next = workspaceNavigation.selecting(scope) else { return }
        let changedHub = next.scope.directoryHub != workspaceNavigation.scope.directoryHub
        let changedMode = next.scope.activeDirectoryMode != workspaceNavigation.scope.activeDirectoryMode
        workspaceNavigation = next
        if changedHub {
            endDirectoryVisit()
            directoryDirty = true
        } else if !changedMode {
            // Mode changes already begin a new visit in the mounted view.
            resetDirectoryActionContext()
        }
    }
    var activeDirectoryMode: DirectoryMode {
        get { workspaceNavigation.scope.activeDirectoryMode }
        set { selectWorkspace(\.activeDirectoryMode, newValue) }
    }
    var activeActivityFilter: ActivityFilter {
        get { workspaceNavigation.scope.activeActivityFilter }
        set { selectWorkspace(\.activeActivityFilter, newValue) }
    }
    var directoryQuery: String {
        get { workspaceNavigation.scope.directoryQuery }
        set { selectWorkspace(\.directoryQuery, newValue) }
    }
    var activeDirectoryScope: DirectoryScopeFilter {
        get { workspaceNavigation.scope.activeDirectoryScope }
        set { selectWorkspace(\.activeDirectoryScope, newValue) }
    }
    var directoryHarnessFilter: DirectoryHarnessSelection {
        get { workspaceNavigation.scope.directoryHarnessFilter }
        set { selectWorkspace(\.directoryHarnessFilter, newValue) }
    }
    var directoryHub: String {
        get { workspaceNavigation.scope.directoryHub }
        set { selectWorkspace(\.directoryHub, newValue) }
    }
    var directoryViewports: [DirectoryMode: DirectoryViewport] {
        get { workspaceNavigation.viewports }
        set { workspaceNavigation.viewports = newValue }
    }
    var directorySelectedIndex: Int {
        get { directoryViewports[activeDirectoryMode]?.selectedIndex ?? 0 }
        set { workspaceNavigation.viewports[activeDirectoryMode, default: DirectoryViewport()].selectedIndex = newValue }
    }
    var activityAllItems: [ActivityItem] {
        get { activityProjection.activityAllItems }
        set { activityProjection.activityAllItems = newValue }
    }
    var activityTotal: Int? {
        get { activityProjection.activityTotal }
        set { activityProjection.activityTotal = newValue }
    }
    var activityUnreadCount: Int {
        get { activityProjection.activityUnreadCount }
        set { activityProjection.activityUnreadCount = newValue }
    }
    var serverActivityHub: String {
        get { activityProjection.serverActivityHub }
        set { activityProjection.serverActivityHub = newValue }
    }
    var serverActivityFilter: ActivityFilter? {
        get { activityProjection.serverActivityFilter }
        set { activityProjection.serverActivityFilter = newValue }
    }
    var serverActivityQuery: String {
        get { activityProjection.serverActivityQuery }
        set { activityProjection.serverActivityQuery = newValue }
    }
    var activitySnapshot: String? {
        get { activityProjection.activitySnapshot }
        set {
            activityProjection.activitySnapshot = newValue
            if newValue == nil { activityProjection.protectedBulk = nil }
        }
    }
    struct PendingMessageCopy {
        let requestId: String
        let hub: String
        let signalId: String
        let changeCount: Int
    }
    enum ActivityBody {
        case pending(identity: String, request: String)
        case expanded(identity: String, fullBody: String?)

        var identity: String {
            switch self {
            case .pending(let identity, _), .expanded(let identity, _): return identity
            }
        }
    }
    struct DirectoryViewport {
        var selectedIndex = 0
        var offset: NSPoint?
        var anchorRow = NSNotFound
        var deltaY: CGFloat = 0
    }
    struct ActivityClearConfirmation {
        let invoker: MenuControl
    }
    struct PendingComposerSend {
        struct ReplyAck {
            let authority: Hub
            let signalID: String
        }
        let composerDraftIdempotencyKey: String
        let text: String
        let owner: DiagnosticOwner
        var requestId: String? { owner.requestID }
        var replyAck: ReplyAck?
        var authority: Hub? = nil
        var scopeRevision = 0
    }
    private func ownsComposerDraft(_ submission: PendingComposerSend) -> Bool {
        composerState.draft?.idempotencyKey == submission.composerDraftIdempotencyKey
    }
    func showComposerFailure(_ error: String?, for submission: PendingComposerSend) {
        if ownsComposerDraft(submission) {
            showComposerFailure(error, owner: submission.owner)
        } else if ownsCurrentComposerScope(submission.owner.scope, revision: submission.scopeRevision) {
            showComposerDirectoryNotice(error ?? "Send failed.", owner: submission.owner)
        }
    }
    var pendingComposer: PendingComposerSend? {
        get { composerAttempts.pending }
        set {
            let oldRequest = composerAttempts.pending?.requestId
            if let newValue, oldRequest == newValue.requestId {
                // Authority invalidation can remove a legacy acknowledgement from the frozen attempt.
                composerAttempts.pending = newValue
                return
            }
            var submission = newValue
            submission?.authority = composerState.draft?.authority
            submission?.scopeRevision = workspaceNavigation.scopeRevision
            composerAttempts.pending = submission
            updateComposerPendingPresentation()
        }
    }

    private func updateComposerPendingPresentation() {
        if let send = composerSendButton {
            send.reservedTitles = [("Send ⏎", nil), ("Sending…", nil), ("✓ Sent", nil)]
            if pendingComposer == nil {
                send.clearFeedback(title: "Send ⏎", accessibilityLabel: "Send message (Return)")
                send.isEnabled = true
                send.toolTip = "Send message (Return)"
            } else {
                send.setPending("Sending…")
                send.toolTip = "Sending message…"
                send.setAccessibilityLabel(send.toolTip)
            }
            send.frame.size.width = send.reservedWidth
        }
        layoutComposer()
    }
    var currentComposerReference: ComposerReference? {
        guard let reference = composerAttempts.reference,
              ownsCurrentComposerScope(reference.scope, revision: reference.revision) else { return nil }
        return reference.value
    }

    private func ownsCurrentComposerScope(_ scope: BannerScope, revision: Int) -> Bool {
        directoryVisible && revision == workspaceNavigation.scopeRevision &&
            scope == .directory(activeDirectoryMode, hub: directoryHub, visit: directoryVisitGeneration)
    }

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        if menuItem.action == #selector(showLastSentMessage(_:)) {
            return directoryPanel?.isKeyWindow == true && currentComposerReference != nil
        }
        return true
    }

    @objc func showLastSentMessage(_ sender: Any?) {
        guard let panel = directoryPanel, panel.attachedSheet == nil, let reference = currentComposerReference else { return }
        let details = NSAlert()
        details.messageText = "Message accepted"
        details.informativeText = "Published on \(reference.hub)."
        let value = textLabel(reference.scopedID, NSRect(x: 0, y: 0, width: 320, height: 24), size: CitoMetrics.readerText)
        value.isSelectable = true
        value.lineBreakMode = .byTruncatingMiddle
        value.toolTip = reference.scopedID
        makeAccessible(value, role: .staticText, name: "Signal reference", value: reference.scopedID)
        details.accessoryView = value
        details.addButton(withTitle: "Copy Reference")
        details.addButton(withTitle: "Done")
        details.beginSheetModal(for: panel) { [weak self] response in
            guard response == .alertFirstButtonReturn, self?.currentComposerReference == reference else { return }
            self?.copyText(reference.scopedID)
        }
    }

    @discardableResult
    func advanceComposer(_ event: ComposerAttempts.Event, now: Date = Date()) -> Bool {
        let (state, effect) = composerAttempts.reducing(event, now: now)
        guard let effect else { return false }
        composerAttempts = state
        updateComposerPendingPresentation()
        switch effect {
        case .unknown(let submission):
            showComposerFailure("Send outcome unknown. Check Activity before retrying.", for: submission)
        case .rejected(let submission, let message):
            if submission.authority != nil { showComposerFailure(message, for: submission) }
        case .settledOutsideAuthority:
            break
        case let .accepted(submission, reference, warning):
            // Previous producers may require a separate local acknowledgement.
            // A producer supplying a committed reference already reconciles the reply.
            if reference == nil, let ack = submission.replyAck {
                emit(["op":"ack_signals", "hub":ack.authority.name, "signal_id":ack.signalID], userInitiated: false, from: .directory)
            }
            if ownsComposerDraft(submission) {
                let editor = composerInputField?.currentEditor() as? NSTextView
                if editor?.hasMarkedText() != true && composerDraftText.utf8.elementsEqual(submission.text.utf8) {
                    let focused = directoryPanel?.firstResponder
                    closeComposer(restoringFocus: focused === editor || focused === composerInputField || focused === composerSendButton)
                }
                else { composerState.draft?.idempotencyKey = UUID().uuidString }
            }
            guard ownsCurrentComposerScope(submission.owner.scope, revision: submission.scopeRevision) else { return true }
            if let warning { showComposerDirectoryNotice(warning, owner: submission.owner, advisory: true) }
            if let panel = directoryPanel, !headless {
                NSAccessibility.post(element: panel, notification: .announcementRequested,
                    userInfo: [.announcement: warning ?? (reference == nil ? "Message accepted." : "Message accepted. Reference available in Last Sent Message, in the Window menu."),
                               .priority: NSAccessibilityPriorityLevel.medium.rawValue])
            }
        }
        return true
    }

    func updateActivity(_ frame: Frame) -> Bool {
        let (next, changed) = activityProjection.applying(frame, in: workspaceNavigation)
        activityProjection = next
        return changed
    }
}
