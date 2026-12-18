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

        static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.activeDirectoryMode == rhs.activeDirectoryMode && lhs.activeActivityFilter == rhs.activeActivityFilter &&
                lhs.directoryQuery.utf8.elementsEqual(rhs.directoryQuery.utf8) &&
                lhs.activeDirectoryScope == rhs.activeDirectoryScope && lhs.directoryHarnessFilter == rhs.directoryHarnessFilter &&
                lhs.directoryHub == rhs.directoryHub
        }
    }
    private(set) var scope = Scope()
    private(set) var scopeRevision = 0
    var visit = 0
    var viewports: [DirectoryMode: Companion.DirectoryViewport] = [:]
    var directoryRevision: DirectoryRevision?

    enum DirectoryWatch {
        case all, scoped([String], DirectoryCoverage.Membership?)

        func includes(_ hub: String) -> Bool {
            switch self {
            case .all: return true
            case .scoped(let hubs, _): return hubs.contains(hub)
            }
        }

        enum Change { case unchanged, data, membership }

        func change(from previous: DirectoryRevision, to revision: DirectoryRevision) -> Change {
            let changed = Set(previous.order).symmetricDifference(revision.order)
            switch self {
            case .all:
                if !changed.isEmpty { return .membership }
                if previous.order != revision.order { return .data }
            case .scoped(_, let membership):
                if changed.contains(where: { membership?.includes($0) ?? true }) { return .membership }
            }
            return revision.order.contains { includes($0) && previous.by_hub[$0] != revision.by_hub[$0] } ? .data : .unchanged
        }
    }

    func selecting(_ requested: Scope) -> Self? {
        guard scope != requested else { return nil }
        var next = self
        next.scope = requested
        next.scopeRevision += 1
        return next
    }
}

struct DirectoryQueryAttempt {
    private enum Phase {
        case idle, waiting(request: String, retries: Int), failed(retries: Int), current(request: String)
    }
    private var phase = Phase.idle
    // Only the current request can project. Its sequence survives visit changes.
    private(set) var querySeq: UInt64 = 0
    var nextQuerySeq: UInt64 { querySeq + 1 }
    private var revision: Int?
    private var visit: Int?

    mutating func start(_ request: String, in navigation: WorkspaceNavigation) {
        let sameScope = revision == navigation.scopeRevision && visit == navigation.visit
        let retries: Int
        switch phase {
        case .failed(let count), .waiting(_, let count): retries = count
        default: retries = 0
        }
        querySeq = nextQuerySeq
        revision = navigation.scopeRevision
        visit = navigation.visit
        phase = .waiting(request: request, retries: sameScope ? retries : 0)
    }

    func isPending(_ request: String) -> Bool {
        if case .waiting(let current, _) = phase { return current == request }
        return false
    }

    func canProject(_ request: String) -> Bool {
        if case .current(let current) = phase { return current == request }
        return isPending(request)
    }

    mutating func succeed(_ request: String) {
        if isPending(request) { phase = .current(request: request) }
    }

    mutating func fail(_ request: String, retryable: Bool) -> Bool {
        guard case .waiting(let current, let retries) = phase, current == request else { return false }
        let retry = retryable && retries == 0
        phase = .failed(retries: retry ? retries + 1 : retries)
        return retry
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

    func applying(_ frame: Frame, in navigation: WorkspaceNavigation) -> (projection: Self, changed: Bool)? {
        let scope = navigation.scope
        let hub = frame.activity_hub ?? ""
        let query = frame.activity_query ?? ""
        guard let items = frame.activity, hub == scope.directoryHub else { return nil }
        // Legacy frames without these coordinates can only supply all-Hubs history.
        if frame.activity_hub != nil {
            guard frame.activity_filter == scope.activeActivityFilter.rawValue,
                  query.utf8.elementsEqual((scope.activeDirectoryMode == .activity ? scope.directoryQuery : "").utf8) else {
                return nil
            }
        }
        let next = Self(scopeRevision: navigation.scopeRevision, visit: navigation.visit, activityAllItems: items, activityTotal: frame.activity_total,
                        activityUnreadCount: frame.activity_unread_count ?? 0, serverActivityHub: hub,
                        serverActivityFilter: frame.activity_filter.flatMap(ActivityFilter.init(rawValue:)),
                        serverActivityQuery: query, activitySnapshot: frame.activity_snapshot,
                        protectedBulk: frame.activity_bulk.flatMap { $0.supported ? $0 : nil })
        let changed = scopeRevision != next.scopeRevision || visit != next.visit || activityAllItems != items || activityTotal != next.activityTotal || activityUnreadCount != next.activityUnreadCount ||
            serverActivityHub != hub || serverActivityFilter != next.serverActivityFilter || !serverActivityQuery.utf8.elementsEqual(query.utf8) ||
            activitySnapshot != next.activitySnapshot || protectedBulk != next.protectedBulk
        return (next, changed)
    }
}

struct ComposerAttempts {
    // A retry has its own request even when it reuses the draft's idempotency key.
    private enum Attempt {
        case pending(Companion.PendingComposerSend), uncertain(Companion.PendingComposerSend)
        var submission: Companion.PendingComposerSend {
            switch self {
            case .pending(let send), .uncertain(let send): return send
            }
        }
    }
    private var attempt: Attempt?
    var pending: Companion.PendingComposerSend? {
        get { if case .pending(let send) = attempt { return send }; return nil }
        set { attempt = newValue.map(Attempt.pending) }
    }
    struct ScopedReference {
        let value: ComposerReference
        let scope: Companion.BannerScope
        let revision: Int
    }
    private(set) var reference: ScopedReference?
    // A receipt can revoke the cached Hub before its replacement state arrives.
    // This applies to every edit on that Hub, not just the submitted text.
    private(set) var awaitingAuthority = Set<String>()

    mutating func didReceiveLiveState() {
        awaitingAuthority.removeAll()
    }

    enum Event {
        case timeout(request: String, deadline: Date)
        case receipt(ReceiptEnvelope, hubs: [Hub])
    }
    enum Effect {
        case unknown(Companion.PendingComposerSend, String? = nil)
        case accepted(Companion.PendingComposerSend, reference: ComposerReference?, warning: String?)
        case settledOutsideAuthority(Companion.PendingComposerSend)
        case rejected(Companion.PendingComposerSend, String?)
    }

    func reducing(_ event: Event, now: Date) -> (Self, Effect?) {
        var next = self
        switch event {
        case let .timeout(request, deadline):
            guard now >= deadline, let pending, pending.requestId == request else { return (self, nil) }
            next.attempt = .uncertain(pending)
            return (next, .unknown(pending))
        case let .receipt(receipt, hubs):
            guard let request = receipt.request_id,
                  receipt.operation == nil || receipt.operation == "send_signal" else { return (self, nil) }
            // A state refresh is not a send receipt, even with the same request ID.
            guard receipt.failed || receipt.op == "composer_result" else { return (self, nil) }
            guard var submission = attempt?.submission,
                  case .unresolved(let requests, _) = submission.intent.publication,
                  requests.contains(request) else { return (self, nil) }
            let hub = submission.owner.hub
            let current = hubs.first { $0.name == hub && $0.enabled }
            guard receipt.target?.hub == nil || receipt.target?.hub == hub else { return (self, nil) }
            let owner = submission.authority
            let receiptUsesOwner = receipt.receipt_authority.map { authority in
                (authority.hub == nil || authority.hub == hub) &&
                    (owner.endpoint == nil || authority.endpoint == nil || authority.endpoint == owner.endpoint) &&
                    authority.principal_id == owner.authenticatedPrincipal
            } ?? true
            let sameAuthority = receipt.authority_changed != true && receiptUsesOwner &&
                (receipt.hub == nil || receipt.hub == hub) && owner.sharesChannelAuthority(with: current)
            let reference = receipt.composerReference.flatMap { value in
                value.scopedID.hasPrefix("\(hub):") || value.scopedID.hasPrefix("signal/\(hub):") ? value : nil
            }
            // An older request can supply proof of publication, but cannot reject
            // or revoke the newer attempt.
            if submission.requestId != request {
                guard sameAuthority, receipt.committed == true, !receipt.failed,
                      reference != nil else { return (self, nil) }
            }
            next.attempt = nil
            let message = (receipt.error ?? receipt.advisoryText).flatMap { $0.isEmpty ? nil : $0 }
            guard sameAuthority, let current else {
                next.invalidate(hub: hub)
                next.awaitingAuthority.insert(hub)
                return (next, .settledOutsideAuthority(submission))
            }
            guard !receipt.failed, receipt.committed ?? (receipt.ok == true) else {
                // A receipt timeout does not supersede the initial request.
                if requests.count == 1, receipt.op == "composer_result",
                   receipt.ok == false, receipt.committed == false, receipt.outcome_unknown == false {
                    return (next, .rejected(submission, message))
                }
                next.attempt = .uncertain(submission)
                return (next, .unknown(submission, requests.count == 1 ? message : nil))
            }
            if receipt.signal_id != nil, reference == nil {
                next.attempt = .uncertain(submission)
                return (next, .unknown(submission))
            }
            // Only legacy acceptance without a publication receipt needs a local ACK.
            if receipt.committed != nil || receipt.signal_id != nil || receipt.hub != nil ||
                current.human_listener_id != submission.authority.human_listener_id { submission.replyAck = nil }
            next.reference = reference.map { .init(value: $0, scope: submission.owner.scope, revision: submission.scopeRevision) }
            return (next, .accepted(submission, reference: reference, warning: message))
        }
    }

    @discardableResult
    mutating func invalidate(hub: String) -> String? {
        if reference?.value.hub == hub { reference = nil }
        guard attempt?.submission.owner.hub == hub else { return nil }
        let request = pending?.requestId
        attempt = nil
        return request
    }
}

extension Companion {
    var directoryWatch: WorkspaceNavigation.DirectoryWatch {
        if activeDirectoryMode == .activity {
            return directoryHub.isEmpty ? .all : .scoped([directoryHub], nil)
        }
        guard matchesDirectoryProjection, let coverage = directoryCoverage, coverage.scope.all_hubs != true else { return .all }
        return .scoped(coverage.scope.hubs, coverage.membership)
    }

    // Callers bind both spellings to the same Hub before comparing. Never
    // rewrite the submitted target: the daemon binds it to the retry intent.
    static func sameReplyTarget(_ projected: String?, _ submitted: String, in hub: String) -> Bool {
        guard let projected else { return false }
        func localTarget(_ target: String) -> Substring? {
            guard let separator = target.firstIndex(of: ":") else { return target[...] }
            guard target[..<separator] == hub else { return nil }
            let raw = target[target.index(after: separator)...]
            return raw.contains(":") ? nil : raw
        }
        guard let projected = localTarget(projected), let submitted = localTarget(submitted) else { return false }
        return projected.utf8.elementsEqual(submitted.utf8)
    }

    private func selectWorkspace<Value>(_ key: WritableKeyPath<WorkspaceNavigation.Scope, Value>, _ value: Value) {
        var scope = workspaceNavigation.scope
        scope[keyPath: key] = value
        guard let next = workspaceNavigation.selecting(scope) else { return }
        let changedHub = next.scope.directoryHub != workspaceNavigation.scope.directoryHub
        let changedMode = next.scope.activeDirectoryMode != workspaceNavigation.scope.activeDirectoryMode
        workspaceNavigation = next
        directoryCoverage = nil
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
        let identity: ActivityIdentity
        let changeCount: Int
    }
    enum ActivityBody {
        case pending(identity: ActivityIdentity, request: String)
        case expanded(identity: ActivityIdentity, fullBody: String)

        var identity: ActivityIdentity {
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
    struct PendingComposerSend {
        struct ReplyAck {
            let identity: ActivityIdentity
            let listenerID: String
            let target: String
        }
        // Capture the unresolved intent, including this request and any earlier lookups.
        let intent: ComposerDraft.Intent
        let owner: DiagnosticOwner
        var requestId: String? { owner.requestID }
        var replyAck: ReplyAck?
        let authority: Hub
        let scopeRevision: Int
    }
    private func ownsComposerDraft(_ submission: PendingComposerSend) -> Bool {
        composerState.draft?.intent.key == submission.intent.key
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
            composerAttempts.pending = newValue
            updateComposerPendingPresentation()
        }
    }

    func updateComposerPendingPresentation() {
        if let send = composerSendButton {
            send.reservedTitles = [("Send ⏎", nil), ("Sending…", nil), ("✓ Sent", nil)]
            if pendingComposer == nil {
                // layoutComposer owns availability, including authority revocation.
                send.clearFeedback(title: "Send ⏎", accessibilityLabel: "Send message (Return)")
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
        case .unknown(let submission, let message):
            showComposerFailure(message ?? "Send outcome unknown. Check Activity before retrying.", for: submission)
        case .rejected(let submission, let message):
            if ownsComposerDraft(submission) {
                composerExpiryTimer?.invalidate()
                composerState.draft?.intent.publication = .fresh
            }
            showComposerFailure(message, for: submission)
        case .settledOutsideAuthority(let submission):
            updateDirectoryWarnings()
            if ownsCurrentComposerScope(submission.owner.scope, revision: submission.scopeRevision),
               submission.authority.sharesChannelAuthority(with: hubs.first { $0.name == submission.owner.hub && $0.enabled }) {
                let currentDraft = composerState.draft?.hub == submission.owner.hub
                let message = currentDraft ? Self.composerAuthorityRecovery : "Check the Hub and signed-in account in Settings before sending again."
                if !currentDraft { showComposerDirectoryNotice(message, owner: submission.owner) }
                announceComposerSettlement(message)
            }
        case let .accepted(submission, reference, warning):
            if let ack = submission.replyAck, activityAllItems.contains(where: {
                $0.activityIdentity == ack.identity && $0.listener_id == ack.listenerID &&
                    (submission.authority.human_listener_id == nil || $0.listener_id == submission.authority.human_listener_id) &&
                    Self.sameReplyTarget($0.replyTarget, ack.target, in: ack.identity.hub) && $0.isUnreadHuman
            }) {
                emit(["op":"ack_signals", "hub":ack.identity.hub, "signal_id":ack.identity.signalID], userInitiated: false, from: .directory)
            }
            if ownsComposerDraft(submission) {
                composerExpiryTimer?.invalidate()
                composerState.draft?.intent.publication = .accepted
                composerDraftEdited()
                if composerState.draft != nil {
                    layoutComposer()
                    updateDirectoryWarnings()
                }
            }
            guard ownsCurrentComposerScope(submission.owner.scope, revision: submission.scopeRevision) else { return true }
            if let warning { showComposerDirectoryNotice(warning, owner: submission.owner, advisory: true) }
            announceComposerSettlement(warning ?? (reference == nil ? "Message accepted." : "Message accepted. Reference available in Last Sent Message, in the Window menu."))
        }
        return true
    }

    private func announceComposerSettlement(_ message: String) {
        guard let panel = directoryPanel, !headless else { return }
        NSAccessibility.post(element: panel, notification: .announcementRequested,
            userInfo: [.announcement: message, .priority: NSAccessibilityPriorityLevel.medium.rawValue])
    }

    func updateActivity(_ frame: Frame) -> Bool {
        guard let (next, changed) = activityProjection.applying(frame, in: workspaceNavigation) else { return false }
        activityProjection = next
        guard activeDirectoryMode == .activity, activityResultsUsable else { return changed }
        // Even a byte-identical page can confirm that a timed-out target survived.
        var resumed = false
        for (request, deletion) in pendingActivityDeletions {
            guard case .awaitingRefresh(let minimum) = deletion.phase, directoryQueryAttempt.querySeq >= minimum,
                  serverActivityHub.isEmpty || serverActivityHub == deletion.target.hub else { continue }
            pendingActivityDeletions.removeValue(forKey: request)
            if request == pendingBulkActivityRequest { pendingBulkActivityRequest = nil }
            if request == latestDirectoryActionRequestId { directoryActionOwner = nil }
            if request == directoryActionNotice?.owner?.requestID { directoryActionNotice = nil }
            resumed = true
        }
        return changed || resumed
    }
}
