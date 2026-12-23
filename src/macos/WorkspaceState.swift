import AppKit

struct WorkspaceNavigation {
    struct Scope: Equatable {
        var activeDirectoryMode: DirectoryMode = .directory
        var activeActivityFilter: ActivityFilter = .me
        struct Search: Equatable {
            var hub = ""
            var query = ""

            static func == (lhs: Self, rhs: Self) -> Bool {
                lhs.hub == rhs.hub && lhs.query.utf8.elementsEqual(rhs.query.utf8)
            }
        }

        var directory = Search()
        var activity = Search()
        var activeDirectoryScope: DirectoryScopeFilter = .all
        var directoryHarnessFilter: DirectoryHarnessSelection = .all

        var search: Search {
            get { activeDirectoryMode == .activity ? activity : directory }
            set {
                if activeDirectoryMode == .activity { activity = newValue }
                else { directory = newValue }
            }
        }

        func matchesActiveSelection(_ other: Self) -> Bool {
            guard activeDirectoryMode == other.activeDirectoryMode, search == other.search else { return false }
            if activeDirectoryMode == .activity { return activeActivityFilter == other.activeActivityFilter }
            return activeDirectoryScope == other.activeDirectoryScope && directoryHarnessFilter == other.directoryHarnessFilter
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
        if !scope.matchesActiveSelection(requested) { next.scopeRevision += 1 }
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

extension SettlementStatus {
    var isTerminalDecision: Bool {
        switch decision_status {
        case .approved, .denied, .expired: return true
        case .pending, .notRequired: return false
        }
    }
}

// Approvals are a separate control stream, not Activity rows or bulk selections.
struct ApprovalProjection: Equatable {
    // A local deadline retires attention, not the Hub's offer or its receipt target.
    private(set) var offers: [ManagementApproval] = []
    var pending: [ManagementApproval] {
        let now = Date()
        return offers.filter { $0.settlement.expiresAt > now }
    }
    private var readback: [ManagementApproval] = []
    private enum ReceiptSettlement: Equatable {
        case awaitingReadback(ManagementApproval)
        // Drop the card payload after readback, but fence stale offers until
        // they can no longer authorize a decision (even if recent rolls off).
        case readBack(expiresAt: Date)
    }
    private var settled: [ManagementApproval.ID: ReceiptSettlement] = [:]
    // Receipt targets only; omissions must never restore actionable offers.
    private var submitted: [ManagementApproval.ID: ManagementApproval] = [:]

    mutating func beginSubmit(_ approval: ManagementApproval) { submitted[approval.id] = approval }
    mutating func clearSubmit(id: ManagementApproval.ID) { submitted.removeValue(forKey: id) }

    var recent: [ManagementApproval] {
        let awaiting = settled.values.compactMap { entry -> ManagementApproval? in
            if case .awaitingReadback(let approval) = entry { return approval }
            return nil
        }
        return readback + awaiting.sorted {
            ($0.settlement.expires_at_ms, $0.hub, $0.settlement.approval_id) >
                ($1.settlement.expires_at_ms, $1.hub, $1.settlement.approval_id)
        }
    }

    mutating func settle(_ status: SettlementStatus, authority: ChannelAuthority) {
        guard status.isTerminalDecision else { return }
        let id = ManagementApproval.ID(authority: authority, approvalID: status.approval_id)
        let submission = submitted.removeValue(forKey: id)
        let offer = offers.firstIndex(where: { $0.id == id }).map { offers.remove(at: $0) }
        guard let target = offer ?? submission else { return }
        settled[id] = .awaitingReadback(target.withSettlement(status))
    }

    mutating func apply(pending: [ManagementApproval]?, recent: [ManagementApproval]?,
                        observedAuthorities: Set<ChannelAuthority>?, hubs: [Hub]) {
        let authorities = Set(hubs.lazy.filter(\.enabled).compactMap(\.action_authority))
        func included(_ row: ManagementApproval) -> Bool {
            row.hub == row.hub_authority.hub && authorities.contains(row.hub_authority) &&
                (observedAuthorities?.contains(row.hub_authority) ?? true)
        }
        // Legacy frames can confirm individual IDs, but cannot attest to missing rows.
        let incoming = (recent ?? []).filter { included($0) && $0.settlement.isTerminalDecision }
        let observed = Set(incoming.map(\.id))
        submitted = submitted.filter { authorities.contains($0.key.authority) && !observed.contains($0.key) }
        readback = incoming + readback.filter {
            authorities.contains($0.hub_authority) && !observed.contains($0.id) &&
                (recent == nil || observedAuthorities?.contains($0.hub_authority) != true)
        }
        let now = Date()
        for (id, entry) in settled {
            guard authorities.contains(id.authority) else { settled.removeValue(forKey: id); continue }
            switch entry {
            case .awaitingReadback(let approval) where observed.contains(id):
                settled[id] = approval.settlement.expiresAt > now ? .readBack(expiresAt: approval.settlement.expiresAt) : nil
            case .readBack(let expiresAt) where expiresAt <= now:
                settled.removeValue(forKey: id)
            default: break
            }
        }
        let terminal = Set(readback.map(\.id))
        offers = (pending ?? offers).filter {
            included($0) && $0.settlement.decision_status == .pending && settled[$0.id] == nil && !terminal.contains($0.id)
        }
    }

    mutating func invalidate(hub: String) {
        settled = settled.filter { $0.key.authority.hub != hub }
        submitted = submitted.filter { $0.key.authority.hub != hub }
        offers.removeAll { $0.hub == hub }
        readback.removeAll { $0.hub == hub }
    }
}

struct HubManagementState: Equatable {
    let authority: ChannelAuthority
    var policy: ManagementPolicy?
    var trustDomain: ManagementTrustDomain?
    var grants: [SessionGrant]?
    var latestReceipt: ManagementReceipt?
}

struct ManagementReceipt: Equatable {
    let requestID: String
    let operation: ManagementOperation
    let ok: Bool, committed: Bool?, outcomeUnknown: Bool
    let settlement: SettlementStatus?
    let error: String?, advisory: String?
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
    var activityOffset: UInt64?
    var activityNextOffset: UInt64?
    var protectedBulk: ProtectedActivityBulk?

    func applying(_ frame: Frame, in navigation: WorkspaceNavigation) -> (projection: Self, changed: Bool)? {
        let scope = navigation.scope
        let hub = frame.activity_hub ?? ""
        let query = frame.activity_query ?? ""
        guard scope.activeDirectoryMode == .activity, let items = frame.activity, hub == scope.activity.hub else { return nil }
        // Legacy frames without these coordinates can only supply all-Hubs history.
        if frame.activity_hub != nil {
            guard frame.activity_filter == scope.activeActivityFilter.rawValue,
                  query.utf8.elementsEqual(scope.activity.query.utf8) else {
                return nil
            }
        }
        let next = Self(scopeRevision: navigation.scopeRevision, visit: navigation.visit, activityAllItems: items, activityTotal: frame.activity_total,
                        activityUnreadCount: frame.activity_unread_count ?? 0, serverActivityHub: hub,
                        serverActivityFilter: frame.activity_filter.flatMap(ActivityFilter.init(rawValue:)),
                        serverActivityQuery: query, activitySnapshot: frame.activity_snapshot,
                        activityOffset: frame.activity_offset, activityNextOffset: frame.activity_next_offset,
                        protectedBulk: frame.activity_bulk.flatMap { $0.supported ? $0 : nil })
        let changed = scopeRevision != next.scopeRevision || visit != next.visit || activityAllItems != items || activityTotal != next.activityTotal || activityUnreadCount != next.activityUnreadCount ||
            serverActivityHub != hub || serverActivityFilter != next.serverActivityFilter || !serverActivityQuery.utf8.elementsEqual(query.utf8) ||
            activitySnapshot != next.activitySnapshot || activityOffset != next.activityOffset ||
            activityNextOffset != next.activityNextOffset || protectedBulk != next.protectedBulk
        return (next, changed)
    }
}

struct ComposerAttempts {
    // Only one request occupies the composer, but independent payloads may
    // still owe receipts. Never evict a live reservation to admit another.
    private static let receiptLimit = 32
    private static let requestsPerIntent = 64
    private var receipts: [String: Companion.PendingComposerSend] = [:]
    var pending: Companion.PendingComposerSend?
    // Undo may recover a send only within the editor that submitted it.
    var draftGeneration = 0

    mutating func admit(_ submission: Companion.PendingComposerSend, now: Date) -> Bool {
        let key = submission.intent.key
        receipts = receipts.filter { entry in
            entry.key == key || entry.value.protectionDeadline.map { now < $0 } == true
        }
        guard receipts[key] != nil || receipts.count < Self.receiptLimit,
              case .unresolved(let requests, _) = submission.intent.publication,
              requests.count <= Self.requestsPerIntent else { return false }
        receipts[key] = submission
        return true
    }

    func unresolvedIntent(for draft: ComposerDraft, text: String) -> ComposerDraft.Intent? {
        receipts.values.first { send in
            send.draftGeneration == draftGeneration && send.authority.sharesChannelAuthority(with: draft.authority) &&
                send.intent.text.trimmedWhitespace.utf8.elementsEqual(text.utf8)
        }?.intent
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
            next.pending = nil
            return (next, .unknown(pending))
        case let .receipt(receipt, hubs):
            guard let request = receipt.request_id,
                  receipt.operation == nil || receipt.operation == "send_signal" else { return (self, nil) }
            // A state refresh is not a send receipt, even with the same request ID.
            guard receipt.failed || receipt.op == "composer_result" else { return (self, nil) }
            guard var submission = receipts.values.first(where: { send in
                if case .unresolved(let requests, _) = send.intent.publication { return requests.contains(request) }
                return false
            }), case .unresolved(let requests, _) = submission.intent.publication else { return (self, nil) }
            let key = submission.intent.key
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
            if next.pending?.intent.key == key { next.pending = nil }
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
                    next.receipts.removeValue(forKey: key)
                    return (next, .rejected(submission, message))
                }
                return (next, .unknown(submission, requests.count == 1 ? message : nil))
            }
            if receipt.signal_id != nil, reference == nil { return (next, .unknown(submission)) }
            next.receipts.removeValue(forKey: key)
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
        receipts = receipts.filter { $0.value.owner.hub != hub }
        guard pending?.owner.hub == hub else { return nil }
        let request = pending?.requestId
        pending = nil
        return request
    }
}

extension Companion {
    var directoryWatch: WorkspaceNavigation.DirectoryWatch {
        if activeDirectoryMode == .activity {
            return directoryHub.isEmpty ? .all : .scoped([directoryHub], nil)
        }
        guard matchesDirectoryProjection, let coverage = directoryQueryState.coverage, coverage.scope.all_hubs != true else { return .all }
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
        selectWorkspace(scope)
    }

    func selectWorkspace(_ requested: WorkspaceNavigation.Scope) {
        var scope = requested
        let enabled = enabledDirectoryHubs
        scope.directory.hub = clampedWorkspaceHub(scope.directory.hub, enabled: enabled)
        scope.activity.hub = clampedWorkspaceHub(scope.activity.hub, enabled: enabled)
        let changedMode = scope.activeDirectoryMode != activeDirectoryMode
        if changedMode, mountedDirectoryMode == activeDirectoryMode { saveDirectoryViewport() }
        let previous = workspaceNavigation
        guard let next = previous.selecting(scope) else { return }
        workspaceNavigation = next
        guard next.scopeRevision != previous.scopeRevision else { return }
        directoryQueryState.coverage = nil
        if changedMode || next.scope.search.hub != previous.scope.search.hub {
            directoryWarnings = []
            directoryWarningKinds = [:]
            endDirectoryVisit()
            directoryDirty = true
        } else {
            resetDirectoryActionContext()
        }
    }
    var activeDirectoryMode: DirectoryMode { workspaceNavigation.scope.activeDirectoryMode }
    var activeActivityFilter: ActivityFilter {
        get { workspaceNavigation.scope.activeActivityFilter }
        set { selectWorkspace(\.activeActivityFilter, newValue) }
    }
    var directoryQuery: String {
        get { workspaceNavigation.scope.search.query }
        set { selectWorkspace(\.search.query, newValue) }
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
        get { workspaceNavigation.scope.search.hub }
        set { selectWorkspace(\.search.hub, newValue) }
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
            if newValue == nil {
                activityProjection.protectedBulk = nil
                activityProjection.activityOffset = nil
                activityProjection.activityNextOffset = nil
            }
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
            let rowGeneration: String?
        }
        // Capture the unresolved intent, including this request and any earlier lookups.
        let intent: ComposerDraft.Intent
        let owner: DiagnosticOwner
        var requestId: String? { owner.requestID }
        var replyAck: ReplyAck?
        let authority: Hub
        let scopeRevision: Int
        let draftGeneration: Int
        var protectionDeadline: Date? {
            if case .unresolved(_, let since) = intent.publication { return since.addingTimeInterval(ComposerDraft.Intent.protectionWindow) }
            return nil
        }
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

    func rejectUnsentComposer(_ request: String, message: String) {
        guard let submission = pendingComposer, submission.requestId == request else { return }
        if ownsComposerDraft(submission) {
            if let draft = composerState.draft,
               let earlier = composerAttempts.unresolvedIntent(for: draft, text: draft.intent.text.trimmedWhitespace) {
                composerState.draft?.intent.publication = earlier.publication
            } else {
                composerExpiryTimer?.invalidate()
                composerState.draft?.intent.publication = .fresh
            }
        }
        pendingComposer = nil
        showComposerFailure(message, for: submission)
    }

    var checkingComposerSendStatus: Bool {
        guard pendingComposer == nil, supportsComposerReconciliation, let draft = composerState.draft,
              case .unresolved(_, let since) = draft.intent.publication,
              let hub = hubs.first(where: { $0.name == draft.hub && $0.enabled }),
              hub.authority_epoch != nil, hub.authenticatedPrincipal != nil,
              draft.authority?.sharesChannelAuthority(with: hub) == true else { return false }
        let now = composerNow()
        return since <= now && now < since.addingTimeInterval(ComposerDraft.Intent.protectionWindow)
    }

    func reconcileComposerDraftEdit() {
        guard var draft = composerState.draft,
              (composerInputField?.currentEditor() as? NSTextInputClient)?.hasMarkedText() != true else { return }
        let text = composerDraftText
        let payload = text.trimmedWhitespace
        if payload.utf8.elementsEqual(draft.intent.text.trimmedWhitespace.utf8) {
            draft.intent.text = text
            composerState.draft = draft
            composerDraftEdited()
        } else if let recovered = composerAttempts.unresolvedIntent(for: draft, text: payload) {
            draft.intent = recovered
            draft.intent.text = text
            draft.error = "Send outcome unknown. Check Send Status before sending again."
            composerState.draft = draft
            composerExpiryTimer?.invalidate()
            if case .unresolved(_, let since) = recovered.publication {
                let remaining = since.addingTimeInterval(ComposerDraft.Intent.protectionWindow).timeIntervalSince(composerNow())
                if remaining > 0 {
                    let timer = Timer(timeInterval: remaining, repeats: false) { [weak self] _ in
                        self?.updateComposerPendingPresentation()
                    }
                    composerExpiryTimer = timer
                    RunLoop.main.add(timer, forMode: .common)
                }
            }
        } else { composerDraftEdited() }
        updateComposerPendingPresentation()
    }

    func updateComposerPendingPresentation() {
        if let send = composerSendButton {
            send.reservedTitles = [("Send ⏎", nil), ("Sending…", nil), ("✓ Sent", nil)]
            if checkingComposerSendStatus { send.reservedTitles.append(("Check Send Status", nil)) }
            if pendingComposer == nil {
                // layoutComposer owns availability, including authority revocation.
                send.clearFeedback(title: checkingComposerSendStatus ? "Check Send Status" : "Send ⏎",
                                   accessibilityLabel: checkingComposerSendStatus ? "Check Send Status (Return)" : "Send message (Return)")
            } else {
                send.setPending("Sending…")
                send.toolTip = "Sending message…"
                send.setAccessibilityLabel(send.toolTip)
            }
            send.frame.size.width = send.reservedWidth
        }
        layoutComposer()
        if checkingComposerSendStatus, composerSendButton?.isEnabled == true {
            composerSendButton?.toolTip = "Check Send Status (Return)"
        }
        updateDirectoryWarnings()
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
        defer { updateComposerPendingPresentation() }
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
            if let ack = submission.replyAck, let item = activityAllItems.first(where: {
                $0.activityIdentity == ack.identity && $0.listener_id == ack.listenerID &&
                    (submission.authority.human_listener_id == nil || $0.listener_id == submission.authority.human_listener_id) &&
                    Self.sameReplyTarget($0.replyTarget, ack.target, in: ack.identity.hub) && $0.row_generation == ack.rowGeneration
            }), let action = activityAcknowledgement(for: item) {
                emit(action, userInitiated: false, from: .directory)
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
        guard activityResultsUsable, (next.activityOffset ?? 0) == 0 else { return changed }
        // A first page supplies a fresh fence for this Hub, even if its rows did not change.
        var resumed = false
        for (request, mutation) in pendingActivityMutations {
            guard let minimum = mutation.refreshSequence(coveredBy: serverActivityHub),
                  directoryQueryState.attempt.querySeq >= minimum else { continue }
            retireActivityMutation(request)
            resumed = true
        }
        return changed || resumed
    }
}
