import Foundation

// Additive projection fields must not invalidate the enclosing frame when
// talking to an older peer or when an optional field has the wrong shape.
@propertyWrapper
struct OptionalProjection<Value: Decodable & Equatable>: Decodable, Equatable {
    var wrappedValue: Value? = nil

    init() {}
    init(from decoder: Decoder) throws {
        wrappedValue = try? decoder.singleValueContainer().decode(Value.self)
    }
}

extension KeyedDecodingContainer {
    func decode<T>(_ type: OptionalProjection<T>.Type, forKey key: Key) throws -> OptionalProjection<T> {
        try decodeIfPresent(type, forKey: key) ?? .init()
    }
}

enum DirectoryMode: String { case directory, activity }
enum DirectoryScopeFilter: String { case all, mine }
enum ActivityFilter: String, CaseIterable {
    case me, unread, sent, all
    var title: String {
        switch self { case .me: "For Me"; case .unread: "Unread"; case .sent: "Sent"; case .all: "All" }
    }

    var emptyState: (title: String, guidance: String) {
        switch self {
        case .me: ("Inbox is empty", "Messages appear here as they arrive. To send one, choose a person or session in Directory and select Message.")
        case .unread: ("All caught up", "No unread messages.")
        case .sent: ("No sent messages", "Messages you send from this Mac appear here. Sent history is kept locally on this Mac.")
        case .all: ("No activity", "Local incoming and outgoing messages on this Mac appear here.")
        }
    }
}
enum HubFormAuthMode: String { case auto, none, token, oidc }

struct HarnessMeta: Decodable, Equatable {
    let id: String
    let display_name: String
    let sf_symbol: String
    let icon_path: String?
    let tint: String
    let tier: String
    let order: Int
    let kind: String?
    let pid_bound: Bool?
    let idle_timeout_ms: UInt64?
    var reload_command: String? = nil
    var surfaces: String? = nil
}
/// A route's placement, not its Node identity or its harness. Hub routes do not
/// have a physical device ID, even if a projection includes a host ID for them.
enum NodePlacement: Hashable {
    case device(OpaqueString), hubHosted

    init?(hostID: String?, location: String? = nil) {
        if location == "hub" || hostID == "hub" { self = .hubHosted }
        else if let hostID, !hostID.isEmpty { self = .device(.init(wrappedValue: hostID)) }
        else { return nil }
    }

    var deviceID: OpaqueString? {
        if case .device(let id) = self { return id }
        return nil
    }

    static let cloudGroupTitle = "Cloud / Remote MCP"
    static let remoteMCPTitle = "Remote MCP"
}

struct NodeControlReview: Codable, Equatable {
    @OpaqueString var stamp: String
    @OptionalOpaqueString var host_id: String?

    private enum CodingKeys: String, CodingKey { case stamp, host_id }
    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        _stamp = try fields.decode(OpaqueString.self, forKey: .stamp)
        // Null denotes a Node rename. A missing coordinate is not that review.
        _host_id = .init(wrappedValue: try fields.decode(String?.self, forKey: .host_id))
    }

    var renameReview: Self? { host_id == nil && !stamp.isEmpty ? self : nil }

    var wireValue: [String: Any] {
        ["stamp": stamp, "host_id": host_id as Any? ?? NSNull()]
    }
}

struct ChannelAttachment: Codable, Equatable {
    let location: String, display_name: String, availability: String
    let is_local: Bool
    var channel_id: String? = nil
    var host_id: String? = nil
    enum ListenMode: String { case auto, manual }
    var listen_mode: String? = nil
    var listenMode: ListenMode? { listen_mode.flatMap(ListenMode.init(rawValue:)) }
    var control_review: NodeControlReview? = nil
    var placement: NodePlacement? { .init(hostID: host_id, location: location) }
    var attachmentReview: NodeControlReview? {
        guard let control_review, let reviewedHost = control_review.host_id,
              placement?.deviceID == OpaqueString(wrappedValue: reviewedHost), !control_review.stamp.isEmpty else { return nil }
        return control_review
    }
}

struct DiscoveryState: Decodable, Equatable {
    let harness: String, status: String
    let error: String?
}
enum HubReadiness: Equatable {
    case connected, connecting, disabled, offline(String?)
    case oidcSignIn, oidcRoleDenied, tokenMissing, tokenRejected, anonymousRejected

    enum Recovery {
        case signIn, switchAccount, editHub, hubSettings

        var title: String {
            switch self {
            case .signIn: return "Sign In…"
            case .switchAccount: return "Switch Account"
            case .editHub: return "Edit Hub…"
            case .hubSettings: return "Hub Settings…"
            }
        }

        var hubAction: String? {
            switch self {
            case .signIn: return "login"
            case .switchAccount: return "switch_account"
            case .editHub, .hubSettings: return nil
            }
        }
    }

    var recovery: Recovery? {
        switch self {
        case .connected, .connecting: return nil
        case .oidcSignIn: return .signIn
        case .oidcRoleDenied: return .switchAccount
        case .tokenMissing, .tokenRejected, .anonymousRejected: return .editHub
        case .offline, .disabled: return .hubSettings
        }
    }

    var requiresAuthentication: Bool {
        switch self {
        case .oidcSignIn, .oidcRoleDenied, .tokenMissing, .tokenRejected, .anonymousRejected: return true
        case .connected, .connecting, .disabled, .offline: return false
        }
    }

    var label: String {
        switch self {
        case .connected: return "Connected"
        case .connecting: return "Connecting…"
        case .disabled: return "Disabled"
        case .offline: return "Offline"
        case .oidcSignIn: return "Sign-in required"
        case .oidcRoleDenied: return "Account lacks required role"
        case .tokenMissing, .tokenRejected: return "Access token required"
        case .anonymousRejected: return "Authentication required"
        }
    }

    var availabilityLabel: String {
        switch self {
        case .offline: return "Hub unavailable"
        case .disabled: return "Hub disabled"
        default: return label
        }
    }

    var detail: String {
        switch self {
        case .tokenMissing, .tokenRejected: return "Check or replace the shared access token in Edit."
        case .anonymousRejected: return "This Hub requires authentication — check Access in Edit."
        default: return label
        }
    }

    var labelAndDetail: String {
        let guidance = detail
        return guidance == label ? label : "\(label) — \(guidance)"
    }

    init(status: String, authMode: String = "oidc", authReason: String? = nil, diagnostic: String? = nil) {
        switch status {
        case "disabled": self = .disabled
        case "connected": self = .connected
        case "connecting": self = .connecting
        case "auth_required":
            switch authReason {
            case "oidc_sign_in": self = .oidcSignIn
            case "oidc_role_denied": self = .oidcRoleDenied
            case "token_missing": self = .tokenMissing
            case "token_rejected": self = .tokenRejected
            case "anonymous_rejected": self = .anonymousRejected
            default:
                // Older rows had no structured reason. Fall back to their configured access mode.
                switch authMode {
                case "oidc": self = .oidcSignIn
                case "token": self = .tokenRejected
                default: self = .anonymousRejected
                }
            }
        default: self = .offline(diagnostic)
        }
    }
}

struct LocalBinding: Codable, Hashable {
    let listener_id: String
    let generation: UInt64
    let status: String
    let revision: String

    var wireValue: [String: Any] {
        ["listener_id": listener_id, "generation": generation, "status": status, "revision": revision]
    }
}

struct ThisMacHuman: Decodable, Equatable {
    enum State: String, Decodable { case attached, detached, unknown }
    let state: State
    let binding: LocalBinding?
    let can_attach: Bool
    let can_detach: Bool
    let cleanup_pending: Bool?
}

struct Hub: Decodable, Equatable {
    struct Capabilities: Decodable, Equatable {
        let auth_reason: String?
    }

    let name: String, status: String, auth_mode: String
    let user: String?, error: String?
    private var wireEnabled: Bool? = nil
    private var wireDefault: Bool? = nil
    private var wireURL: String? = nil
    var enabled: Bool { wireEnabled != false }
    var is_default: Bool {
        get { wireDefault == true }
        set { wireDefault = newValue }
    }
    var hasDefaultMarker: Bool { wireDefault != nil }
    var url: String { wireURL ?? "" }
    @OptionalProjection var saved_url: String?
    @OptionalProjection var profile_generation: String?
    private(set) var endpoint: String? = nil
    var has_saved_token: Bool? = nil
    // Older or synthetic projections without an endpoint can match only by spelling.
    var resolvedEndpoint: String { endpoint ?? url }
    var auto_listen: Bool? = nil
    var human_paused: Bool? = nil
    var human_ack_on_delivery: Bool? = nil
    var human_listener_id: String? = nil
    var human_can_set_scope: Bool? = nil
    var human_control_revision: Int? = nil
    var human_availability: String? = nil
    var available_count: Int? = nil
    var needs_reload_count: Int? = nil
    private(set) var fleet_active_count: Int? = nil
    private(set) var fleet_offline_count: Int? = nil
    var human_scope: String? = nil
    @OptionalProjection var default_session_scope: SessionVisibility?
    @OptionalProjection var supports_scoped_reply_grant: Bool?
    @OptionalProjection var auth_reason: String?
    var canSetInboxVisibility: Bool {
        enabled && readiness == .connected && auth_mode == "oidc" && human_can_set_scope == true
    }
    var defaultSessionScope: SessionVisibility? { auth_mode == "oidc" ? default_session_scope ?? .onlyMe : nil }
    var human_state_status: String? = nil
    var attachments: [ChannelAttachment]? = nil
    var is_builtin: Bool? = nil
    var supports_workspace_scope: Bool? = nil
    var supportsSessionVisibility: Bool { auth_mode == "oidc" && supports_workspace_scope == true }
    @OptionalProjection var can_manage_trust: Bool?
    @OptionalProjection var supports_remote_management: Bool?
    @OptionalProjection var management_policy: ManagementPolicy?
    @OptionalProjection var trusted_manager: Bool?
    @OptionalProjection var active_grant_count: UInt64?

    var activeManagers: String? {
        active_grant_count.map(String.init) ?? trusted_manager.map { $0 ? "Present" : "None" }
    }
    var can_login: Bool? = nil
    var issuer: String? = nil
    var client_id: String? = nil
    var redirect_port: Int? = nil
    @OptionalProjection var principal_id: String?
    @OptionalProjection var established: Bool?
    @OptionalProjection var sub: String?
    @OptionalProjection var can_configure_hub: Bool?
    var authority_epoch: UInt64? = nil
    @OptionalProjection var action_authority: ChannelAuthority?
    @OptionalProjection var this_mac_human: ThisMacHuman?
    var trust: String? = nil
    private(set) var capabilities: Capabilities? = nil
    let mcp_enabled: Bool?, mcp_url: String?

    var diagnostic: String? {
        error.map { $0.trimmedWhitespace }.flatMap { $0.isEmpty ? nil : $0 }
    }

    var readiness: HubReadiness {
        HubReadiness(status: enabled ? status : "disabled", authMode: auth_mode,
                     authReason: auth_reason ?? capabilities?.auth_reason, diagnostic: diagnostic)
    }

    var authenticationAction: HubReadiness.Recovery? {
        let readiness = readiness
        if let action = readiness.recovery, action.hubAction != nil { return action }
        switch readiness {
        case .connected where auth_mode == "oidc": return .switchAccount
        // Honor the projected sign-in affordance on non-rejected rows, including
        // older rows. It is separate from the connection's Settings recovery.
        case .connected, .connecting, .offline: return can_login == true ? .signIn : nil
        default: return nil
        }
    }

    private enum CodingKeys: String, CodingKey {
        case name, status, auth_mode, has_saved_token, user, error, auto_listen, human_paused, human_ack_on_delivery,
             human_listener_id, human_can_set_scope, human_control_revision, human_availability,
             available_count, needs_reload_count, fleet_active_count, fleet_offline_count,
             human_scope, human_state_status, attachments, is_builtin, default_session_scope, supports_scoped_reply_grant, auth_reason,
             supports_workspace_scope, can_login, issuer, client_id, redirect_port, principal_id, established, sub, can_configure_hub, authority_epoch, action_authority, this_mac_human, trust, endpoint, capabilities, mcp_enabled, mcp_url, saved_url, profile_generation
        case can_manage_trust, supports_remote_management, management_policy, trusted_manager, active_grant_count
        case wireEnabled = "enabled", wireDefault = "is_default", wireURL = "url"
    }
}
struct Listener: Decodable, Equatable {
    let hub: String, listener_id: String, scoped_id: String
    let harness: String, title: String, cwd: String, scope: String
    @OpaqueString var session_id: String
    let about: String?, repo: String?, branch: String?
    let custom_title: Bool?
    let listen_mode: String?
    let display_address: String
    let host_name: String?
    var custom_host_name: String? = nil
    var reported_host_name: String? = nil
    var reported_display_host_name: String? = nil
    var supports_device_rename: Bool? = nil
    let attachments: [ChannelAttachment]?
    @OptionalProjection var rename_review: NodeControlReview?
    var nodeRenameReview: NodeControlReview? { rename_review?.renameReview }
    var is_self_principal: Bool? = nil
    var can_set_scope: Bool? = nil
    var can_pin: Bool? = nil
    var can_rename: Bool? = nil
    var can_stop: Bool? = nil
    var can_message: Bool? = nil
    var can_manage_trust: Bool? = nil
    var device_can_manage: Bool? = nil
    var supports_remote_management: Bool? = nil
    @OptionalProjection var device_control: DeviceControlStatus?
    @OptionalProjection var trusted_manager: Bool?
    var host_id: String? = nil
    var local_binding: LocalBinding? = nil
    var display_title: String? = nil
    var use_app_title: Bool? = nil
    var display_about: String? = nil
}
struct Candidate: Decodable, Equatable {
    let harness: String, title: String, cwd: String
    @OpaqueString var session_id: String
    let branch: String?, endpoint_pid: Int?
    var listening_hubs: [String]?
    let custom_title: Bool?
    let needs_reload: Bool?
    let reload_hint: String?
    var reload_command: String? = nil
}
struct DirectoryCandidate: Decodable, Equatable {
    let harness: String, harness_label: String, title: String, cwd: String
    @OptionalProjection var custom_title: Bool?
    @OpaqueString var session_id: String
    let repo: String, branch: String, hub: String
    let endpoint_pid: UInt64?, ready_to_listen: Bool, needs_reload: Bool
    let hub_ready: Bool?, endpoint_ready: Bool?
    let reload_command: String?

    enum ListenReadiness: String, Decodable {
        case ready, hubUnavailable = "hub_unavailable", needsReload = "needs_reload", endpointUnavailable = "endpoint_unavailable"
    }
    @OptionalProjection var listen_readiness: ListenReadiness?

    var listenReadiness: ListenReadiness {
        if let listen_readiness { return listen_readiness }
        if hub_ready == false { return .hubUnavailable }
        if needs_reload { return .needsReload }
        return ready_to_listen && endpoint_ready != false ? .ready : .endpointUnavailable
    }
    var canListen: Bool { listenReadiness == .ready }

    func blockedRoute(_ readiness: HubReadiness?) -> HubReadiness? {
        if let readiness, readiness.recovery != nil { return readiness }
        guard listenReadiness == .hubUnavailable else { return nil }
        return readiness == .connecting ? .connecting : .offline(nil)
    }
}

extension GlobalHotKey.Preference: Decodable {
    private struct Chord: Decodable {
        let key_code: UInt32, modifiers: UInt32
        let key_label: String?

        private enum CodingKeys: String, CodingKey { case key_code, modifiers, key_label }
        init(from decoder: Decoder) throws {
            let fields = try decoder.container(keyedBy: CodingKeys.self)
            key_code = try fields.decode(UInt32.self, forKey: .key_code)
            modifiers = try fields.decode(UInt32.self, forKey: .modifiers)
            key_label = try fields.contains(.key_label) ? fields.decode(String.self, forKey: .key_label) : nil
        }
    }

    init(from decoder: Decoder) throws {
        let value = try decoder.singleValueContainer()
        if let name = try? value.decode(String.self) {
            switch name {
            case "default": self = .default
            case "disabled": self = .disabled
            default: throw DecodingError.dataCorruptedError(in: value, debugDescription: "Unknown shortcut preference")
            }
        } else {
            let chord = try value.decode(Chord.self)
            self = .custom(try .init(keyCode: chord.key_code, modifiers: chord.modifiers, keyLabel: chord.key_label))
        }
    }

    var wireValue: Any {
        switch self {
        case .default: return "default"
        case .disabled: return "disabled"
        case .custom(let binding):
            var chord: [String: Any] = ["key_code": binding.keyCode, "modifiers": binding.modifiers]
            chord["key_label"] = binding.keyLabel
            return chord
        }
    }
}

/// Carbon registration is process-local; a failed bind never changes the daemon preference.
struct UpdateState: Decodable, Equatable {
    enum Ownership: String, Decodable { case unmanaged, homebrewManaged = "homebrew_managed", standaloneManaged = "standalone_managed" }
    enum Availability: String, Decodable { case unmanaged, unchecked, current, available, homebrewAvailable = "homebrew_available", confirmationRequired = "confirmation_required" }
    enum Progress: String, Decodable { case idle, checking, installing, verifying, staged, failed }
    let install_ownership: Ownership?, current_version: String, latest_version: String?, release_url: String?
    let state: Availability, major_jump: Bool
    let progress: Progress, error: String?
    enum RestartStatus: String, Decodable {
        case awaitingConfirmation = "awaiting_confirmation"
        case confirmed, cancelling, cancelled, recovering, recovered, completed, failed
    }
    let restart_request: String?
    @OptionalProjection var restart_status: RestartStatus?
    @OptionalProjection var unmanagedReason: String?

    private enum CodingKeys: String, CodingKey {
        case install_ownership, current_version, latest_version, release_url, state, major_jump, progress, error, restart_request
        case restart_status
        case unmanagedReason = "unmanaged_reason"
    }
}

// Older Hub rows can lack a public ID. The daemon then projects just the
// Hub prefix; use its canonical listener ID for both selection and delivery.
private func nodeRoute(_ scopedID: String, hub: String?, listener: String) -> String {
    guard let hub, scopedID.utf8.elementsEqual((hub + ":").utf8) else { return scopedID }
    return listener.isEmpty ? "" : scopedID + listener
}

struct RemotePeer: Decodable, Equatable {
    let hub: String?
    let listener_id: String, scoped_id: String
    var routeID: String { nodeRoute(scoped_id, hub: hub, listener: listener_id) }
    let user: String, host_name: String, harness: String
    @OptionalOpaqueString var session_id: String?
    @OptionalProjection var scope_generation: String?
    var scopeGeneration: OpaqueString? { scope_generation.map(OpaqueString.init(wrappedValue:)) }
    @OptionalProjection var rename_review: NodeControlReview?
    let display_address: String
    var copy_address: String? = nil
    var directoryCopyAddress: String { preferredCopyAddress(copy: copy_address, display: display_address) }
    let title: String?, about: String?
    var custom_title: Bool? = nil
    let cwd: String?, repo: String?, branch: String?
    let is_self_principal: Bool?
    @OptionalProjection var principal_id: String?
    var local_binding: LocalBinding? = nil
    @OptionalProjection var listen_mode: String?
    @OptionalProjection var scope: String?
    @OptionalProjection var can_set_scope: Bool?
    @OptionalProjection var can_pin: Bool?
    @OptionalProjection var can_rename: Bool?
    @OptionalProjection var can_stop: Bool?
    @OptionalProjection var can_message: Bool?
    @OptionalProjection var can_manage_trust: Bool?
    @OptionalProjection var device_can_manage: Bool?
    @OptionalProjection var supports_remote_management: Bool?
    @OptionalProjection var device_control: DeviceControlStatus?
    @OptionalProjection var trusted_manager: Bool?
    var host_id: String? = nil
    var attachments: [ChannelAttachment]? = nil
    var nodeRenameReview: NodeControlReview? { rename_review?.renameReview }
    var display_title: String? = nil
    var use_app_title: Bool? = nil
    var display_about: String? = nil

    var placements: [NodePlacement] {
        var placements = (attachments ?? []).compactMap(\.placement)
        if let primary = NodePlacement(hostID: host_id),
           primary == .hubHosted || placements.isEmpty {
            placements.append(primary)
        }
        return placements
    }
}
struct FleetEntry: Codable, Equatable {
    // listener_id identifies the Node; host_id identifies this device on the route.
    let hub: String, listener_id: String, scoped_id: String
    var routeID: String { nodeRoute(scoped_id, hub: hub, listener: listener_id) }
    let host_id: String, host_name: String, harness: String, listen_mode: String
    @OptionalOpaqueString var session_id: String?
    var local_binding: LocalBinding? = nil
    @OptionalOpaqueString var scope_generation: String?
    var rename_review: NodeControlReview? = nil
    var nodeRenameReview: NodeControlReview? { rename_review?.renameReview }
    let user: String?, title: String?, about: String?
    let custom_title: Bool?, cwd: String?, repo: String?, branch: String?, scope: String?
    let display_address: String
    let availability: String
    let is_local: Bool, is_self_principal: Bool
    let can_pin: Bool, can_rename: Bool, can_stop: Bool, can_set_scope: Bool, can_message: Bool
    var can_manage_trust: Bool? = nil
    var device_can_manage: Bool? = nil
    var supports_remote_management: Bool? = nil
    var node_availability: String? = nil
    var custom_host_name: String? = nil
    var reported_host_name: String? = nil
    var reported_display_host_name: String? = nil
    var supports_device_rename: Bool? = nil
    var device_control: DeviceControlStatus? = nil
    var trusted_manager: Bool? = nil
    let attachments: [ChannelAttachment]
    private(set) var last_referenced_at_ms: UInt64?, mru_rank: Int?
    let display_title: String?, use_app_title: Bool?, display_about: String?

    var placement: NodePlacement? {
        // A fleet row describes a single route, not all the Node's attachments.
        let primary = NodePlacement(hostID: host_id)
        if primary == .hubHosted || attachments.contains(where: {
            $0.placement == .hubHosted && (attachments.count == 1 || $0.host_id?.utf8.elementsEqual(host_id.utf8) == true)
        }) { return .hubHosted }
        return primary
    }

    var withoutRecency: Self {
        var row = self
        row.last_referenced_at_ms = nil
        row.mru_rank = nil
        return row
    }
}
// Swift String equality folds canonically equivalent spellings. The Hub and
// SQLite distinguish those bytes, including in synthesized projection equality.
@propertyWrapper
struct OpaqueString: Codable, Hashable {
    let wrappedValue: String

    init(wrappedValue: String) { self.wrappedValue = wrappedValue }
    init(from decoder: Decoder) throws { wrappedValue = try decoder.singleValueContainer().decode(String.self) }

    static func == (lhs: Self, rhs: Self) -> Bool { lhs.wrappedValue.utf8.elementsEqual(rhs.wrappedValue.utf8) }
    func hash(into hasher: inout Hasher) { hasher.combine(Data(wrappedValue.utf8)) }
    func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(wrappedValue)
    }

    var controlComponent: String {
        let allowed = CharacterSet.urlPathAllowed.union(CharacterSet(charactersIn: ":"))
        return wrappedValue.addingPercentEncoding(withAllowedCharacters: allowed)!
    }
}

typealias OpaqueSignalID = OpaqueString

@propertyWrapper
struct OptionalOpaqueString: Codable, Equatable {
    private var value: OpaqueString?
    var wrappedValue: String? {
        get { value?.wrappedValue }
        set { value = newValue.map(OpaqueString.init(wrappedValue:)) }
    }

    init(wrappedValue: String? = nil) { value = wrappedValue.map(OpaqueString.init(wrappedValue:)) }
    init(from decoder: Decoder) throws { value = try decoder.singleValueContainer().decode(OpaqueString?.self) }
    func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(value)
    }
}

extension KeyedDecodingContainer {
    func decode(_ type: OptionalOpaqueString.Type, forKey key: Key) throws -> OptionalOpaqueString {
        try decodeIfPresent(type, forKey: key) ?? .init()
    }
}

struct ActivityIdentity: Hashable {
    let hub: String
    @OpaqueSignalID var signalID: String
    let seq: Int64?

    func action(_ op: OutboundOp) -> OutboundRequest {
        var fields: [String: Any] = ["hub": hub, "signal_id": signalID]
        fields["seq"] = seq
        return .init(op, fields: fields)
    }

    func acknowledgement(expectedRowGeneration: String?) -> OutboundRequest {
        var action = action(.ackSignals)
        action.fields["expected_row_generation"] = expectedRowGeneration
        return action
    }

    // Neither @ nor : occurs in Hub names. Never parse the opaque suffix.
    var controlID: String {
        let publication = seq.map { "@\($0)" } ?? ""
        return "\(hub)\(publication):" + _signalID.controlComponent
    }
}

struct ActivityRowID: Hashable {
    let signal: ActivityIdentity
    let outbound: Bool
    init(_ item: ActivityItem) { signal = item.activityIdentity; outbound = item.outbound == true }
}

struct ActivityItem: Decodable, Equatable {
    let hub: String
    @OpaqueSignalID var signal_id: String
    let seq: Int64?
    var activityIdentity: ActivityIdentity { .init(hub: hub, signalID: signal_id, seq: seq) }

    func historyAction(_ op: OutboundOp, snapshot: String, request: String? = nil) -> OutboundRequest {
        var action = activityIdentity.action(op)
        if outbound == true { action.fields["outbound"] = true }
        action.fields["activity_snapshot"] = snapshot
        action.fields["request_id"] = request
        return action
    }
    let listener_id: String
    let from_user: String
    let from_host_name: String
    @OptionalProjection var fromHostId: String?
    let from_harness: String?
    let from_scoped_id: String?
    let from_display_address: String?
    var message_truncated: Bool?
    let target_harness: String
    let target_title: String
    var message: String
    let held_reason: String?
    let created_at: String
    var unread: Bool
    @OptionalOpaqueString var row_generation: String?
    @OptionalOpaqueString var body_generation: String?
    @OptionalProjection var can_reply: Bool?
    @OptionalProjection var from_is_self_principal: Bool?
    var display_from_title: String? = nil
    @OptionalProjection var from_title: String?
    @OptionalProjection var in_reply_to: OpaqueSignalID?
    @OptionalProjection var reply_preview: String?
    @OptionalProjection var target_display_address: String?
    @OptionalProjection var target_scoped_id: String?
    @OptionalProjection var outbound: Bool?
    @OptionalProjection var for_me: Bool?
    @OptionalProjection var sent_by_me: Bool?
    @OptionalProjection var can_follow_up: Bool?
    @OptionalProjection var follow_up_unavailable_reason: String?
    @OptionalProjection var delivery_hint: String?

    private enum CodingKeys: String, CodingKey {
        case hub, signal_id, seq, listener_id, from_user, from_host_name, from_harness, from_scoped_id, from_display_address
        case fromHostId = "from_host_id"
        case message_truncated, target_harness, target_title, message, held_reason, created_at, unread
        case row_generation, body_generation, can_reply, display_from_title, in_reply_to, reply_preview
        case from_is_self_principal
        case target_display_address, target_scoped_id, outbound, from_title
        case for_me, sent_by_me, can_follow_up, follow_up_unavailable_reason, delivery_hint
    }

    var unreadAcknowledgement: OutboundRequest? {
        guard isUnreadHuman, let row_generation else { return nil }
        return activityIdentity.acknowledgement(expectedRowGeneration: row_generation)
    }
}
struct ChannelFieldItem: Decodable, Equatable {
    let key: String
    let scope: String?
    let label: String?
    let type: String?
    let required: Bool
    let placeholder: String
    let value: String?
    let configured: Bool
    let hidden: Bool?
    let configured_placeholder: String?
    let help_text: String?
}
struct ReusableChannelBinding: Codable, Equatable {
    let source_hub: String
    let display_label: String
    let values: [String: String]
    var source_authority: ChannelAuthority? = nil
}
struct ChannelAuthority: Codable, Hashable {
    var hub: String? = nil
    var instance: String? = nil
    let endpoint: String
    let epoch: UInt64
    let principal_id: String?
    let auth_mode: String

    // A slot can be replaced during a bearer refresh without changing the account.
    // Only draft ownership ignores this fence; wire equality still includes it.
    var logicalIdentity: Self {
        var identity = self
        identity.instance = nil
        return identity
    }

    var wireValue: [String: Any] {
        var fields: [String: Any] = ["endpoint": endpoint, "epoch": epoch, "principal_id": principal_id as Any? ?? NSNull(), "auth_mode": auth_mode]
        fields["hub"] = hub
        fields["instance"] = instance
        return fields
    }
}

struct ChannelSetupItem: Decodable, Equatable {
    let id: String
    let display_name: String
    let sf_symbol: String
    let icon_path: String?
    let tint: String
    let enabled: Bool
    let configured: Bool
    let status: String
    let detail: String
    let display_label: String?
    let hub_provided: Bool
    let pairing_supported: Bool
    let pairing_action_label: String?
    let pairing_code: String?
    var pairing_command: String?
    let pairing_instruction: String?
    var pairing_url: String? = nil
    var pairing_open_url_label: String? = nil
    var pairing_manual_disclosure: Bool? = nil
    var warning: Bool? = nil
    var inbox_paused: Bool? = nil
    let fields: [ChannelFieldItem]
    @OptionalProjection var setup_guide: [String]?
    @OptionalProjection private var setup_guide_url: String?
    var setupGuideURL: URL? { safeHTTPSURL(setup_guide_url) }
    @OptionalProjection var inbound_mode_env: String?
    @OptionalProjection var pairing_help_text: String?
    var has_hub_service: Bool? = nil
    var hub_ready: Bool? = nil
    var can_configure_hub: Bool? = nil
    var can_clear_hub: Bool? = nil
    var can_edit_personal: Bool? = nil
    var can_pair: Bool? = nil
    var can_test: Bool? = nil
    var can_unpair: Bool? = nil
    var error_origin: String? = nil
    var supports_outbound_only: Bool? = nil
    @OptionalProjection var inbound_mode: String?
    var service_label: String? = nil
    var service_identity: String? = nil
    var channel_authority: ChannelAuthority? = nil
    var channel_binding_revision: String? = nil
    @OptionalProjection var service_config_generation: String?
    @OptionalProjection var expires_at_ms: UInt64?
    var service_save_label: String? = nil
    var service_change_label: String? = nil
    var service_clear_label: String? = nil
    var reusable_binding: ReusableChannelBinding? = nil

    enum DeliveryMode: String, CaseIterable, Hashable {
        case primary, outboundOnly = "outbound_only"
    }
    enum ErrorOrigin: String { case hub, user }
    var errorOrigin: ErrorOrigin? { error_origin.flatMap(ErrorOrigin.init(rawValue:)) }
    var deliveryMode: DeliveryMode? {
        guard supports_outbound_only == true else { return nil }
        return DeliveryMode(rawValue: inbound_mode_env ?? inbound_mode ?? "primary")
    }
    var serviceSaveTitle: String { service_save_label ?? "Save Service" }
}
struct AppSetupItem: Decodable, Equatable {
    let id: String
    let display_name: String
    let tier: String
    @OptionalProjection var installed: Bool?
    let configured: Bool?
    enum Inspection: String { case checking, error, repairNeeded = "repair_needed", ready, configured }
    var inspection: Inspection? { Inspection(rawValue: status) }
    var isConfigured: Bool { configured == true }
    var isKnownConfigured: Bool { isConfigured || inspection == .repairNeeded }
    var hasDefinitiveInspection: Bool { configured != nil && inspection != .checking && inspection != .error }
    var hasCleanInspection: Bool { isConfigured && (inspection == .ready || inspection == .configured) }
    let needs_reload: Bool?
    let status: String
    let detail: String
    let paths: [String]
    var surfaces: String? = nil
}
struct HostHubSummary: Decodable, Equatable {
    enum Access: String { case none, token }
    var access: Access { Access(rawValue: auth_mode ?? "") ?? (token.isEmpty ? .none : .token) }
    let enabled: Bool
    let running: Bool
    let port: Int
    let endpoint_url: String
    var mcp_url: String? = nil
    var tailscale_mcp_url: String? = nil
    var lan_mcp_url: String? = nil
    var tailscale_url: String? = nil
    var tailscale_invite_command: String? = nil
    var lan_url: String? = nil
    var lan_invite_command: String? = nil
    let token: String
    let invite_command: String
    let auth_mode: String?
    let error: String?
    var trust: String? = nil
    var action_error: String? = nil
}
func nonemptyMCPURL(_ url: String?) -> String? {
    url.flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 }
}
enum HubTrust: String, CaseIterable {
    case untrusted, trusted

    init(projected: String?) { self = projected == "trusted" ? .trusted : .untrusted }
    var title: String { self == .trusted ? "Trust All" : "Warn Agents (Default)" }
}
struct HubFormProfile: Equatable {
    var name: String
    let url: String, auth: HubFormAuthMode, user: String, issuer: String, clientId: String, redirectPort: String
    let trust: HubTrust
    var profileGeneration: String? = nil
}
extension Hub {
    // Hubs & Network keeps row fields and their authority identity.
    init(name: String, url: String, auth_mode: String, enabled: Bool, is_default: Bool,
         status: String, user: String?, error: String?, issuer: String?, client_id: String?,
         is_builtin: Bool?, can_login: Bool?, redirect_port: Int? = nil, principal_id: String? = nil,
         sub: String? = nil, can_configure_hub: Bool? = nil, authority_epoch: UInt64? = nil,
         trust: String? = nil, endpoint: String? = nil, capabilities: Capabilities? = nil,
         mcp_enabled: Bool? = nil, mcp_url: String? = nil, saved_url: String? = nil, profile_generation: String? = nil) {
        self.name = name
        self.wireURL = url
        self.endpoint = endpoint
        self.auth_mode = auth_mode
        self.wireEnabled = enabled
        self.wireDefault = is_default
        self.status = status
        self.user = user
        self.error = error
        self.issuer = issuer
        self.client_id = client_id
        self.is_builtin = is_builtin
        self.can_login = can_login
        self.redirect_port = redirect_port
        self.authority_epoch = authority_epoch
        self.trust = trust
        self.capabilities = capabilities
        self.mcp_enabled = mcp_enabled
        self.mcp_url = mcp_url
        self.principal_id = principal_id
        self.sub = sub
        self.can_configure_hub = can_configure_hub
        self.saved_url = saved_url
        self.profile_generation = profile_generation
    }

    var advertisedMCPURL: String? {
        // The daemon admits only credential-free MCP URLs from health probes.
        guard is_builtin != true, mcp_enabled == true else { return nil }
        return nonemptyMCPURL(mcp_url)
    }

    var authenticatedPrincipal: String? { principal_id.flatMap { $0.isEmpty ? nil : $0 } }
    var hasEstablishedAuthority: Bool { established ?? (enabled && (auth_mode != "oidc" || authenticatedPrincipal != nil)) }
    var channelEditorPrincipal: String { authenticatedPrincipal ?? user ?? "local" }

    func sharesChannelAuthority(with other: Hub?) -> Bool {
        guard let other, name == other.name, authority_epoch == other.authority_epoch,
              resolvedEndpoint == other.resolvedEndpoint, auth_mode == other.auth_mode else { return false }
        if let action_authority, let replacement = other.action_authority,
           action_authority.logicalIdentity != replacement.logicalIdentity { return false }
        let principal = authenticatedPrincipal
        guard principal == other.authenticatedPrincipal else { return false }
        return principal != nil || user == other.user
    }
    var formProfile: HubFormProfile {
        HubFormProfile(name: name, url: saved_url ?? url,
                       auth: HubFormAuthMode(rawValue: auth_mode) ?? .none, user: user ?? "",
                       issuer: issuer ?? "", clientId: client_id ?? "", redirectPort: redirect_port.map(String.init) ?? "",
                       trust: HubTrust(projected: trust), profileGeneration: profile_generation)
    }
}
struct HostNameSettings: Codable, Equatable {
    let effective: String, configured: String?, os_default: String, environment: String?
    var env_override: Bool { environment != nil }

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.effective == rhs.effective && lhs.os_default == rhs.os_default && lhs.environment == rhs.environment &&
            (lhs.configured == nil) == (rhs.configured == nil) &&
            (lhs.configured ?? "").unicodeScalars.elementsEqual((rhs.configured ?? "").unicodeScalars)
    }
}
enum ChannelInventoryStatus: String, Decodable { case unfetched, stale, current, error }

struct DirectoryCoverage: Equatable {
    struct Membership: Decodable, Equatable {
        let exact: Set<OpaqueString>
        let folded: Set<OpaqueString>

        func includes(_ name: String) -> Bool {
            exact.contains(.init(wrappedValue: name)) || folded.contains(.init(wrappedValue: name.lowercased()))
        }
    }
    struct Scope: Decodable, Equatable {
        enum Constraint: String, Decodable { case resolved, unknown, conflict }
        let constraint: Constraint
        let all_hubs: Bool?
        let hubs: [String]
        let searched_hubs: [String]
    }
    enum Status: String, Decodable { case ok, partial, unknown, conflict, auth_required, unavailable, missing_slot }
    struct Outcome: Decodable, Equatable {
        let status: Status
        let detail: String?
    }
    struct HubOutcome: Decodable, Equatable {
        let hub: String
        let status: Status
        let detail: String?
    }
    let scope: Scope
    let membership: Membership?
    let outcome: Outcome
    let hubs: [HubOutcome]
}

/// The daemon permits JSON strings and numbers. Native waiters submit strings;
/// a numeric reply must never match a native waiter or become a passive refresh.
struct RequestIdentity: Decodable, Equatable {
    private enum Value: Equatable {
        case string(OpaqueString), unsigned(UInt64), negative(Int64), number(Double)
    }
    private let value: Value

    init(_ string: String) { value = .string(.init(wrappedValue: string)) }

    init(from decoder: Decoder) throws {
        let field = try decoder.singleValueContainer()
        if let string = try? field.decode(OpaqueString.self) { value = .string(string) }
        else if let unsigned = try? field.decode(UInt64.self) { value = .unsigned(unsigned) }
        else if let signed = try? field.decode(Int64.self) { value = .negative(signed) }
        else { value = .number(try field.decode(Double.self)) }
    }

    var string: String? {
        if case .string(let string) = value { return string.wrappedValue }
        return nil
    }
}

struct ChannelInventoryFailure: Equatable {
    let message: String
    let testRequestID: RequestIdentity?
}

struct SettingsPayload: Decodable, Equatable {
    var apps: [AppSetupItem]
    let settings_hub: String?
    var channels: [ChannelSetupItem]?
    var channel_inventory_error: String? = nil
    @OptionalProjection var channel_inventory_test_request_id: RequestIdentity?
    var inventoryFailure: ChannelInventoryFailure? {
        guard let message = channel_inventory_error, !message.isEmpty else { return nil }
        return .init(message: message, testRequestID: channel_inventory_test_request_id)
    }
    @OptionalProjection var channel_inventory_status: ChannelInventoryStatus?
    var hubs: [Hub]
    let host_hub: HostHubSummary
    let launch_at_login: Bool
    let host_name: HostNameSettings?
    @OptionalProjection var global_shortcut: GlobalHotKey.Preference?
    var update: UpdateState?

    // The scoped inventory is reconciled separately against its own Hub cache.
    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.apps == rhs.apps && lhs.hubs == rhs.hubs && lhs.host_hub == rhs.host_hub &&
            lhs.launch_at_login == rhs.launch_at_login && lhs.host_name == rhs.host_name &&
            lhs.global_shortcut == rhs.global_shortcut && lhs.update == rhs.update
    }
}
// Invite ports accept both daemon numeric values and clipboard string aliases.
enum InvitePort: Decodable, Equatable {
    case number(Int), string(String)
    init(from decoder: Decoder) throws {
        let value = try decoder.singleValueContainer()
        if let port = try? value.decode(Int.self) { self = .number(port) }
        else { self = .string(try value.decode(String.self)) }
    }
    var text: String {
        switch self { case .number(let port): return String(port); case .string(let port): return port }
    }
}
struct HubInviteConfig: Decodable, Equatable {
    struct Review: Decodable, Equatable {
        var revision: String
        let rejoin: Bool, enabled: Bool, has_saved_token: Bool, has_invite_token: Bool
        let auth_mode_pinned: Bool?
    }
    var review: Review?
    let set_default: Bool?
    @OptionalProjection var same_endpoint: Bool?
    let trust: String?
    let url: String?, endpoint: String?, name: String?, resolved_name: String?, user: String?
    private let authMode: String?, auth_mode: String?
    private let issuer: String?, oidcIssuer: String?
    private let clientId: String?, client_id: String?, oidcClientId: String?
    private let redirect_port: InvitePort?, redirectPort: InvitePort?, oidcRedirectPort: InvitePort?

    var authenticationMode: String? { authMode ?? auth_mode }
    var access: HubFormAuthMode { authenticationMode.flatMap(HubFormAuthMode.init(rawValue:)) ?? .auto }
    var oidcIssuerURL: String? { issuer ?? oidcIssuer }
    var oidcClientID: String? {
        if let clientId { return clientId }
        if let client_id { return client_id }
        return oidcClientId
    }
    var oidcPort: InvitePort? {
        if let redirect_port { return redirect_port }
        if let redirectPort { return redirectPort }
        return oidcRedirectPort
    }
}
struct HubInviteExport: Decodable, Equatable {
    let hub: String
    let invite: String
    let notice: String?
    let auth_mode: String
    let includes_token: Bool
}

enum SessionVisibility: String, Codable, CaseIterable {
    case onlyMe = "self", everyone = "workspace"

    static let label = "Visibility"
    var title: String { self == .onlyMe ? "Only Me" : "Everyone" }
}

private enum ManagementWireKey: String, CodingKey {
    case kind, action, listener_id, host_id, device, scope, title, enabled, revision, enrollment_cutoff
}

private enum ManagementKind: String, Codable { case node, attachment, device }

enum ControlCommand: Codable, Equatable {
    enum NodeAction: Equatable { case setVisibility(SessionVisibility), rename(title: String) }
    enum AttachmentAction: String, Codable { case pin, unpin, stop }
    enum DeviceAction: Equatable { case setAutoListen(enabled: Bool), stopAll }

    case node(listenerID: String, action: NodeAction)
    // Agent requests may omit the device when the Hub can resolve its sole attachment.
    case attachment(listenerID: String, hostID: String?, action: AttachmentAction)
    case device(hostID: String, action: DeviceAction)

    private enum Verb: String, Codable {
        case setScope = "set_scope", rename, pin, unpin, stop
        case setAutoListen = "set_auto_listen", stopAll = "stop_all"
    }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: ManagementWireKey.self)
        let kind = try fields.decode(ManagementKind.self, forKey: .kind)
        let action = try fields.decode(Verb.self, forKey: .action)
        switch (kind, action) {
        case (.node, .setScope):
            self = .node(listenerID: try fields.decode(String.self, forKey: .listener_id),
                         action: .setVisibility(try fields.decode(SessionVisibility.self, forKey: .scope)))
        case (.node, .rename):
            self = .node(listenerID: try fields.decode(String.self, forKey: .listener_id),
                         action: .rename(title: try fields.decode(String.self, forKey: .title)))
        case (.node, .pin), (.node, .unpin), (.node, .stop):
            self = .attachment(listenerID: try fields.decode(String.self, forKey: .listener_id),
                               hostID: try fields.decodeIfPresent(String.self, forKey: .device),
                               action: try fields.decode(AttachmentAction.self, forKey: .action))
        case (.device, .setAutoListen):
            self = .device(hostID: try fields.decode(String.self, forKey: .host_id),
                           action: .setAutoListen(enabled: try fields.decode(Bool.self, forKey: .enabled)))
        case (.device, .stopAll):
            self = .device(hostID: try fields.decode(String.self, forKey: .host_id), action: .stopAll)
        default:
            throw DecodingError.dataCorruptedError(forKey: .action, in: fields, debugDescription: "Action does not match control kind.")
        }
    }

    func encode(to encoder: Encoder) throws {
        var fields = encoder.container(keyedBy: ManagementWireKey.self)
        switch self {
        case .node(let listener, let action):
            try fields.encode(ManagementKind.node, forKey: .kind)
            try fields.encode(listener, forKey: .listener_id)
            switch action {
            case .setVisibility(let scope):
                try fields.encode(Verb.setScope, forKey: .action)
                try fields.encode(scope, forKey: .scope)
            case .rename(let title):
                try fields.encode(Verb.rename, forKey: .action)
                try fields.encode(title, forKey: .title)
            }
        case .attachment(let listener, let host, let action):
            try fields.encode(ManagementKind.node, forKey: .kind)
            try fields.encode(listener, forKey: .listener_id)
            try fields.encodeIfPresent(host, forKey: .device)
            try fields.encode(action, forKey: .action)
        case .device(let host, let action):
            try fields.encode(ManagementKind.device, forKey: .kind)
            try fields.encode(host, forKey: .host_id)
            switch action {
            case .setAutoListen(let enabled):
                try fields.encode(Verb.setAutoListen, forKey: .action)
                try fields.encode(enabled, forKey: .enabled)
            case .stopAll:
                try fields.encode(Verb.stopAll, forKey: .action)
            }
        }
    }
}

enum ResolvedTarget: Decodable, Equatable {
    case node(listenerID: String, revision: Int64)
    case attachment(listenerID: String, hostID: String, revision: Int64)
    case device(hostID: String, revision: Int64, enrollmentCutoff: Int64)

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: ManagementWireKey.self)
        let revision = try fields.decode(Int64.self, forKey: .revision)
        switch try fields.decode(ManagementKind.self, forKey: .kind) {
        case .node:
            self = .node(listenerID: try fields.decode(String.self, forKey: .listener_id), revision: revision)
        case .attachment:
            self = .attachment(listenerID: try fields.decode(String.self, forKey: .listener_id),
                               hostID: try fields.decode(String.self, forKey: .host_id), revision: revision)
        case .device:
            self = .device(hostID: try fields.decode(String.self, forKey: .host_id), revision: revision,
                           enrollmentCutoff: try fields.decode(Int64.self, forKey: .enrollment_cutoff))
        }
    }
}

struct DeviceKey: Hashable {
    let hub: String
    let host: OpaqueString
}

struct DeviceName: Decodable, Equatable {
    @OpaqueString var host_id: String
    let effectiveName: String?
    let custom_host_name: String?, reported_host_name: String?, reported_display_host_name: String?
    let supports_device_rename: Bool?

    private enum Key: CodingKey {
        case host_id, host_name, custom_host_name, reported_host_name, reported_display_host_name, supports_device_rename
    }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: Key.self)
        _host_id = try fields.decode(OpaqueString.self, forKey: .host_id)
        // A clear can commit with no report. Null is valid, a missing field is not.
        effectiveName = try fields.decode(String?.self, forKey: .host_name)
        custom_host_name = try fields.decodeIfPresent(String.self, forKey: .custom_host_name)
        reported_host_name = try fields.decodeIfPresent(String.self, forKey: .reported_host_name)
        reported_display_host_name = try fields.decodeIfPresent(String.self, forKey: .reported_display_host_name)
        supports_device_rename = try fields.decodeIfPresent(Bool.self, forKey: .supports_device_rename)
    }

    var host_name: String { effectiveName ?? "" }
    var prefill: String { custom_host_name ?? host_name }
    var reportedName: String? { reported_display_host_name ?? reported_host_name }
}

struct DeviceInventoryRow: Decodable, Equatable {
    let hub: String, isLocal: Bool, availability: String?
    let supportsRemoteManagement: Bool
    let control: DeviceControlStatus?
    var name: DeviceName
    var key: DeviceKey { .init(hub: hub, host: .init(wrappedValue: name.host_id)) }

    private enum Key: String, CodingKey { case hub, is_local, availability, supports_remote_management, device_control }
    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: Key.self)
        hub = try fields.decode(String.self, forKey: .hub)
        isLocal = try fields.decode(Bool.self, forKey: .is_local)
        availability = try fields.decodeIfPresent(String.self, forKey: .availability)
        supportsRemoteManagement = try fields.decodeIfPresent(Bool.self, forKey: .supports_remote_management) ?? false
        control = try fields.decode(OptionalProjection<DeviceControlStatus>.self, forKey: .device_control).wrappedValue
        name = try DeviceName(from: decoder)
    }
}

struct DeviceControlStatus: Codable, Equatable {
    struct Enrollment: Codable, Equatable {
        @OpaqueString var listener_id: String
        @OpaqueString var stamp: String
    }
    @OpaqueString var host_id: String
    @OptionalOpaqueString var device_incarnation: String?
    let affected_enrollments: [Enrollment]?
    let desired_auto_listen: Bool?, reported_auto_listen: Bool?
    let desired_revision: Int64, stop_all_revision: Int64, applied_revision: Int64, attempted_revision: Int64
    let enrollment_cutoff: Int64?, last_error: String?
    let supports_remote_management: Bool, supports_policy_cas: Bool
    var host_name: String? = nil
    var custom_host_name: String? = nil
    var reported_host_name: String? = nil
    var reported_display_host_name: String? = nil
    var supports_device_rename: Bool? = nil

    enum AutoApplication: Equatable { case reported(Bool?), pending(desired: Bool?, reported: Bool?), failed(String) }

    var autoApplication: AutoApplication {
        guard applied_revision < desired_revision else { return .reported(reported_auto_listen) }
        if attempted_revision == desired_revision, let error = last_error, !error.isEmpty { return .failed(error) }
        return .pending(desired: desired_auto_listen, reported: reported_auto_listen)
    }
}

enum ManagementPolicy: String, Decodable, CaseIterable { case off, ask, allow }
enum ManagementTrustDomain: String, Decodable { case oidcAudience = "oidc_audience", cooperative }
enum ApprovalDecision: String { case deny, approve, trust }

struct SessionGrant: Decodable, Hashable {
    enum Kind: String, Decodable { case native, hosted }
    let grant_id: String, listener_id: String
    let host_id: String?, kind: Kind
    let granted_ms: Int64
}

struct SettlementStatus: Decodable, Equatable {
    enum Decision: String, Decodable { case notRequired = "not_required", pending, approved, denied, expired }
    enum Execution: String, Decodable { case notExecuted = "not_executed", committed, superseded }
    enum Grant: String, Decodable { case unchanged, granted }

    let approval_id: String
    let decision_status: Decision, execution_status: Execution, grant_status: Grant
    let control_revision: Int64?, expires_at_ms: Int64

    var expiresAt: Date { Date(timeIntervalSince1970: Double(expires_at_ms) / 1_000) }
}

struct ManagementApproval: Decodable, Equatable {
    struct ID: Hashable {
        let authority: ChannelAuthority
        @OpaqueString var approvalID: String
    }

    let hub: String, hub_authority: ChannelAuthority
    let command: ControlCommand, target: ResolvedTarget
    let consequence: String
    private(set) var settlement: SettlementStatus
    let reason: String?, requester_title: String?
    @OptionalOpaqueString var requester_listener_id: String?
    @OptionalOpaqueString var requester_host_id: String?

    var id: ID { .init(authority: hub_authority, approvalID: settlement.approval_id) }

    func withSettlement(_ status: SettlementStatus) -> Self {
        var updated = self
        updated.settlement = status
        return updated
    }

    func sameReview(as other: Self) -> Bool {
        // Only settlement status changes in place; all displayed metadata
        // (including the original expiry) belongs to the mounted card.
        guard id == other.id, settlement.expires_at_ms == other.settlement.expires_at_ms else { return false }
        return withSettlement(other.settlement) == other
    }
}

enum ManagementSubject: Hashable {
    case node(OpaqueString), attachment(OpaqueString, OpaqueString), device(OpaqueString), approval(OpaqueString)
}

struct ReceiptTarget: Decodable, Equatable {
    var hub: String?, action: String?, channel_id: String?, harness: String?, listener_id: String?
    var kind: String?, host_id: String?, device: String?, approval_id: String?

    var managementSubject: ManagementSubject? {
        switch kind {
        case "node":
            guard let listener_id else { return nil }
            let listener = OpaqueString(wrappedValue: listener_id)
            return device.map { .attachment(listener, OpaqueString(wrappedValue: $0)) } ?? .node(listener)
        case "device": return host_id.map { .device(OpaqueString(wrappedValue: $0)) }
        default: return approval_id.map { .approval(OpaqueString(wrappedValue: $0)) }
        }
    }
    @OptionalOpaqueString var session_id: String?
    var signal_id: String?, scoped_id: String?, to: String?, in_reply_to: String?, scope: String?
    var name: String?, original_name: String?, port: Int?
    var seq: Int64?
    var attach: Bool?

    init(action fields: [String: Any]) {
        let command = fields["command"] as? [String: Any] ?? [:]
        hub = fields["hub"] as? String
        action = (command["action"] ?? fields["action"]) as? String
        kind = command["kind"] as? String
        host_id = (command["host_id"] ?? fields["host_id"]) as? String
        device = command["device"] as? String
        approval_id = fields["approval_id"] as? String
        channel_id = fields["channel_id"] as? String
        harness = fields["harness"] as? String
        _session_id = .init(wrappedValue: fields["session_id"] as? String)
        listener_id = (command["listener_id"] ?? fields["listener_id"]) as? String
        signal_id = fields["signal_id"] as? String
        scoped_id = fields["scoped_id"] as? String
        to = fields["to"] as? String
        in_reply_to = fields["in_reply_to"] as? String
        scope = fields["scope"] as? String
        name = fields["name"] as? String
        original_name = fields["original_name"] as? String
        port = fields["port"] as? Int
        seq = fields["seq"] as? Int64
        attach = fields["attach"] as? Bool
    }

    func agrees(with submitted: Self) -> Bool {
        // Channel receipts may have been reconstructed by the daemon from the
        // retained slot and channel ID alone. Compare every shared coordinate.
        let coordinates: [KeyPath<Self, String?>] = [\.hub, \.action, \.channel_id, \.harness,
            \.session_id, \.listener_id, \.signal_id, \.scoped_id, \.to, \.in_reply_to, \.scope, \.name, \.original_name,
            \.kind, \.host_id, \.device, \.approval_id]
        return (port == nil || submitted.port == nil || port == submitted.port) &&
            (seq == nil || submitted.seq == nil || seq == submitted.seq) &&
            (attach == nil || attach == submitted.attach) && coordinates.allSatisfy { key in
            guard let a = self[keyPath: key], let b = submitted[keyPath: key] else { return true }
            return a.utf8.elementsEqual(b.utf8)
        }
    }
}

struct ReceiptAuthority: Decodable, Equatable {
    let hub: String?, endpoint: String?, principal_id: String?
    let auth_mode: String?, instance: String?
    let epoch: UInt64?
}

enum SettingsChannelScope: String, Decodable, Hashable { case personal = "user", service = "hub" }
enum PairingPhase: String, Decodable { case preview, final }

struct AppIntegrationOutcome: Decodable, Equatable {
    enum Status: String, Decodable { case created, updated, unchanged, removed, missing, conflict, warning }
    let target: String
    let status: Status
    let detail: String
}

enum AppDetachStatus: String, Decodable { case complete, pending }
struct AppDetachOutcome: Decodable, Equatable {
    let hub: String, listener_id: String
    let removed: Bool
    let detach_status: AppDetachStatus
    let warning: String?
}

struct ReceiptEnvelope: Decodable {
    struct ErrorCode: RawRepresentable, Decodable, Equatable {
        let rawValue: String
        init(rawValue: String) { self.rawValue = rawValue }
        init(from decoder: Decoder) throws { rawValue = try decoder.singleValueContainer().decode(String.self) }
        static let staleGeneration = Self(rawValue: "STALE_GENERATION")
        static let channelAuthorityMismatch = Self(rawValue: "CHANNEL_AUTHORITY_MISMATCH")
        static let invalidInput = Self(rawValue: "INVALID_INPUT")
        static let resourceLimit = Self(rawValue: "RESOURCE_LIMIT")
        static let controlRevisionConflict = Self(rawValue: "CONTROL_REVISION_CONFLICT")
        static let unsupported = Self(rawValue: "UNSUPPORTED")
        static let notFound = Self(rawValue: "NOT_FOUND")
    }
    @OptionalProjection var error_code: ErrorCode?
    let op: String
    let requestIdentity: RequestIdentity?
    var request_id: String? { requestIdentity?.string }
    var source_op: String?
    @OptionalProjection var scope: SettingsChannelScope?
    @OptionalProjection var pairing_phase: PairingPhase?
    @OptionalProjection var app_outcomes: [AppIntegrationOutcome]?
    @OptionalProjection var detach_status: AppDetachStatus?
    @OptionalProjection var outcomes: [AppDetachOutcome]?
    @OptionalProjection var local_errors: [String]?
    @OptionalProjection var removed: Int?
    @OptionalProjection var effect_unknown: Bool?
    @OptionalProjection var expected_node_control: NodeControlReview?
    @OptionalProjection var expected_authority: ChannelAuthority?
    @OptionalProjection var command: ControlCommand?
    @OptionalProjection var channel_inventory_test_request_id: RequestIdentity?
    var channel_inventory_error: String?
    var channelInventoryFailure: ChannelInventoryFailure? {
        guard let message = channel_inventory_error, !message.isEmpty else { return nil }
        return .init(message: message, testRequestID: channel_inventory_test_request_id)
    }
    var hub: String?
    var action: String?
    var operation: String? {
        if let operationField { return operationField }
        if let source_op { return source_op }
        return action
    }
    @OptionalProjection private var operationField: String?
    @OptionalProjection var target: ReceiptTarget?
    @OptionalProjection var receipt_authority: ReceiptAuthority?
    @OptionalProjection var origin_authority: ReceiptAuthority?
    @OptionalProjection var settlement: SettlementStatus?
    @OptionalProjection var policy: ManagementPolicy?
    @OptionalProjection var trust_domain: ManagementTrustDomain?
    @OptionalProjection var grants: [SessionGrant]?
    @OptionalProjection var device_name: DeviceName?

    private enum CodingKeys: String, CodingKey {
        case requestIdentity = "request_id"
        case scope, pairing_phase, app_outcomes, detach_status, outcomes, local_errors, removed
        case effect_unknown, expected_node_control, expected_authority, command
        case channel_inventory_test_request_id, channel_inventory_error
        case op, source_op, hub, action, channel, channel_id, scoped_id, display_address, signal_id,
             ok, committed, outcome_unknown, authority_changed, error, error_code, warning, maintenance_warning, target, receipt_authority, origin_authority
        case operationField = "operation"
        case settlement, policy, trust_domain, grants, device_name
    }

    init(op: String, request_id: String?, source_op: String? = nil, error: String? = nil) {
        self.op = op; self.requestIdentity = request_id.map(RequestIdentity.init); self.source_op = source_op; self.error = error
    }
    private var channel: String?
    private var channel_id: String?
    var channelID: String? { channel_id ?? channel }
    func agreesWithChannel(_ id: String) -> Bool {
        [channel_id, channel].compactMap { $0 }.allSatisfy { $0.utf8.elementsEqual(id.utf8) }
    }
    var scoped_id: String?, display_address: String?
    @OptionalProjection var signal_id: String?

    var composerReference: ComposerReference? {
        guard op == "composer_result", requestIdentity != nil, request_id?.isEmpty != true, ok == true || committed == true,
              let hub, !hub.isEmpty, let signal_id, !signal_id.isEmpty else { return nil }
        return .init(hub: hub, scopedID: signal_id, advisory: advisoryText)
    }
    var ok: Bool?
    var committed: Bool?
    @OptionalProjection var outcome_unknown: Bool?
    var authority_changed: Bool?
    var error: String?
    var warning: String?
    var maintenance_warning: String?

    var advisoryText: String? {
        // The daemon can combine both notices in warning, or send them separately.
        let primary = warning?.trimmedWhitespace
        let maintenance = maintenance_warning?.trimmedWhitespace
        let extra = maintenance.flatMap { detail in
            primary.map { "\n\($0)\n".contains("\n\(detail)\n") } == true ? nil : detail
        }
        let warnings = [primary, extra].compactMap { $0 }.filter { !$0.isEmpty }
        return warnings.isEmpty ? nil : warnings.joined(separator: "\n")
    }
    var channelTestWarning: String? { maintenance_warning ?? warning }
    var failed: Bool { op == "error" || ok == false }
}

struct ComposerReference: Equatable {
    let hub: String
    @OpaqueSignalID var scopedID: String
    var advisory: String?
}

// A legacy activity_snapshot is not evidence: older daemons may ignore new fields.
struct ProtectedActivityBulk: Decodable, Equatable {
    struct Account: Decodable, Equatable {
        let hub: String, user: String, principal_id: String
    }

    let version: Int
    @OptionalProjection var mark_read_accounts: [Account]?
    @OptionalProjection var clear_history_accounts: [Account]?
    @OptionalProjection var mark_read_snapshot: String?
    @OptionalProjection var clear_history_snapshot: String?
    @OptionalProjection var mark_read_count: Int?
    @OptionalProjection var skipped_unread_count: Int?

    var supported: Bool { version == 1 }
    var markReadToken: String? { supported ? mark_read_snapshot.flatMap { $0.isEmpty ? nil : $0 } : nil }
    var clearHistoryToken: String? { supported ? clear_history_snapshot.flatMap { $0.isEmpty ? nil : $0 } : nil }
}

struct DirectoryRevision: Decodable, Equatable {
    let order: [String]
    let by_hub: [String: String]
}


/// An exact pre-image, not a count or a display label. Build it from current
/// authority-owned records; an unknown incarnation is not a valid snapshot.
struct DeviceStopSnapshot: Equatable {
    enum Incarnation: Hashable {
        case local(LocalBinding)
        case remote(OpaqueString)
    }
    struct Attachment: Hashable {
        @OpaqueString var listenerID: String
        let incarnation: Incarnation
    }
    struct AutoListen: Equatable {
        let enabled: Bool?
        let desiredRevision: Int64?
        let stopAllRevision: Int64?
    }

    let authority: ChannelAuthority
    @OpaqueString var hostID: String
    let deviceIncarnation: Incarnation
    let affected: Set<Attachment>
    let autoListen: AutoListen

    static func remote(authority: ChannelAuthority, status: DeviceControlStatus) -> Self? {
        guard let device = status.device_incarnation, !device.isEmpty,
              let enrollments = status.affected_enrollments,
              let enabled = status.desired_auto_listen ?? status.reported_auto_listen,
              enabled || !enrollments.isEmpty, status.desired_revision >= 0, status.stop_all_revision >= 0 else { return nil }
        var affected = Set<Attachment>()
        var ids = Set<OpaqueString>()
        for entry in enrollments {
            guard !entry.listener_id.isEmpty, !entry.stamp.isEmpty,
                  ids.insert(.init(wrappedValue: entry.listener_id)).inserted else { return nil }
            affected.insert(.init(listenerID: entry.listener_id, incarnation: .remote(.init(wrappedValue: entry.stamp))))
        }
        return .init(authority: authority, hostID: status.host_id, deviceIncarnation: .remote(.init(wrappedValue: device)),
                     affected: affected, autoListen: .init(enabled: enabled, desiredRevision: status.desired_revision,
                                                         stopAllRevision: status.stop_all_revision))
    }

    var remoteAction: OutboundRequest? {
        guard let hub = authority.hub, !hub.isEmpty, case .remote(let device) = deviceIncarnation,
              let enabled = autoListen.enabled, let desired = autoListen.desiredRevision,
              let stopped = autoListen.stopAllRevision else { return nil }
        var enrollments: [[String: String]] = []
        for entry in affected.sorted(by: { $0.listenerID.utf8.lexicographicallyPrecedes($1.listenerID.utf8) }) {
            guard case .remote(let stamp) = entry.incarnation else { return nil }
            enrollments.append(["listener_id":entry.listenerID, "stamp":stamp.wrappedValue])
        }
        let review: [String: Any] = ["device_incarnation":device.wrappedValue, "affected_enrollments":enrollments,
                                    "auto_listen":enabled, "desired_revision":desired, "stop_all_revision":stopped]
        return .init(.control, fields: ["hub": hub, "command": ["kind": "device", "host_id": hostID, "action": "stop_all"],
                                        "expected_revision": max(desired, stopped), "expected_stop": review,
                                        "expected_authority": authority.wireValue])
    }
}

extension String {
    var singleLineActivityText: String {
        components(separatedBy: .newlines).lazy.map(\.trimmedWhitespace).first { !$0.isEmpty } ?? ""
    }
}

extension ActivityItem {
    var isIncomingHuman: Bool {
        for_me ?? (outbound != true && target_harness == "human")
    }

    var followUpTarget: String? {
        guard sent_by_me == true, can_follow_up == true,
              let target_scoped_id, !target_scoped_id.trimmedWhitespace.isEmpty else { return nil }
        return target_scoped_id
    }
    var isUnreadHuman: Bool { unread && isIncomingHuman }

    var replyTarget: String? {
        guard isIncomingHuman, can_reply == true,
              let from_scoped_id, !from_scoped_id.trimmedWhitespace.isEmpty else { return nil }
        return from_scoped_id
    }
}
