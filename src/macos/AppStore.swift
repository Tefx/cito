import Combine
import Foundation

struct UpdateCandidate: Equatable {
    let version: String
    let homebrew: Bool
    let major: Bool

    init?(_ state: UpdateState?) {
        guard let state, let version = state.latest_version, !version.isEmpty else { return nil }
        switch (state.install_ownership, state.state) {
        case (.homebrewManaged, .homebrewAvailable): homebrew = true
        case (.standaloneManaged, .available), (.standaloneManaged, .confirmationRequired): homebrew = false
        default: return nil
        }
        self.version = version
        major = state.major_jump || state.state == .confirmationRequired
    }

    var versionLabel: String { "v\(version)" }
    var installsFromMenu: Bool { !homebrew && !major }
}

struct AppAlert: Equatable {
    let title: String
    let detail: String
}

@MainActor
struct ConfirmationRequest: Identifiable {
    enum Surface { case directory, inbox, settings }
    enum DefaultAction { case cancel, accept }
    let id = UUID()
    let surface: Surface
    let title: String
    let detail: String
    let acceptTitle: String
    let defaultAction: DefaultAction
    var destructive = false
    let isCurrent: () -> Bool
    let complete: (Bool) -> Void
}

@MainActor
final class AppStore: ObservableObject {
    enum Editor: Hashable {
        case composer, reply, rename
        case settingsHostName, settingsHostPort
        case settingsHubField(SettingsStore.HubField), settingsChannelField(SettingsStore.ChannelField)
    }

    struct ApprovalCard: Identifiable {
        let approval: ManagementApproval
        let urgent: Bool
        var id: ManagementApproval.ID { approval.id }
        var consequence: String { describeConsequence(approval) }
        var requester: String? { approval.requester_title.map(singleLineDisplayText) }
        // Keep requester-authored notes separate from the reviewed consequence.
        var untrustedNote: String? { approval.reason.map(singleLineDisplayText) }
    }

    struct Draft: Equatable {
        let generation: UUID
        let original: OpaqueString
        let text: OpaqueString
        var dirty: Bool { original != text }
    }

    private struct Restart {
        enum Phase { case offered, decided(confirm: Bool, drafts: [Editor: Draft]) }
        let token: OpaqueString
        let deadline: Date
        let wireDeadline: DispatchTime?
        var phase: Phase
    }

    private enum Lifecycle { case running, quitting, finished }
    typealias Writer = @MainActor (OutboundRequest.Prepared, DispatchTime?, (@MainActor @Sendable (String?) -> Void)?) -> Void
    private let transport: Transport
    private let write: Writer
    let now: () -> Date
    private var lifecycle = Lifecycle.running
    private var started = false
    private var restart: Restart?
    private var expiredRestart: OpaqueString?
    private var restartTimer: Timer?
    private var quitWork: DispatchWorkItem?
    private var queue: [ConfirmationRequest] = []
    private var completionInProgress = false
    private var fences: [String: () -> ControlFence?] = [:]
    private var approvalRequests: [String: ManagementApproval] = [:]
    @Published private var approvalFailures: [ManagementApproval.ID: (review: ManagementApproval, message: String)] = [:]
    private lazy var receipts = ReceiptTracker(now: now) { [weak self] settlements in
        for settlement in settlements { self?.settle(settlement, frame: nil) }
    }

    let menu = MenuStore()
    let workspace = WorkspaceStore()
    let settings = SettingsStore()
    let copyFeedback = CopyFeedback()
    @Published private(set) var statusItemPresentation = StatusItemPresentation()
    @Published private(set) var hubs: [Hub] = []
    enum UpdateFailure { case check, install, unspecified }
    @Published private(set) var update: UpdateState?
    private(set) var updateFailure: UpdateFailure?
    @Published private(set) var alert: AppAlert?
    @Published private(set) var confirmation: ConfirmationRequest?
    @Published private(set) var drafts: [Editor: Draft] = [:]
    @Published private(set) var draftEditFenceActive = false
    @Published private(set) var approvals = ApprovalProjection()
    @Published private(set) var approvalClock = Date()
    @Published private(set) var shortcut: GlobalHotKey.Preference?

    var captureEditors: () -> Bool = { true }
    var onReopen: () -> Void = {}
    var onReviewApproval: () -> Void = {}
    var onExit: (_ nativeQuit: Bool) -> Void = { _ in }
    var candidate: UpdateCandidate? { UpdateCandidate(update) }
    var defaultHub: Hub? { hubs.first { $0.enabled && $0.is_default } ?? hubs.first(where: \.enabled) }
    var approvalAttentionCount: Int { approvals.offers.filter { $0.settlement.expiresAt > approvalClock }.count }
    func approvalFailure(_ id: ManagementApproval.ID) -> String? {
        guard let name = id.authority.hub, hub(name)?.action_authority == id.authority else { return nil }
        return approvalFailures[id]?.message
    }
    func approvalFailure(_ approval: ManagementApproval) -> String? {
        guard let failure = approvalFailures[approval.id], failure.review.sameReview(as: approval) else { return nil }
        return failure.message
    }
    var pendingApprovals: [ManagementApproval] { approvals.pending(at: approvalClock) }
    var approvalCards: [ApprovalCard] {
        pendingApprovals.map { .init(approval: $0, urgent: NativeSurfaceTokens.isUrgent(expiresAt: $0.settlement.expiresAt, now: approvalClock)) }
    }
    var restartIsOffered: Bool {
        guard let restart, case .offered = restart.phase else { return false }
        return now() < restart.deadline
    }
    var capturedRestartDrafts: [Editor: Draft]? {
        guard let restart, case .decided(true, let captured) = restart.phase else { return nil }
        return captured
    }

    init(transport: Transport = Transport(), now: @escaping () -> Date = Date.init, writer: Writer? = nil) {
        self.transport = transport
        self.now = now
        write = writer ?? { transport.write($0, before: $1, onFailure: $2) }
        menu.app = self
        workspace.app = self
        settings.app = self
    }

    func start(fd: Int32 = STDIN_FILENO) {
        guard !started else { return }
        started = true
        transport.start(fd: fd, receive: { [weak self] in self?.receive($0, receivedAt: $1) },
                        onEOF: { [weak self] in self?.finish() })
    }

    func quit() {
        guard lifecycle == .running else { return }
        lifecycle = .quitting
        if let request = try? OutboundRequest(.quit).prepare() { write(request, nil, nil) }
        let work = DispatchWorkItem { [weak self] in self?.finish() }
        quitWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5, execute: work)
    }

    private func finish() {
        guard lifecycle != .finished else { return }
        let nativeQuit = lifecycle == .quitting
        lifecycle = .finished
        quitWork?.cancel()
        restartTimer?.invalidate()
        workspace.resetActivityMutations()
        onExit(nativeQuit)
    }

    func hub(_ name: String) -> Hub? { hubs.first { $0.name == name && $0.enabled } }
    func isPending(_ request: String) -> Bool { receipts.isPending(request) }

    func notice(_ title: String, _ detail: String) { alert = .init(title: title, detail: detail) }
    func dismissAlert() { alert = nil }

    @discardableResult
    func edit(_ editor: Editor, text: String, original: String = "") -> Bool {
        guard !draftEditFenceActive else { return false }
        let previous = drafts[editor]
        drafts[editor] = .init(generation: previous?.generation ?? UUID(), original: previous?.original ?? .init(wrappedValue: original),
                               text: .init(wrappedValue: text))
        return true
    }

    func discard(_ editor: Editor) {
        guard !draftEditFenceActive else { return }
        drafts.removeValue(forKey: editor)
    }

    func commit(_ editor: Editor, submitted: Draft) {
        guard !draftEditFenceActive, let current = drafts[editor], current.generation == submitted.generation,
              current.original == submitted.original else { return }
        drafts[editor] = current.text == submitted.text ? nil : .init(generation: current.generation, original: submitted.text, text: current.text)
    }

    func enqueue(_ request: ConfirmationRequest) {
        queue.append(request)
        advanceConfirmation()
    }

    private func advanceConfirmation() {
        guard !completionInProgress, confirmation == nil else { return }
        while !queue.isEmpty {
            let next = queue.removeFirst()
            if next.isCurrent() { confirmation = next; return }
        }
    }

    func resolveConfirmation(_ id: UUID, accepted: Bool) {
        guard let current = confirmation, current.id == id else { return }
        completionInProgress = true
        confirmation = nil
        if current.isCurrent() { current.complete(accepted) }
        else if accepted { notice("Review expired", "The target changed. Review it again before continuing.") }
        completionInProgress = false
        advanceConfirmation()
    }

    @discardableResult
    func emit(_ request: OutboundRequest, deadline: DispatchTime? = nil) -> Bool {
        guard lifecycle == .running, let prepared = try? request.prepare() else { return false }
        write(prepared, deadline, nil)
        return true
    }

    @discardableResult
    func submit(_ request: OutboundRequest, fence: (() -> ControlFence?)? = nil,
                directory: DirectoryQueryAttempt.Scope? = nil, deadline: DispatchTime? = nil) -> String? {
        guard lifecycle == .running else { return nil }
        let current = fence?()
        guard fence == nil || current != nil else { return nil }
        var action = request
        if action.requestID == nil { action.fields["request_id"] = UUID().uuidString }
        do {
            let prepared = try receipts.prepare(action, fence: current, directory: directory)
            guard let id = prepared.requestID else { return nil }
            fences[id] = fence
            write(prepared, deadline) { [weak self] id in
                guard let self, let id, let settlement = receipts.loseTransport(for: id) else { return }
                settle(settlement, frame: nil)
            }
            return id
        } catch {
            notice("Action not sent", "Review the input and try again.")
            return nil
        }
    }

    func retire(_ request: String) {
        fences[request] = nil
        receipts.loseTransport(for: request)
    }

    func publishComposer(_ prepared: OutboundRequest.Prepared) -> Bool {
        guard lifecycle == .running, !draftEditFenceActive else { return false }
        write(prepared, nil) { [weak self] id in
            if let id { self?.workspace.composerTransportLost(id) }
        }
        return true
    }

    func receive(_ envelope: IncomingFrame.Envelope, receivedAt: DispatchTime = .now()) {
        guard lifecycle == .running else { return }
        let receipt = envelope.receipt
        let frame = envelope.frame
        if case .reopenUI(let id) = frame {
            let deadline = receivedAt + .seconds(5)
            guard !id.isEmpty, DispatchTime.now() < deadline else { return }
            emit(.init(.reopenAck, fields: ["reopen_id": id]), deadline: deadline)
            onReopen()
            return
        }
        let settlement = receipts.receive(envelope, currentFence: receipt.request_id.flatMap { fences[$0]?() },
                                          currentDirectory: workspace.queryScope)
        let matched = settlement?.receipt != nil
        let accepted = matched && !receipt.failed && (settlement?.outcome == .committed || settlement?.outcome == .accepted)
        let unreadBefore = workspace.unreadCount
        switch frame {
        case .state(let state):
            // An identified state receipt is not a passive refresh; don't apply
            // a stale action's readback to the current authority or editor.
            if receipt.request_id == nil || accepted {
                if let snapshot = state.snapshot { apply(snapshot, activity: state.activity) }
                if let payload = state.settings { settings.apply(payload, receipt: receipt) }
                if let hostName = state.host_name { settings.applyHostName(hostName) }
                if let preference = state.global_shortcut ?? state.settings?.global_shortcut { shortcut = preference }
                if let update = state.update ?? state.settings?.update { applyUpdate(update, receivedAt: receivedAt) }
                // Exact removal refreshes only its originating visit in settle().
                if settlement?.op != .clearActivityHistory { workspace.applyPassiveActivity(state.activity) }
            }
        case .directory(let page):
            if accepted, let id = receipt.request_id { workspace.applyDirectory(page, request: id) }
        case .settings(let frame):
            if accepted || receipt.request_id == nil {
                if let payload = frame.settings { settings.apply(payload, receipt: receipt) }
                if let preference = frame.global_shortcut ?? frame.settings?.global_shortcut { shortcut = preference }
                if let update = frame.update ?? frame.settings?.update { applyUpdate(update, receivedAt: receivedAt) }
            } else if matched, settlement?.op == .setHostHub, let payload = frame.settings {
                settings.applyFailedPortReadback(payload)
            }
        case .hubInvite(let invite):
            if accepted { settings.applyInvite(invite, request: receipt.request_id) }
        case .pairCode(let pair): settings.applyPairCode(pair, receipt: receipt)
        case .channelTestResult(let result):
            if accepted { settings.applyTestResult(result, receipt: receipt) }
        case .composerResult: workspace.receiveComposer(receipt)
        case .activityMessage(let raw):
            if accepted { workspace.receiveActivityCopy(raw, request: receipt.request_id) }
        case .activityMessageBody(let body):
            if accepted { workspace.receiveActivityBody(body, receipt: receipt) }
        case .error(let failure):
            if matched, let update = failure.update, let operation = settlement?.op {
                if operation == .checkForUpdates { applyUpdate(update, failedOperation: .check) }
                if operation == .installUpdate { applyUpdate(update, failedOperation: .install) }
            }
            workspace.receiveComposer(receipt)
            if receipt.request_id == nil, let error = receipt.error { notice("Daemon error", error) }
        case nil:
            workspace.receiveComposer(receipt)
            if receipt.request_id == nil, let error = receipt.error { notice("Daemon error", error) }
        case .reopenUI: break
        }
        if let settlement { settle(settlement, frame: frame) }
        if workspace.unreadCount != unreadBefore {
            refreshStatusItem()
        }
    }

    private func settle(_ settlement: ReceiptTracker.Settlement, frame: IncomingFrame?) {
        fences[settlement.requestID] = nil
        if let review = approvalRequests.removeValue(forKey: settlement.requestID) {
            if let status = settlement.receipt?.settlement, status.isTerminalDecision, settlement.outcome == .committed {
                approvals.settle(status, authority: review.id.authority)
            } else {
                approvals.clearSubmit(id: review.id)
                if hub(review.hub)?.action_authority == review.hub_authority {
                    let message = settlement.receipt?.error ?? "The Hub did not confirm the decision."
                    approvalFailures[review.id] = (review, message)
                }
            }
            refreshApprovals()
        }
        if case .error(let failure) = frame { workspace.settle(settlement, failure: failure) }
        else { workspace.settle(settlement) }
        let resolvedHubName: String?
        if case .settings(let payload) = frame { resolvedHubName = payload.config?.resolved_name }
        else { resolvedHubName = nil }
        settings.settle(settlement, resolvedHubName: resolvedHubName)
        menu.settle(settlement)
        if settlement.op == .confirmStagedRestart,
           settlement.outcome == .failed || settlement.outcome == .authorityChanged {
            retireRestart()
            notice("Could not restart", settlement.receipt?.error ?? "The restart request is no longer valid.")
        }
        if settlement.op == .control, settlement.outcome != .committed, let error = settlement.receipt?.error {
            notice("Control action failed", error)
        }
    }

    private func apply(_ snapshot: StateFrame.Snapshot, activity: ActivityPage) {
        let previousHubs = hubs
        hubs = snapshot.hubs
        workspace.applySnapshot(snapshot, activity: activity)
        menu.apply(snapshot, previousHubs: previousHubs)
        settings.applySnapshot(snapshot)
        approvals.apply(pending: snapshot.pending_approvals, recent: snapshot.recent_approvals,
                        observedAuthorities: snapshot.approvals_observed_authorities, hubs: hubs, now: now())
        refreshApprovals()
    }

    func refreshApprovals() {
        approvalClock = now()
        let current = Set(approvals.offers.map(\.id))
        approvalFailures = approvalFailures.filter { current.contains($0.key) || workspace.approvalReview?.approval == $0.key }
        menu.refreshAlerts()
        refreshStatusItem()
    }

    private func refreshStatusItem() {
        let next = menu.statusItemPresentation(unreadCount: workspace.unreadCount ?? 0)
        if statusItemPresentation != next { statusItemPresentation = next }
    }

    func reviewApproval(_ approval: ManagementApproval) {
        guard approvals.pending(at: now()).contains(where: { $0.sameReview(as: approval) }) else { return }
        workspace.reviewApproval(approval)
        onReviewApproval()
    }

    func decideApproval(_ approval: ManagementApproval, decision: ApprovalDecision, review: WorkspaceStore.ApprovalReview? = nil) {
        guard !draftEditFenceActive, let current = hub(approval.hub), current.action_authority == approval.hub_authority,
              current.can_manage_trust == true else { return }
        if let review {
            guard review == workspace.approvalReview, review.approval == approval.id else { return }
        } else if decision != .deny, !menu.approvalHeadline(for: approval).canApproveDirectly { return }
        guard approvals.beginSubmit(approval, now: now()) else { return }
        approvalFailures[approval.id] = nil
        let fields: [String: Any] = ["hub": approval.hub, "expected_authority": approval.hub_authority.wireValue,
                                    "approval_id": approval.settlement.approval_id, "decision": decision.rawValue]
        if let request = submit(.init(.approvalDecide, fields: fields), fence: { [weak self] in
            self?.hub(approval.hub).flatMap { $0.action_authority == approval.hub_authority ? ControlFence($0) : nil }
        }) { approvalRequests[request] = approval }
        else { approvals.clearSubmit(id: approval.id) }
        refreshApprovals()
    }

    func stopDevice(_ reviewed: DeviceStopSnapshot) {
        let current: () -> DeviceStopSnapshot? = { [weak self] in self?.menu.stopSnapshot(host: reviewed.hostID) }
        guard !draftEditFenceActive, current() == reviewed, let action = reviewed.remoteAction else { return }
        enqueue(.init(surface: .directory, title: "Stop all sessions on this device?",
                      detail: "Turn off Auto Listen and stop \(reviewed.affected.count) reviewed enrollments.",
                      acceptTitle: "Stop All Sessions", defaultAction: .cancel, destructive: true,
                      isCurrent: { [weak self] in self?.draftEditFenceActive == false && current() == reviewed },
                      complete: { [weak self] accepted in
            guard accepted, let self, let hubName = reviewed.authority.hub else { return }
            submit(action, fence: { [weak self] in
                self?.hub(hubName).map { ControlFence($0, target: .init(device: .init(wrappedValue: reviewed.hostID), stop: reviewed)) }
            })
        }))
    }

    func applyUpdate(_ state: UpdateState, receivedAt: DispatchTime? = nil, failedOperation: UpdateFailure? = nil) {
        if state.progress == .failed {
            let observed: UpdateFailure = switch update?.progress {
            case .checking: .check
            case .installing, .verifying, .staged: .install
            case .failed where update == state: updateFailure ?? .unspecified
            default: .unspecified
            }
            updateFailure = failedOperation ?? observed
        } else { updateFailure = nil }
        update = state
        guard state.progress == .staged, state.install_ownership == .standaloneManaged,
              let id = state.restart_request, !id.isEmpty else { retireRestart(); return }
        let token = OpaqueString(wrappedValue: id)
        guard token != restart?.token, token != expiredRestart else { return }
        retireRestart()
        let deadline = receivedAt.map { $0 + .seconds(600) }
        let remaining = deadline.map { end -> TimeInterval in
            let current = DispatchTime.now().uptimeNanoseconds
            return end.uptimeNanoseconds > current ? Double(end.uptimeNanoseconds - current) / 1e9 : 0
        } ?? 600
        restart = .init(token: token, deadline: now().addingTimeInterval(remaining), wireDeadline: deadline, phase: .offered)
        let timer = Timer(timeInterval: remaining, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated { self?.expireRestart() }
        }
        restartTimer = timer
        RunLoop.main.add(timer, forMode: .common)
        RunLoop.main.add(timer, forMode: .eventTracking)
        guard restartIsOffered else { retireRestart(); return }
        if captureEditors(), !drafts.values.contains(where: \.dirty) { decideRestart(token, confirm: true); return }
        enqueue(.init(surface: .settings, title: "Restart Cito to finish updating?",
                      detail: "Unsaved drafts will be lost when Cito restarts.", acceptTitle: "Restart",
                      defaultAction: .cancel, destructive: true,
                      isCurrent: { [weak self] in self?.restart?.token == token && self?.restartIsOffered == true },
                      complete: { [weak self] in self?.decideRestart(token, confirm: $0) }))
    }

    func expireRestart() {
        if let restart, now() >= restart.deadline || restart.wireDeadline.map({ DispatchTime.now() >= $0 }) == true {
            retireRestart()
        }
    }

    private func retireRestart() {
        if let restart { expiredRestart = restart.token; retire(restart.token.wrappedValue) }
        restartTimer?.invalidate()
        restartTimer = nil
        restart = nil
        draftEditFenceActive = false
    }

    private func decideRestart(_ token: OpaqueString, confirm: Bool) {
        expireRestart()
        guard let current = restart, current.token == token, case .offered = current.phase else { return }
        if confirm && !captureEditors() {
            notice("Finish editing first", "Commit the current text composition before restarting.")
            decideRestart(token, confirm: false)
            return
        }
        let id = token.wrappedValue
        restart?.phase = .decided(confirm: confirm, drafts: confirm ? drafts : [:])
        draftEditFenceActive = confirm
        if submit(.init(.confirmStagedRestart, fields: ["restart_request": id, "request_id": id, "confirm": confirm]),
                  deadline: current.wireDeadline) == nil { retireRestart() }
    }
}
