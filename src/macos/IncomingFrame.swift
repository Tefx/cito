import Foundation

struct ActivityPage: Decodable, Equatable {
    let activity: [ActivityItem]?
    let activity_total: Int?, activity_has_any: Bool?, activity_unread_count: Int?
    let activity_hub: String?, activity_filter: String?, activity_query: String?, activity_snapshot: String?
    let unread_count: Int?
    @OptionalProjection var activity_offset: UInt64?
    @OptionalProjection var activity_next_offset: UInt64?
    @OptionalProjection var activity_bulk: ProtectedActivityBulk?
    @OptionalProjection var activity_supports_sent: Bool?
}

struct StateFrame: Decodable {
    struct Snapshot: Decodable {
        let hubs: [Hub], listeners: [Listener]
        let status: String?
        let available: [Candidate]?, discovery: [DiscoveryState]?, fleet: [FleetEntry]?
        let harnesses: [HarnessMeta]?, directory_online_count: Int?
        @OptionalProjection var devices: [DeviceInventoryRow]?
        @OptionalProjection var directory_revision: DirectoryRevision?
        @OptionalProjection var composer_reconcile_only: Bool?
        @OptionalProjection var has_sent_signal: Bool?
        @OptionalProjection var approvals_observed_authorities: Set<ChannelAuthority>?
        @OptionalProjection var pending_approvals: [ManagementApproval]?
        @OptionalProjection var recent_approvals: [ManagementApproval]?
    }

    // Both full and receipt-only state may carry these independent readbacks.
    let snapshot: Snapshot?
    let settings: SettingsPayload?, update: UpdateState?, host_name: HostNameSettings?
    let config: HubInviteConfig?
    let activity: ActivityPage
    let global_shortcut: GlobalHotKey.Preference?

    private enum Key: String, CodingKey { case hubs, listeners, settings, update, host_name, config, global_shortcut }
    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: Key.self)
        snapshot = fields.contains(.hubs) && fields.contains(.listeners) &&
            (try? fields.decodeNil(forKey: .hubs)) == false && (try? fields.decodeNil(forKey: .listeners)) == false
            ? try Snapshot(from: decoder) : nil
        settings = try fields.decodeIfPresent(SettingsPayload.self, forKey: .settings)
        update = try fields.decodeIfPresent(UpdateState.self, forKey: .update)
        host_name = try fields.decodeIfPresent(HostNameSettings.self, forKey: .host_name)
        config = try fields.decodeIfPresent(HubInviteConfig.self, forKey: .config)
        global_shortcut = try fields.decode(OptionalProjection<GlobalHotKey.Preference>.self, forKey: .global_shortcut).wrappedValue
        activity = try ActivityPage(from: decoder)
    }
}

struct SettingsFrame: Decodable {
    let settings: SettingsPayload?
    let config: HubInviteConfig?
    let update: UpdateState?
    let coalesced: Bool?
    let harness: String?, post_setup_hint: String?
    @OptionalProjection var global_shortcut: GlobalHotKey.Preference?
}

struct DirectoryFrame: Decodable {
    struct Page: Decodable, Equatable {
        enum LocalDiscoveryReason: String, Decodable {
            case notApplicable = "not_applicable", noEligibleHub = "no_eligible_hub", discoveryUnavailable = "discovery_unavailable"
            case checkingSetup = "checking_setup", notConfigured = "not_configured", scanning
            case discoveryFailed = "discovery_failed", noMatches = "no_matches"
        }
        let peers: [RemotePeer]
        let local_candidates: [DirectoryCandidate]?, local_candidate_total: Int?
        @OptionalProjection var local_discovery_reason: LocalDiscoveryReason?
        let matched_count: Int?, online_count: Int?, shown_count: Int?
        let warnings: [String]?, warning_kinds: [String: String]?
        let effective_scope: DirectoryCoverage.Scope?, query_outcome: DirectoryCoverage.Outcome?
        let hub_outcomes: [DirectoryCoverage.HubOutcome]?
        @OptionalProjection var directory_membership: DirectoryCoverage.Membership?
        @OptionalProjection var directory_revision: DirectoryRevision?
    }

    // The same op carries Activity pages, often with an empty Directory list.
    struct Selector: Decodable {
        let query: String?, scope: String?, harness: String?, harness_mode: String?
    }
    let selector: Selector
    let directory: Page?
    let activity: ActivityPage

    private enum Key: String, CodingKey { case peers }
    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: Key.self)
        directory = fields.contains(.peers) && (try? fields.decodeNil(forKey: .peers)) == false
            ? try Page(from: decoder) : nil
        selector = try Selector(from: decoder)
        activity = try ActivityPage(from: decoder)
    }
}

extension DirectoryFrame.Page {
    struct Coverage: Equatable {
        let status: DirectoryCoverage.Status
        var details: [String] = []
        var failures: [DirectoryCoverage.HubOutcome] = []

        var notice: String? {
            switch status {
            case .ok: nil
            case .unknown: "The search Hub could not be resolved."
            case .conflict: "The search Hub conflicts with the selected Hub."
            case .missing_slot: "The configured Hub has no active connection slot."
            case .auth_required: "Sign in or check Hub access to search."
            case .unavailable: "Network search is unavailable."
            case .partial: "Network results may be incomplete."
            }
        }
    }

    func coverage(for hub: String) -> Coverage {
        guard let scope = effective_scope else { return .init(status: .unavailable, details: warnings ?? []) }
        return scope.coverage(for: hub, outcome: query_outcome, rows: hub_outcomes, warnings: warnings)
    }
}

extension DirectoryCoverage.Scope {
    func coverage(for hub: String, outcome: DirectoryCoverage.Outcome?, rows: [DirectoryCoverage.HubOutcome]?,
                  warnings: [String]?) -> DirectoryFrame.Page.Coverage {
        let diagnostic = [outcome?.detail].compactMap { $0 }
        if constraint == .unknown { return .init(status: .unknown, details: diagnostic) }
        if constraint == .conflict { return .init(status: .conflict, details: diagnostic) }
        let selected = hubs.filter { hub.isEmpty || $0 == hub }
        guard !selected.isEmpty else { return .init(status: .unavailable, details: diagnostic) }
        let searched = Set(searched_hubs)
        let outcomes = Dictionary((rows ?? []).map { ($0.hub, $0) }, uniquingKeysWith: { _, last in last })
        // Opaque warnings belong to the entire projected scope. When narrowing
        // it, use only the daemon's per-Hub diagnostics, never parse their text.
        let entireScope = selected.count == hubs.count
        var details = entireScope ? diagnostic + (warnings ?? []) : []
        var failures: [DirectoryCoverage.HubOutcome] = []
        for name in selected {
            let row = outcomes[name]
            if row?.status == .ok && searched.contains(name) { continue }
            let status = row?.status == .ok ? .unavailable : row?.status ?? .unavailable
            failures.append(.init(hub: name, status: status, detail: row?.detail))
            let detail = "\(name): \(row?.detail ?? "Search coverage could not be verified.")"
            if !details.contains(detail) { details.append(detail) }
        }
        let status: DirectoryCoverage.Status
        if outcome == nil { status = .unavailable }
        else if entireScope, let outcome, outcome.status != .ok { status = outcome.status }
        else if failures.isEmpty { status = details.isEmpty ? .ok : .partial }
        else { status = failures.count < selected.count ? .partial : failures[0].status }
        return .init(status: status, details: details, failures: failures)
    }
}

struct PairCodeFrame: Decodable {
    let code: String?, instruction: String?, pairing_command: String?, pairing_url: String?
    @OptionalProjection var expires_at_ms: UInt64?
}
struct ChannelTestFrame: Decodable { let detail: String? }

/// Identity of a Test's first frame; the final Settings receipt may carry
/// an independent failure to refresh inventory after a successful delivery.
struct ChannelTestCorrelation: Equatable {
    let request: RequestIdentity
    let hub: String, channel: String

    init?(preview: ReceiptEnvelope) {
        guard preview.op == "channel_test_result", let request = preview.requestIdentity,
              let hub = preview.hub, let channel = preview.channelID, preview.agreesWithChannel(channel),
              preview.scope != .service, preview.authority_changed != true else { return nil }
        self.request = request; self.hub = hub; self.channel = channel
    }

    func inventoryFailure(final: ReceiptEnvelope, settings: SettingsPayload? = nil) -> ChannelInventoryFailure? {
        guard final.op == "settings", final.operation == OutboundOp.channelTest.rawValue,
              final.requestIdentity == request, final.hub == hub, final.channelID == channel,
              final.agreesWithChannel(channel), final.scope != .service, final.authority_changed != true else { return nil }
        let inventory = settings.flatMap { payload in
            payload.settings_hub == hub && payload.channel_inventory_status == .error ? payload.inventoryFailure : nil
        }
        let witnesses = [final.channelInventoryFailure, inventory].compactMap { $0 }
        guard witnesses.allSatisfy({ $0.testRequestID == request }) else { return nil }
        return witnesses.first
    }
}
struct ActivityMessageBody: Decodable {
    let message: String
    @OptionalProjection var seq: Int64?

    func identity(in receipt: ReceiptEnvelope) -> ActivityIdentity? {
        guard let hub = receipt.hub, let signal = receipt.signal_id else { return nil }
        return .init(hub: hub, signalID: signal, seq: seq)
    }
}

struct ErrorFrame: Decodable {
    let config: HubInviteConfig?
    @OptionalProjection var update: UpdateState?
    let warnings: [String]?, warning_kinds: [String: String]?
    let effective_scope: DirectoryCoverage.Scope?, query_outcome: DirectoryCoverage.Outcome?
    let hub_outcomes: [DirectoryCoverage.HubOutcome]?
    @OptionalProjection var directory_membership: DirectoryCoverage.Membership?
}

enum IncomingFrame: Decodable {
    enum Op: String, CaseIterable, Decodable {
        case state, directory, settings, hubInvite = "hub_invite", pairCode = "pair_code"
        case channelTestResult = "channel_test_result", composerResult = "composer_result"
        case exportHubInvite = "export_hub_invite"
        case activityMessage = "activity_message", activityMessageBody = "activity_message_body"
        case reopenUI = "reopen_ui", error
    }

    case state(StateFrame), directory(DirectoryFrame), settings(SettingsFrame)
    case hubInvite(HubInviteConfig), exportHubInvite(HubInviteExport), pairCode(PairCodeFrame), channelTestResult(ChannelTestFrame), composerResult
    case activityMessage(String), activityMessageBody(ActivityMessageBody), reopenUI(String), error(ErrorFrame)

    init(from decoder: Decoder) throws {
        self = try Envelope(from: decoder).projection.get()
    }

    /// A malformed projection must not destroy the independently decoded receipt.
    struct Envelope: Decodable {
        let receipt: ReceiptEnvelope
        fileprivate let projection: Result<IncomingFrame, Error>
        var frame: IncomingFrame? { try? projection.get() }

        init(from decoder: Decoder) throws {
            receipt = try ReceiptEnvelope(from: decoder)
            let fields = try decoder.container(keyedBy: Key.self)
            projection = Result {
                let op = try fields.decode(Op.self, forKey: .op)
                return try IncomingFrame(op: op, fields: fields, decoder: decoder)
            }
        }
    }

    private enum Key: String, CodingKey { case op, config, message, reopen_id }
    private init(op: Op, fields: KeyedDecodingContainer<Key>, decoder: Decoder) throws {
        switch op {
        case .state: self = .state(try StateFrame(from: decoder))
        case .directory: self = .directory(try DirectoryFrame(from: decoder))
        case .settings: self = .settings(try SettingsFrame(from: decoder))
        case .hubInvite: self = .hubInvite(try fields.decode(HubInviteConfig.self, forKey: .config))
        case .exportHubInvite: self = .exportHubInvite(try HubInviteExport(from: decoder))
        case .pairCode: self = .pairCode(try PairCodeFrame(from: decoder))
        case .channelTestResult: self = .channelTestResult(try ChannelTestFrame(from: decoder))
        case .composerResult: self = .composerResult
        case .activityMessage: self = .activityMessage(try fields.decode(String.self, forKey: .message))
        case .activityMessageBody: self = .activityMessageBody(try ActivityMessageBody(from: decoder))
        case .reopenUI: self = .reopenUI(try fields.decode(String.self, forKey: .reopen_id))
        case .error: self = .error(try ErrorFrame(from: decoder))
        }
    }
}
