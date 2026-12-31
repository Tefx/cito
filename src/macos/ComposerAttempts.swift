import Foundation

/// Send intent outlives a receipt timeout, but it never acquires a new publish
/// window. A new publish intent requires a payload change or definite non-commit.
struct ComposerAttempts {
    static let protectionWindow: TimeInterval = 1_800
    private static let receiptLimit = 32
    private static let requestsPerIntent = 64
    private static let lookupInterval: TimeInterval = 30

    // Ownership survives a return to the same account; an in-flight send's
    // ControlFence does not. Never use this key as publication authority.
    struct Owner: Hashable {
        let hub: String
        let endpoint: String
        let authMode: String
        let account: OpaqueString?
        let usesPrincipal: Bool

        init?(_ fence: ControlFence) {
            let account = fence.principal ?? fence.legacyUser
            guard account?.isEmpty == false || (fence.authMode == "none" && account == nil) else { return nil }
            hub = fence.hub
            endpoint = fence.endpoint
            authMode = fence.authMode
            self.account = account.map(OpaqueString.init(wrappedValue:))
            usesPrincipal = fence.principal != nil
        }
    }

    struct Pin: Equatable {
        let editor: UUID
        let authority: ControlFence
        @OpaqueString var target: String
        let origin: Origin
        var recipient: Recipient? = nil

        struct Recipient: Equatable {
            @OptionalOpaqueString var principalID: String?
            let isSelfPrincipal: Bool?

            init(principalID: String? = nil, isSelfPrincipal: Bool?) {
                self.principalID = principalID
                self.isSelfPrincipal = isSelfPrincipal
            }

            func isDifferent(from sender: String?) -> Bool {
                guard let sender, !sender.isEmpty else { return false }
                // Prefer the Hub's comparison, which also handles legacy principal spellings.
                if let isSelfPrincipal { return !isSelfPrincipal }
                guard let principalID, !principalID.isEmpty else { return false }
                return !principalID.utf8.elementsEqual(sender.utf8)
            }
        }

        enum Origin: Equatable {
            case directory
            case reply(ActivityIdentity, rowGeneration: OpaqueString?)
            case followUp(ActivityRowID)

            var mode: DirectoryMode {
                switch self {
                case .directory: .directory
                case .reply, .followUp: .activity
                }
            }

            func belongs(to row: ActivityRowID) -> Bool {
                switch self {
                case .directory: false
                case .reply(let signal, _): signal == row.signal && !row.outbound
                case .followUp(let source): source == row
                }
            }
        }
    }

    struct Draft {
        private(set) var pin: Pin
        private(set) var text = ""
        fileprivate var intent = Intent()
        var protectionDeadline: Date? { intent.protectionDeadline }

        init(pin: Pin) { self.pin = pin }

        mutating func restore(for authority: ControlFence) {
            // Keep the original UUID and authority for receipt ownership while
            // the same send can still reconcile. A new epoch can only authorize
            // a fresh payload; the old protection deadline must survive.
            guard !pin.authority.sharesDraftAuthority(with: authority) else { return }
            pin = .init(editor: UUID(), authority: authority, target: pin.target, origin: pin.origin, recipient: pin.recipient)
        }

        fileprivate mutating func edit(_ text: String, restoring recovered: Intent?) {
            if !self.text.trimmedWhitespace.utf8.elementsEqual(text.trimmedWhitespace.utf8) {
                intent = recovered ?? Intent()
            }
            self.text = text
        }
    }

    fileprivate struct Intent {
        enum Publication { case fresh, unresolved(since: Date), accepted }
        let key = UUID().uuidString
        var publication = Publication.fresh
        var protectionDeadline: Date? {
            if case .unresolved(let since) = publication { return since.addingTimeInterval(ComposerAttempts.protectionWindow) }
            return nil
        }
    }

    private struct Reservation {
        let intent: Intent
        let pin: Pin
        let payload: String
        let firstRequest: String
        var requests: [String: ControlFence]
        var latest: String
        var nextLookup: Date
    }
    private struct Pending {
        let request: String
        let deadline: Date
    }
    private var unresolved: [String: Reservation] = [:]
    private var active: Pending?
    // A lookup must never tie up a newer, explicitly authored send.
    private var background: Pending?
    var pending: String? { active?.request }
    var nextDeadline: Date? { [active?.deadline, background?.deadline].compactMap { $0 }.min() }
    private(set) var awaitingAuthority = Set<String>()

    enum AdmissionError: Error, Equatable {
        case pending, draftUnavailable, emptyMessage, alreadyAccepted, protectionExpired, lookupUnavailable, tooManyAttempts
    }
    enum Outcome: Equatable { case accepted, rejected, unknown, authorityChanged }
    struct Publication {
        let requestID: String
        let authority: ControlFence
        let mode: DirectoryMode
        var reference: ComposerReference
    }
    struct Settlement {
        let outcome: Outcome
        let ownsDraft: Bool
        let publication: Publication?
        let receipt: ReceiptEnvelope?
        let firstRequest: String
    }

    mutating func edit(_ draft: inout Draft, text: String) {
        let payload = text.trimmedWhitespace
        let recovered = unresolved.values.first {
            $0.pin == draft.pin && $0.payload.utf8.elementsEqual(payload.utf8)
        }?.intent
        draft.edit(text, restoring: recovered)
    }

    /// `prepare` and register atomically after validating the wire byte/scalar limits.
    mutating func prepare(_ draft: inout Draft, current: ControlFence, supportsLookup: Bool,
                          requestID: String = UUID().uuidString, now: Date) throws -> OutboundRequest.Prepared {
        guard pending == nil else { throw AdmissionError.pending }
        guard draft.pin.authority.sharesDraftAuthority(with: current), !awaitingAuthority.contains(current.hub) else {
            throw AdmissionError.draftUnavailable
        }
        let payload = draft.text.trimmedWhitespace
        guard !payload.isEmpty else { throw AdmissionError.emptyMessage }
        let canLookup = supportsLookup && current.epoch != nil && current.principal != nil
        let reconcile: Bool
        switch draft.intent.publication {
        case .fresh: reconcile = false
        case .accepted: throw AdmissionError.alreadyAccepted
        case .unresolved(let since):
            guard since <= now, draft.intent.protectionDeadline.map({ now < $0 }) == true else { throw AdmissionError.protectionExpired }
            guard canLookup else { throw AdmissionError.lookupUnavailable }
            reconcile = true
        }
        var intent = draft.intent
        if !reconcile { intent.publication = .unresolved(since: now) }
        if let reservation = unresolved[intent.key], background?.request == reservation.latest { throw AdmissionError.pending }
        let prepared = try register(intent: intent, pin: draft.pin, payload: payload, current: current, supportsLookup: canLookup,
                                    reconcile: reconcile, requestID: requestID, now: now)
        active = .init(request: requestID, deadline: now.addingTimeInterval(ReceiptTracker.timeout))
        draft.intent = intent
        return prepared
    }

    /// Use a live authority snapshot only to look up a reserved intent. No
    /// current editor contents, new idempotency key, or publish path can enter.
    mutating func reconcile(current: (String) -> ControlFence?, now: Date) -> (request: OutboundRequest.Prepared, protectedUntil: Date)? {
        guard let lookup = nextLookup(current: current, now: now), lookup.reservation.nextLookup <= now else { return nil }
        let reservation = lookup.reservation
        let id = UUID().uuidString
        guard let prepared = try? register(intent: reservation.intent, pin: reservation.pin, payload: reservation.payload,
                                           current: lookup.authority, supportsLookup: true, reconcile: true, requestID: id, now: now) else { return nil }
        background = .init(request: id, deadline: now.addingTimeInterval(ReceiptTracker.timeout))
        return (prepared, lookup.protectedUntil)
    }

    func nextReconciliation(current: (String) -> ControlFence?, now: Date) -> Date? {
        nextLookup(current: current, now: now)?.reservation.nextLookup
    }

    private func nextLookup(current: (String) -> ControlFence?, now: Date)
        -> (reservation: Reservation, authority: ControlFence, protectedUntil: Date)? {
        guard background == nil else { return nil }
        for reservation in unresolved.values.sorted(by: { ($0.nextLookup, $0.intent.key) < ($1.nextLookup, $1.intent.key) }) {
            guard reservation.latest != pending, let deadline = reservation.intent.protectionDeadline,
                  deadline - Self.protectionWindow <= now, max(now, reservation.nextLookup) < deadline,
                  reservation.requests.count < Self.requestsPerIntent,
                  let authority = current(reservation.pin.authority.hub), authority.epoch != nil, authority.principal != nil,
                  authority.sharesDraftAuthority(with: reservation.pin.authority), !awaitingAuthority.contains(authority.hub) else { continue }
            return (reservation, authority, deadline)
        }
        return nil
    }

    private mutating func register(intent: Intent, pin: Pin, payload: String, current: ControlFence, supportsLookup: Bool,
                                   reconcile: Bool, requestID: String, now: Date) throws -> OutboundRequest.Prepared {
        let key = intent.key
        let live = unresolved.filter { keyInRegistry, reservation in
            keyInRegistry == key || reservation.latest == active?.request || reservation.latest == background?.request ||
                reservation.intent.protectionDeadline.map { now < $0 } == true
        }
        guard !requestID.isEmpty, !live.values.contains(where: { $0.requests[requestID] != nil }),
              (live[key] != nil || live.count < Self.receiptLimit),
              (live[key]?.requests.count ?? 0) < Self.requestsPerIntent else { throw AdmissionError.tooManyAttempts }

        var fields: [String: Any] = ["hub": current.hub, "to": pin.target, "message": payload,
                                     "idempotency_key": key, "request_id": requestID]
        if supportsLookup, let epoch = current.epoch, let principal = current.principal {
            fields["expected_authority"] = ["epoch": epoch, "endpoint": current.endpoint,
                                            "auth_mode": current.authMode, "principal_id": principal] as [String: Any]
        }
        if reconcile { fields["reconcile_only"] = true }
        switch pin.origin {
        case .reply(let reply, _):
            fields["in_reply_to"] = reply.hub.isEmpty ? reply.signalID : "\(reply.hub):\(reply.signalID)"
            fields["parent_seq"] = reply.seq
        case .directory, .followUp: break
        }
        let prepared = try OutboundRequest(.sendSignal, fields: fields).prepare()
        var reservation = live[key] ?? Reservation(intent: intent, pin: pin, payload: payload, firstRequest: requestID,
                                                     requests: [:], latest: requestID, nextLookup: now)
        reservation.requests[requestID] = current
        reservation.latest = requestID
        // First unknown can be checked on the next snapshot. Subsequent checks
        // are rate-limited, including immediate failures during an outage.
        if reconcile { reservation.nextLookup = now.addingTimeInterval(Self.lookupInterval) }
        unresolved = live
        unresolved[key] = reservation
        return prepared
    }

    mutating func expire(draft: Draft?, now: Date) -> Settlement? {
        guard let expired = [active, background].compactMap({ $0 }).first(where: { now >= $0.deadline }) else { return nil }
        return loseTransport(for: expired.request, draft: draft)
    }

    mutating func loseTransport(for request: String, draft: Draft?) -> Settlement? {
        guard retire(request), let submission = unresolved.values.first(where: { $0.latest == request }) else { return nil }
        return .init(outcome: .unknown, ownsDraft: owns(draft, submission), publication: nil, receipt: nil, firstRequest: submission.firstRequest)
    }

    private mutating func retire(_ request: String) -> Bool {
        if active?.request == request { active = nil; return true }
        if background?.request == request { background = nil; return true }
        return false
    }

    func hub(for request: String) -> String? {
        unresolved.values.lazy.compactMap { $0.requests[request]?.hub }.first
    }

    mutating func receive(_ receipt: ReceiptEnvelope, current: ControlFence?, draft: inout Draft?) -> Settlement? {
        guard let request = receipt.request_id, receipt.operation == nil || receipt.operation == OutboundOp.sendSignal.rawValue,
              receipt.failed || receipt.op == "composer_result",
              let submission = unresolved.values.first(where: { $0.requests[request] != nil }),
              let authority = submission.requests[request] else { return nil }
        guard receipt.target?.hub == nil || receipt.target?.hub == authority.hub,
              receipt.target?.to.map({ $0.utf8.elementsEqual(submission.pin.target.utf8) }) != false else { return nil }
        let reference = receipt.composerReference.flatMap { value in
            value.scopedID.hasPrefix("\(authority.hub):") || value.scopedID.hasPrefix("signal/\(authority.hub):") ? value : nil
        }
        let stamp = receipt.authority_changed == true ? receipt.origin_authority : receipt.receipt_authority
        guard stamp.map({ authority.matches($0) }) != false else { return nil }
        let sameAuthority = current.map { authority.sharesDraftAuthority(with: $0) } == true &&
            receipt.authority_changed != true && (receipt.hub == nil || receipt.hub == authority.hub)
        // `failed` includes ok=false. Only the publish's explicit composer
        // result can prove non-commit; a generic error or a lookup cannot.
        let definiteRejection = request == submission.firstRequest && receipt.op == "composer_result" &&
            receipt.ok == false && receipt.committed == false && receipt.outcome_unknown == false
        // An older receipt needs same-authority proof about the publication
        // itself to settle a newer lookup.
        if submission.latest != request && !(sameAuthority && definiteRejection) {
            guard sameAuthority, receipt.committed == true, !receipt.failed, receipt.outcome_unknown != true,
                  reference != nil else { return nil }
        }
        _ = retire(submission.latest)
        let ownsDraft = owns(draft, submission)
        func result(_ outcome: Outcome, _ reference: ComposerReference? = nil) -> Settlement {
            let publication = reference.map {
                Publication(requestID: request, authority: authority, mode: submission.pin.origin.mode, reference: $0)
            }
            return .init(outcome: outcome, ownsDraft: ownsDraft, publication: publication, receipt: receipt, firstRequest: submission.firstRequest)
        }
        guard sameAuthority else {
            invalidate(hub: authority.hub)
            awaitingAuthority.insert(authority.hub)
            return result(.authorityChanged)
        }
        if definiteRejection {
            unresolved[submission.intent.key] = nil
            if ownsDraft { draft?.intent = Intent() }
            _ = retire(request)
            return result(.rejected)
        }
        guard receipt.outcome_unknown != true, !receipt.failed, receipt.committed ?? (receipt.ok == true) else {
            return result(.unknown)
        }
        if receipt.signal_id != nil && reference == nil { return result(.unknown) }
        unresolved[submission.intent.key] = nil
        if ownsDraft { draft?.intent.publication = .accepted }
        return result(.accepted, reference)
    }

    mutating func invalidate(hub: String) {
        let retired = unresolved.values.filter { $0.pin.authority.hub == hub }
        for reservation in retired { _ = retire(reservation.latest) }
        unresolved = unresolved.filter { $0.value.pin.authority.hub != hub }
    }

    mutating func didReceiveLiveState() { awaitingAuthority.removeAll() }

    private func owns(_ draft: Draft?, _ submission: Reservation) -> Bool {
        draft?.pin == submission.pin && draft?.intent.key == submission.intent.key
    }
}
