import Foundation

/// Send intent outlives a receipt timeout, but it never acquires a new publish
/// window. A new publish intent requires a payload change or definite non-commit.
struct ComposerAttempts {
    static let protectionWindow: TimeInterval = 1_800
    private static let receiptLimit = 32
    private static let requestsPerIntent = 64

    struct Pin: Equatable {
        let editor: UUID
        let authority: ControlFence
        @OpaqueString var target: String
        let origin: Origin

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
        let pin: Pin
        private(set) var text = ""
        fileprivate var intent = Intent()
        var protectionDeadline: Date? { intent.protectionDeadline }

        init(pin: Pin) { self.pin = pin }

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
        var requests: [String: ControlFence]
        var latest: String
    }
    private struct Pending {
        let request: String
        let deadline: Date
    }
    private var unresolved: [String: Reservation] = [:]
    private var active: Pending?
    var pending: String? { active?.request }
    var nextDeadline: Date? { active?.deadline }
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
        let key = draft.intent.key
        let live = unresolved.filter { $0.key == key || $0.value.intent.protectionDeadline.map { now < $0 } == true }
        guard !requestID.isEmpty, !live.values.contains(where: { $0.requests[requestID] != nil }),
              (live[key] != nil || live.count < Self.receiptLimit),
              (live[key]?.requests.count ?? 0) < Self.requestsPerIntent else { throw AdmissionError.tooManyAttempts }

        var fields: [String: Any] = ["hub": current.hub, "to": draft.pin.target, "message": payload,
                                     "idempotency_key": key, "request_id": requestID]
        if canLookup, let epoch = current.epoch, let principal = current.principal {
            fields["expected_authority"] = ["epoch": epoch, "endpoint": current.endpoint,
                                            "auth_mode": current.authMode, "principal_id": principal] as [String: Any]
            if reconcile { fields["reconcile_only"] = true }
        }
        switch draft.pin.origin {
        case .reply(let reply, _):
            fields["in_reply_to"] = reply.hub.isEmpty ? reply.signalID : "\(reply.hub):\(reply.signalID)"
            fields["parent_seq"] = reply.seq
        case .directory, .followUp: break
        }
        let prepared = try OutboundRequest(.sendSignal, fields: fields).prepare()
        if !reconcile { draft.intent.publication = .unresolved(since: now) }
        var reservation = live[key] ?? Reservation(intent: draft.intent, pin: draft.pin, payload: payload,
                                                    requests: [:], latest: requestID)
        reservation.requests[requestID] = current
        reservation.latest = requestID
        unresolved = live
        unresolved[key] = reservation
        active = .init(request: requestID, deadline: now.addingTimeInterval(ReceiptTracker.timeout))
        return prepared
    }

    mutating func expire(draft: Draft?, now: Date) -> Settlement? {
        guard let active, now >= active.deadline else { return nil }
        return loseTransport(for: active.request, draft: draft)
    }

    mutating func loseTransport(for request: String, draft: Draft?) -> Settlement? {
        guard pending == request, let submission = unresolved.values.first(where: { $0.latest == request }) else { return nil }
        active = nil
        return .init(outcome: .unknown, ownsDraft: owns(draft, submission), publication: nil, receipt: nil)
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
        // A verified older publication can settle a newer lookup, but cannot
        // revoke it or mistake an old failure for a definitive rejection.
        if submission.latest != request {
            guard sameAuthority, receipt.committed == true, !receipt.failed, receipt.outcome_unknown != true,
                  reference != nil else { return nil }
        }
        if pending == submission.latest { active = nil }
        let ownsDraft = owns(draft, submission)
        func result(_ outcome: Outcome, _ reference: ComposerReference? = nil) -> Settlement {
            let publication = reference.map {
                Publication(requestID: request, authority: authority, mode: submission.pin.origin.mode, reference: $0)
            }
            return .init(outcome: outcome, ownsDraft: ownsDraft, publication: publication, receipt: receipt)
        }
        guard sameAuthority else {
            invalidate(hub: authority.hub)
            awaitingAuthority.insert(authority.hub)
            return result(.authorityChanged)
        }
        guard receipt.outcome_unknown != true, !receipt.failed, receipt.committed ?? (receipt.ok == true) else {
            if submission.requests.count == 1, receipt.op == "composer_result",
               receipt.ok == false, receipt.committed == false, receipt.outcome_unknown == false {
                unresolved[submission.intent.key] = nil
                if ownsDraft { draft?.intent = Intent() }
                return result(.rejected)
            }
            return result(.unknown)
        }
        if receipt.signal_id != nil && reference == nil { return result(.unknown) }
        unresolved[submission.intent.key] = nil
        if ownsDraft { draft?.intent.publication = .accepted }
        return result(.accepted, reference)
    }

    mutating func invalidate(hub: String) {
        if unresolved.values.contains(where: { $0.pin.authority.hub == hub && $0.latest == pending }) {
            active = nil
        }
        unresolved = unresolved.filter { $0.value.pin.authority.hub != hub }
    }

    mutating func didReceiveLiveState() { awaitingAuthority.removeAll() }

    private func owns(_ draft: Draft?, _ submission: Reservation) -> Bool {
        draft?.pin == submission.pin && draft?.intent.key == submission.intent.key
    }
}
