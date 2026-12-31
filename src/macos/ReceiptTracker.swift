import Foundation

/// Identity and pre-image captured from the displayed control, not re-resolved
/// from a replacement Hub or the default binding at receipt time.
struct ControlFence: Equatable {
    struct Target: Equatable {
        enum Binding: Equatable { case notApplicable, absent, present(LocalBinding) }
        var binding: Binding = .notApplicable
        var node: OpaqueString?
        var listener: OpaqueString?
        var session: OpaqueString?
        var device: OpaqueString?
        var deviceIncarnation: OpaqueString?
        var channel: OpaqueString?
        var service: OpaqueString?
        var serviceGeneration: OpaqueString?
        var bindingRevision: OpaqueString?
        var controlRevision: Int64?
        var enrollmentRevision: Int64?
        var rowGeneration: OpaqueString?
        var stop: DeviceStopSnapshot?
    }

    let hub: String
    let endpoint: String
    let endpointIsResolved: Bool
    let authMode: String
    let principal: String?
    let legacyUser: String?
    let epoch: UInt64?
    private(set) var instance: String?
    private(set) var profileGeneration: OpaqueString?
    let target: Target

    init(_ hub: Hub, authority: ChannelAuthority? = nil, target: Target = .init()) {
        let wire = authority ?? hub.action_authority
        self.hub = hub.name
        endpoint = wire?.endpoint ?? hub.resolvedEndpoint
        endpointIsResolved = wire != nil || hub.endpoint != nil
        authMode = wire?.auth_mode ?? hub.auth_mode
        principal = wire == nil ? hub.authenticatedPrincipal : wire?.principal_id
        legacyUser = principal == nil ? hub.user : nil
        epoch = wire?.epoch ?? hub.authority_epoch
        instance = wire?.instance
        profileGeneration = hub.profile_generation.map(OpaqueString.init(wrappedValue:))
        self.target = target
    }

    // Neither bearer rotation nor a profile edit alone transfers draft ownership.
    // Control equality and wire receipts still match their specific pre-images.
    func sharesDraftAuthority(with other: Self) -> Bool {
        var lhs = self, rhs = other
        lhs.instance = nil
        rhs.instance = nil
        lhs.profileGeneration = nil
        rhs.profileGeneration = nil
        return lhs == rhs
    }

    func sharesProfileAuthority(with other: Self) -> Bool {
        profileGeneration == other.profileGeneration && sharesDraftAuthority(with: other)
    }

    func matches(_ authority: ReceiptAuthority, signInCommit: Bool = false) -> Bool {
        guard authority.hub == hub || (instance == nil && authority.hub == nil),
              (!endpointIsResolved && instance == nil) || authority.endpoint == endpoint,
              authority.auth_mode == authMode || (instance == nil && authority.auth_mode == nil) else { return false }
        if signInCommit { return true }
        return authority.principal_id == principal && (epoch == nil || authority.epoch == epoch) &&
            (instance == nil || authority.instance == instance)
    }

    fileprivate func permitsSignIn(to next: Self?, action: String?) -> Bool {
        guard let next, hub == next.hub, authMode == next.authMode, endpoint == next.endpoint,
              profileGeneration == next.profileGeneration else { return false }
        if next.principal == nil { return principal == nil }
        return principal == nil || next.principal == principal || action == "switch_account"
    }
}

// One bounded retry on projection loss within the same Directory visit/scope.
struct DirectoryQueryAttempt {
    struct Scope: Equatable {
        enum Surface: Hashable { case directory, inbox }
        let visit: Int, revision: Int
        let surface: Surface

        init(visit: Int, revision: Int, surface: Surface = .directory) {
            self.visit = visit
            self.revision = revision
            self.surface = surface
        }
    }

    private enum Phase {
        case waiting(OpaqueString, retried: Bool), failed(retried: Bool), current(OpaqueString)
    }
    private var visits: [Scope.Surface: (scope: Scope, phase: Phase)] = [:]
    private(set) var querySeq: UInt64 = 0

    private var waiting: (scope: Scope, id: OpaqueString, retried: Bool)? {
        for (scope, phase) in visits.values {
            if case .waiting(let id, let retried) = phase { return (scope, id, retried) }
        }
        return nil
    }

    mutating func start(_ request: OpaqueString, in scope: Scope) -> OpaqueString? {
        let old = waiting
        if let old { visits[old.scope.surface]?.phase = .failed(retried: old.retried) }
        let retried: Bool
        if let previous = visits[scope.surface], previous.scope == scope, case .failed(let spent) = previous.phase {
            retried = spent
        } else { retried = false }
        querySeq += 1
        visits[scope.surface] = (scope, .waiting(request, retried: retried))
        return old?.id
    }

    func isPending(_ request: OpaqueString) -> Bool { waiting?.id == request }

    func canProject(_ request: String) -> Bool {
        let id = OpaqueString(wrappedValue: request)
        return isPending(id) || visits.values.contains {
            if case .current(let current) = $0.phase { return current == id }
            return false
        }
    }

    mutating func succeed(_ request: OpaqueString) {
        if let current = waiting, current.id == request { visits[current.scope.surface]?.phase = .current(request) }
    }

    mutating func fail(_ request: OpaqueString, retryable: Bool) -> Bool {
        guard let current = waiting, current.id == request else { return false }
        let retry = retryable && !current.retried
        visits[current.scope.surface]?.phase = .failed(retried: current.retried || retry)
        return retry
    }
}

@MainActor
final class ReceiptTracker {
    nonisolated static let timeout: TimeInterval = 120
    enum AdmissionError: Error { case missingID, duplicateID, missingDirectoryScope, missingFence }
    enum Outcome: Equatable { case committed, accepted, failed, unknown, authorityChanged }
    enum FollowUp: Equatable { case none, retryDirectory(DirectoryQueryAttempt.Scope) }
    struct Settlement {
        let requestID: String
        let op: OutboundOp
        let outcome: Outcome
        let receipt: ReceiptEnvelope?
        let followUp: FollowUp
    }

    private struct Pending {
        let op: OutboundOp
        let hub: String?
        let target: ReceiptTarget
        let fence: ControlFence?
        let requiresWireAuthority: Bool
        let deadline: TimeInterval
        let directory: DirectoryQueryAttempt.Scope?
        let directoryActivity: Bool
        let settingsReceiptAlias: Bool
        var signIn: Bool { op == .hubAction && ["login", "sign_in", "switch_account"].contains(target.action ?? "") }
    }

    private let clock: () -> TimeInterval
    private let onExpiry: (([Settlement]) -> Void)?
    private var timer: Timer?
    private var pending: [OpaqueString: Pending] = [:]
    private(set) var directoryAttempt = DirectoryQueryAttempt()

    // Pure consumers can advance an injected clock and call expire explicitly.
    // A shell providing an observer gets one wakeup at the next receipt deadline.
    init(now: (() -> Date)? = nil, onExpiry: (([Settlement]) -> Void)? = nil) {
        clock = now.map { clock in { clock().timeIntervalSinceReferenceDate } }
            ?? { Double(DispatchTime.now().uptimeNanoseconds) / 1e9 }
        self.onExpiry = onExpiry
    }

    deinit { timer?.invalidate() }

    private func scheduleExpiry() {
        timer?.invalidate()
        timer = nil
        guard let onExpiry, let deadline = nextDeadline else { return }
        let next = Timer(timeInterval: max(0, deadline - clock()), repeats: false) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                let expired = self.expire()
                if !expired.isEmpty { onExpiry(expired) }
            }
        }
        timer = next
        RunLoop.main.add(next, forMode: .common)
        RunLoop.main.add(next, forMode: .eventTracking)
    }

    func prepare(_ action: OutboundRequest, fence: ControlFence? = nil,
                 directory scope: DirectoryQueryAttempt.Scope? = nil) throws -> OutboundRequest.Prepared {
        let prepared = try action.prepare()
        guard let requestID = prepared.requestID, !requestID.isEmpty else { throw AdmissionError.missingID }
        let id = OpaqueString(wrappedValue: requestID)
        guard pending[id] == nil else { throw AdmissionError.duplicateID }
        if action.op.isDirectoryQuery && scope == nil { throw AdmissionError.missingDirectoryScope }
        let requiresWireAuthority = action.fields["expected_authority"] != nil
        if requiresWireAuthority && fence == nil { throw AdmissionError.missingFence }
        if action.op.isDirectoryQuery, let scope, let old = directoryAttempt.start(id, in: scope) { pending[old] = nil }
        var target = ReceiptTarget(action: action.fields)
        target.hub = fence?.hub ?? target.hub
        pending[id] = .init(op: action.op, hub: target.hub, target: target, fence: fence,
                            requiresWireAuthority: requiresWireAuthority, deadline: clock() + Self.timeout, directory: scope,
                            directoryActivity: action.fields["mode"] as? String == "activity",
                            settingsReceiptAlias: action.op == .setHostHub && action.fields["port"] != nil)
        scheduleExpiry()
        return prepared
    }

    func isPending(_ id: String) -> Bool { pending[.init(wrappedValue: id)] != nil }
    var nextDeadline: TimeInterval? { pending.values.lazy.map(\.deadline).min() }

    @discardableResult
    func loseTransport(for id: String) -> Settlement? {
        let settlement = retireWithoutReceipt(.init(wrappedValue: id))
        if settlement != nil { scheduleExpiry() }
        return settlement
    }

    private func retireWithoutReceipt(_ id: OpaqueString) -> Settlement? {
        guard let value = pending.removeValue(forKey: id) else { return nil }
        _ = directoryAttempt.fail(id, retryable: false)
        return .init(requestID: id.wrappedValue, op: value.op, outcome: .unknown, receipt: nil, followUp: .none)
    }

    func expire() -> [Settlement] {
        let instant = clock()
        let expired = pending.compactMap { $0.value.deadline <= instant ? $0.key : nil }
            .sorted { $0.wrappedValue.utf8.lexicographicallyPrecedes($1.wrappedValue.utf8) }
        let settlements = expired.compactMap { retireWithoutReceipt($0) }
        scheduleExpiry()
        return settlements
    }

    /// `currentFence` is the current identity of the *same* control, including
    /// coordinates not echoed by Rust. Pass the pre-image while applying a
    /// correlated readback; passive authority changes must be reconciled first.
    func receive(_ envelope: IncomingFrame.Envelope, currentFence: ControlFence? = nil,
                 currentDirectory: DirectoryQueryAttempt.Scope? = nil) -> Settlement? {
        let receipt = envelope.receipt
        guard let requestID = receipt.requestIdentity?.string else { return nil }
        let id = OpaqueString(wrappedValue: requestID)
        guard let value = pending[id] else { return nil }
        if clock() >= value.deadline { return loseTransport(for: requestID) }
        guard matches(envelope, pending: value, current: currentFence) else { return nil }
        let outcome: Outcome
        var followUp = FollowUp.none
        if value.op.isDirectoryQuery {
            guard let scope = value.directory, scope == currentDirectory, directoryAttempt.isPending(id) else { return nil }
            let projected: Bool
            if case .directory(let directory) = envelope.frame {
                projected = value.directoryActivity ? directory.activity.activity != nil : directory.directory != nil
            } else { projected = false }
            let lost = !projected && !receipt.failed && receipt.authority_changed != true && receipt.outcome_unknown != true
            if lost && directoryAttempt.fail(id, retryable: true) { followUp = .retryDirectory(scope) }
            else if !projected || receipt.failed || receipt.authority_changed == true || receipt.outcome_unknown == true {
                _ = directoryAttempt.fail(id, retryable: false)
            } else { directoryAttempt.succeed(id) }
            outcome = lost ? .unknown : Self.outcome(receipt, acceptedPayload: projected)
        } else {
            outcome = Self.outcome(receipt, acceptedPayload: envelope.frame != nil &&
                                  (["activity_message", "activity_message_body", "hub_invite"].contains(receipt.op) ||
                                   (value.op == .openSettings && receipt.op == "settings")))
        }
        pending[id] = nil
        scheduleExpiry()
        return .init(requestID: requestID, op: value.op, outcome: outcome, receipt: receipt, followUp: followUp)
    }

    private static func outcome(_ receipt: ReceiptEnvelope, acceptedPayload: Bool) -> Outcome {
        if receipt.authority_changed == true { return .authorityChanged }
        if receipt.outcome_unknown == true { return .unknown }
        if receipt.committed == true { return .committed }
        if receipt.failed { return .failed }
        return receipt.ok == true || acceptedPayload ? .accepted : .unknown
    }

    private func matches(_ envelope: IncomingFrame.Envelope, pending: Pending, current: ControlFence?) -> Bool {
        let receipt = envelope.receipt
        // An ordinary state refresh is never publication or settlement proof.
        if receipt.op == "state", receipt.operation == nil || pending.op == .sendSignal { return false }
        // Preview opcodes remain provisional even when their payload is malformed
        // or reports an error. The daemon follows them with a Settings receipt.
        if ["pair_code", "channel_test_result", "reopen_ui"].contains(receipt.op) { return false }
        if pending.op == .channelPair, receipt.pairing_phase == .preview { return false }
        if let operation = receipt.operation, operation != pending.op.rawValue { return false }
        let implied: OutboundOp? = switch receipt.op {
        case "composer_result": .sendSignal
        case "activity_message": .copyActivityMessage
        case "activity_message_body": .readActivityMessage
        case "hub_invite": .pasteHubInvite
        case "export_hub_invite": .exportHubInvite
        default: nil
        }
        if let implied, pending.op != implied { return false }
        if receipt.op == "directory", !pending.op.isDirectoryQuery { return false }
        let channel = pending.target.channel_id
        if let channel, !receipt.agreesWithChannel(channel) { return false }
        guard receipt.operation != nil || implied != nil || receipt.failed ||
            (receipt.op == "directory" && pending.op.isDirectoryQuery) ||
            (receipt.op == "settings" && (channel != nil || pending.settingsReceiptAlias || pending.op == .openSettings)) else { return false }
        guard pending.op.isDirectoryQuery || implied != nil || receipt.failed || receipt.ok != nil ||
            receipt.committed != nil || receipt.outcome_unknown == true || receipt.authority_changed == true ||
            (pending.op == .openSettings && receipt.op == "settings") else { return false }

        var submitted = pending.target
        if pending.op == .setupSaveHub { submitted.hub = nil } // A save may resolve a new canonical name.
        if receipt.target?.agrees(with: submitted) == false { return false }
        if pending.op == .setDeviceHostName {
            guard receipt.operation == pending.op.rawValue, let host = submitted.host_id,
                  receipt.target?.hub == pending.hub,
                  receipt.target?.host_id?.utf8.elementsEqual(host.utf8) == true,
                  let fence = pending.fence else { return false }
            if receipt.authority_changed != true {
                guard let stamp = receipt.receipt_authority, fence.matches(stamp) else { return false }
                if receipt.committed == true {
                    guard receipt.ok == true, !receipt.failed,
                          receipt.device_name?.host_id.utf8.elementsEqual(host.utf8) == true else { return false }
                }
            }
        }
        if let hub = submitted.hub, let observed = receipt.hub, receipt.op != "state",
           receipt.target?.hub == nil, hub != observed { return false }
        if !receipt.failed {
            if pending.op == .setHumanDevice, receipt.target?.attach != submitted.attach { return false }
            if [.control, .approvalDecide, .managementPolicy, .sessionGrants].contains(pending.op) {
                guard let target = receipt.target, target.hub == pending.hub,
                      target.managementSubject == submitted.managementSubject, target.action == submitted.action else { return false }
                if pending.op == .approvalDecide, let settlement = receipt.settlement,
                   submitted.approval_id?.utf8.elementsEqual(settlement.approval_id.utf8) != true { return false }
            }
            if pending.op == .readActivityMessage, case .activityMessageBody(let body) = envelope.frame,
               body.identity(in: receipt).map({ identity in
                   identity.hub == submitted.hub && identity.signalID.utf8.elementsEqual((submitted.signal_id ?? "").utf8) &&
                       identity.seq == submitted.seq
               }) != true { return false }
        }
        guard let fence = pending.fence else { return true }
        let signInCommit = pending.signIn && receipt.committed == true && !receipt.failed
        if receipt.authority_changed == true {
            return receipt.origin_authority.map { fence.matches($0, signInCommit: false) } == true
        }
        // Profile deletion has no live authority; require exact committed absence.
        if pending.op == .setupRemoveHub, receipt.op == "state", receipt.ok == true, receipt.committed == true,
           current == nil || current == fence, receipt.receipt_authority == nil, receipt.target?.hub == pending.hub,
           case .state(let state) = envelope.frame,
           state.settings.map({ settings in !settings.hubs.contains { $0.name == pending.hub } }) == true { return true }
        guard current == fence || (signInCommit && fence.permitsSignIn(to: current, action: submitted.action)) else { return false }
        if let authority = receipt.receipt_authority { return fence.matches(authority, signInCommit: signInCommit) }
        // Legacy failures may have no stamp. They cannot acknowledge a commit.
        return !pending.requiresWireAuthority || fence.instance == nil || (receipt.failed && receipt.committed != true)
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
    func pending(at now: Date) -> [ManagementApproval] {
        offers.filter { $0.settlement.expiresAt > now && submitted[$0.id] == nil }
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

    @discardableResult
    mutating func beginSubmit(_ approval: ManagementApproval, now: Date) -> Bool {
        guard pending(at: now).contains(where: { $0.sameReview(as: approval) }) else { return false }
        submitted[approval.id] = approval
        return true
    }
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
                        observedAuthorities: Set<ChannelAuthority>?, hubs: [Hub], now: Date = Date()) {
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
