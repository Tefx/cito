import AppKit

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
enum ActivityFilter: String { case me, all, unread }
enum HubFormAuthMode: String { case auto, none, token, oidc }

struct ComposerDraft {
    let target: String, hub: String, replyIdentity: ActivityIdentity?
    var displayTarget: String
    let acknowledgeReply: Bool
    var authority: Hub?
    var replyRowGeneration: String? = nil
    // A new payload is a new intent. Retries share the original reservation deadline.
    struct Intent {
        enum Publication {
            case fresh
            case unresolved(requests: Set<String>, since: Date)
            case accepted
        }
        let key: String
        var text: String

        init(text: String, key: String = UUID().uuidString) {
            self.text = text
            self.key = key
        }
        var publication = Publication.fresh

        var isUnresolved: Bool {
            if case .unresolved = publication { return true }
            return false
        }
        static let protectionWindow: TimeInterval = 1_800
    }
    var intent = Intent(text: "")
    var error = ""
    var replySignalId: String? { replyIdentity?.signalID }
}

enum ComposerState {
    case closed, open(ComposerDraft)

    var draft: ComposerDraft? {
        get { if case .open(let draft) = self { return draft }; return nil }
        set { self = newValue.map(Self.open) ?? .closed }
    }
}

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
struct HarnessVisual {
    let name: String
    let symbol: String
    let iconPath: String?
    let tint: NSColor
    let tier: String
    let order: Int
}
func resolveHarnessVisual(_ harness: String, harnesses: [String: HarnessMeta]) -> HarnessVisual {
    if let meta = harnesses[harness] {
        return HarnessVisual(
            name: meta.display_name,
            symbol: meta.sf_symbol,
            iconPath: meta.icon_path,
            tint: CitoPalette.badgeFill(meta.tint),
            tier: meta.tier,
            order: meta.order
        )
    }
    if harness == "human" {
        return HarnessVisual(
            name: "Human",
            symbol: "person.crop.circle.fill",
            iconPath: nil,
            tint: CitoPalette.badgeFill("human"),
            tier: "stable",
            order: -1
        )
    }
    return HarnessVisual(
        name: harness.capitalized,
        symbol: "bolt.horizontal.fill",
        iconPath: nil,
        tint: CitoPalette.badgeFill("blue"),
        tier: "custom",
        order: Int.max
    )
}

struct ChannelAttachment: Codable, Equatable {
    let location: String, display_name: String, availability: String
    let is_local: Bool
    var channel_id: String? = nil
    var host_id: String? = nil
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

    var color: NSColor {
        switch self {
        case .connected: return CitoPalette.successText
        case .connecting: return CitoPalette.warningText
        case .oidcSignIn, .oidcRoleDenied, .tokenMissing, .tokenRejected, .anonymousRejected: return CitoPalette.dangerText
        case .offline, .disabled: return CitoPalette.secondaryText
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
                     authReason: capabilities?.auth_reason, diagnostic: diagnostic)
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
             human_scope, human_state_status, attachments, is_builtin,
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
    let attachments: [ChannelAttachment]?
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
    var generic_title: Bool? = nil
    var title_fallback_hubs: [String]? = nil
}
struct DirectoryCandidate: Decodable, Equatable {
    let harness: String, harness_label: String, title: String, cwd: String
    @OpaqueString var session_id: String
    let repo: String, branch: String, hub: String
    let endpoint_pid: UInt64?, ready_to_listen: Bool, needs_reload: Bool
    let hub_ready: Bool?, endpoint_ready: Bool?
    let reload_command: String?

    var canListen: Bool { ready_to_listen && !needs_reload && endpoint_ready != false }

    func blockedRoute(_ readiness: HubReadiness?) -> HubReadiness? {
        if let readiness, readiness.recovery != nil { return readiness }
        guard hub_ready == false else { return nil }
        return readiness == .connecting ? .connecting : .offline(nil)
    }
}

enum DirectoryRow: Equatable {
    case sectionHeader(id: String, title: String)
    case peer(RemotePeer)
    case candidate(DirectoryCandidate)
}

extension GlobalHotKey.Preference: Decodable {
    private struct Chord: Decodable { let key_code: UInt32, modifiers: UInt32 }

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
            self = .custom(try .init(keyCode: chord.key_code, modifiers: chord.modifiers))
        }
    }

    var wireValue: Any {
        switch self {
        case .default: return "default"
        case .disabled: return "disabled"
        case .custom(let binding): return ["key_code": binding.keyCode, "modifiers": binding.modifiers]
        }
    }
}

/// Carbon registration is process-local; a failed bind never changes the daemon preference.
struct ShortcutRegistration {
    // The last locally applied choice is not the daemon's saved preference.
    private(set) var preference: GlobalHotKey.Preference?
    private(set) var activeBinding: GlobalHotKey.Binding?
    private(set) var conflict: String?

    @discardableResult
    mutating func apply(_ next: GlobalHotKey.Preference, force: Bool = false,
                        bind: (GlobalHotKey.Binding?) -> Bool) -> Bool {
        guard next != preference || force else { return true }
        guard replaceBinding(next.binding, bind: bind) else { return false }
        preference = next
        return true
    }

    private mutating func replaceBinding(_ binding: GlobalHotKey.Binding?, bind: (GlobalHotKey.Binding?) -> Bool) -> Bool {
        let sameChord = activeBinding?.keyCode == binding?.keyCode && activeBinding?.modifiers == binding?.modifiers
        guard sameChord || bind(binding) else {
            conflict = binding.map { "\($0.title) is unavailable. Choose another shortcut." }
            return false
        }
        activeBinding = binding
        conflict = nil
        return true
    }

    mutating func restore(_ previous: Self, bind: (GlobalHotKey.Binding?) -> Bool) {
        if replaceBinding(previous.activeBinding, bind: bind) { self = previous }
    }

    mutating func purge(bind: (GlobalHotKey.Binding?) -> Bool) {
        _ = bind(nil)
        activeBinding = nil
        preference = .default
        conflict = nil
    }
}

struct UpdateState: Decodable, Equatable {
    enum Ownership: String, Decodable { case unmanaged, homebrewManaged = "homebrew_managed", standaloneManaged = "standalone_managed" }
    enum Availability: String, Decodable { case unmanaged, unchecked, current, available, homebrewAvailable = "homebrew_available", confirmationRequired = "confirmation_required" }
    enum Progress: String, Decodable { case idle, checking, installing, verifying, staged, failed }
    let install_ownership: Ownership?, current_version: String, latest_version: String?, release_url: String?
    let state: Availability, major_jump: Bool
    let progress: Progress, error: String?
    let restart_request: String?
}

struct RemotePeer: Decodable, Equatable {
    let hub: String?
    let listener_id: String, scoped_id: String
    let user: String, host_name: String, harness: String
    @OptionalOpaqueString var session_id: String?
    @OptionalProjection var scope_generation: String?
    let display_address: String
    var copy_address: String? = nil
    var directoryCopyAddress: String { copy_address ?? display_address }
    let title: String, about: String
    var custom_title: Bool? = nil
    let cwd: String?, repo: String?, branch: String?
    let is_self_principal: Bool?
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
    var display_title: String? = nil
    var use_app_title: Bool? = nil
    var display_about: String? = nil
}
struct FleetEntry: Codable, Equatable {
    // listener_id identifies the Node; host_id identifies this device on the route.
    let hub: String, listener_id: String, scoped_id: String
    let host_id: String, host_name: String, harness: String, listen_mode: String
    @OptionalOpaqueString var session_id: String?
    var local_binding: LocalBinding? = nil
    var scope_generation: String? = nil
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
    var device_control: DeviceControlStatus? = nil
    var trusted_manager: Bool? = nil
    let attachments: [ChannelAttachment]
    private(set) var last_referenced_at_ms: UInt64?, mru_rank: Int?
    let display_title: String?, use_app_title: Bool?, display_about: String?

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

    func action(_ op: String) -> [String: Any] {
        var action: [String: Any] = ["op":op, "hub":hub, "signal_id":signalID]
        action["seq"] = seq
        return action
    }

    func acknowledgement(expectedRowGeneration: String?) -> [String: Any] {
        var action = action("ack_signals")
        action["expected_row_generation"] = expectedRowGeneration
        return action
    }

    // Neither @ nor : occurs in Hub names. Never parse the opaque suffix.
    var controlID: String {
        let publication = seq.map { "@\($0)" } ?? ""
        return "\(hub)\(publication):" + _signalID.controlComponent
    }
}

struct ActivityItem: Decodable, Equatable {
    let hub: String
    @OpaqueSignalID var signal_id: String
    let seq: Int64?
    var activityIdentity: ActivityIdentity { .init(hub: hub, signalID: signal_id, seq: seq) }

    func historyAction(_ op: String, snapshot: String, request: String? = nil) -> [String: Any] {
        var action = activityIdentity.action(op)
        if outbound == true { action["outbound"] = true }
        action["activity_snapshot"] = snapshot
        action["request_id"] = request
        return action
    }
    let listener_id: String
    let from_user: String
    let from_host_name: String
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
    @OptionalProjection var row_generation: String?
    var can_reply: Bool? = nil
    var display_from_title: String? = nil
    @OptionalProjection var in_reply_to: OpaqueSignalID?
    @OptionalProjection var reply_preview: String?
    @OptionalProjection var target_display_address: String?
    @OptionalProjection var target_scoped_id: String?
    @OptionalProjection var outbound: Bool?

    var unreadAcknowledgement: [String: Any]? {
        guard isUnreadHuman, let row_generation else { return nil }
        return activityIdentity.acknowledgement(expectedRowGeneration: row_generation)
    }
}
struct ChannelFieldItem: Decodable, Equatable {
    let key: String
    let scope: String
    let label: String
    let type: String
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
    var setupGuideUrl: String? { safeHTTPSURL(setup_guide_url)?.absoluteString }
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

    var serviceSaveTitle: String { service_save_label ?? "Save Service" }
}
struct AppSetupItem: Decodable, Equatable {
    let id: String
    let display_name: String
    let tier: String
    let configured: Bool?
    var isConfigured: Bool { configured == true }
    var hasCleanInspection: Bool { isConfigured && (status == "ready" || status == "configured") }
    let needs_reload: Bool?
    let status: String
    let detail: String
    let paths: [String]
    var surfaces: String? = nil
}
struct HostHubSummary: Decodable, Equatable {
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
    var title: String { self == .trusted ? "Trusted (Unfenced)" : "Protected (Fenced)" }
}
struct HubFormProfile: Equatable {
    var name: String
    let url: String, endpoint: String?, auth: HubFormAuthMode, user: String, issuer: String, clientId: String, redirectPort: String
    let trust: HubTrust
    var profileGeneration: String? = nil

    func matches(url: String, endpoint: String?) -> Bool {
        if let own = self.endpoint, let endpoint { return own == endpoint }
        return !self.url.isEmpty && self.url.utf8.elementsEqual(url.utf8)
    }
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
        HubFormProfile(name: name, url: saved_url ?? url, endpoint: saved_url.map { $0.utf8.elementsEqual(url.utf8) } == false ? nil : endpoint,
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
        let exact: Set<String>
        let folded: Set<String>

        func includes(_ name: String) -> Bool {
            exact.contains(name) || folded.contains(name.lowercased())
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

struct ChannelInventoryFailure: Equatable {
    let message: String
    let testRequestID: String?
}

struct SettingsPayload: Decodable, Equatable {
    var apps: [AppSetupItem]
    let settings_hub: String?
    var channels: [ChannelSetupItem]?
    var channel_inventory_error: String? = nil
    @OptionalProjection var channel_inventory_test_request_id: String?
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
    }
    var review: Review?
    let trust: String?, set_default: Bool?
    let url: String?, endpoint: String?, name: String?, resolved_name: String?, authMode: String?, auth_mode: String?
    let user: String?, issuer: String?, oidcIssuer: String?
    let clientId: String?, client_id: String?, oidcClientId: String?
    let redirect_port: InvitePort?, redirectPort: InvitePort?, oidcRedirectPort: InvitePort?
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
}

enum ManagementPolicy: String, Decodable, CaseIterable { case off, ask, allow }
enum ManagementTrustDomain: String, Decodable { case oidcAudience = "oidc_audience", cooperative }
enum ApprovalDecision: String { case deny, approve, trust }

struct SessionGrant: Decodable, Equatable {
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
    var attach: Bool?

    init(action fields: [String: Any]) {
        let command = fields["command"] as? [String: Any] ?? [:]
        hub = fields["hub"] as? String
        action = (command["action"] ?? fields["action"]) as? String
        kind = command["kind"] as? String
        host_id = command["host_id"] as? String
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
        attach = fields["attach"] as? Bool
    }

    func agrees(with submitted: Self) -> Bool {
        // Channel receipts may have been reconstructed by the daemon from the
        // retained slot and channel ID alone. Compare every shared coordinate.
        let coordinates: [KeyPath<Self, String?>] = [\.hub, \.action, \.channel_id, \.harness,
            \.session_id, \.listener_id, \.signal_id, \.scoped_id, \.to, \.in_reply_to, \.scope, \.name, \.original_name,
            \.kind, \.host_id, \.device, \.approval_id]
        return (port == nil || submitted.port == nil || port == submitted.port) &&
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

struct ReceiptEnvelope: Decodable {
    enum ErrorCode: String, Decodable {
        case staleGeneration = "STALE_GENERATION"
        case channelAuthorityMismatch = "CHANNEL_AUTHORITY_MISMATCH"
        case invalidInput = "INVALID_INPUT"
        case resourceLimit = "RESOURCE_LIMIT"
        case controlRevisionConflict = "CONTROL_REVISION_CONFLICT"
    }
    @OptionalProjection var error_code: ErrorCode?
    let op: String
    let request_id: String?
    var source_op: String?
    var hub: String?
    var action: String?
    var operation: String? { operationField ?? source_op ?? action }
    @OptionalProjection private var operationField: String?
    @OptionalProjection var target: ReceiptTarget?
    @OptionalProjection var receipt_authority: ReceiptAuthority?
    @OptionalProjection var origin_authority: ReceiptAuthority?
    @OptionalProjection var settlement: SettlementStatus?
    @OptionalProjection var policy: ManagementPolicy?
    @OptionalProjection var trust_domain: ManagementTrustDomain?
    @OptionalProjection var grants: [SessionGrant]?

    private enum CodingKeys: String, CodingKey {
        case op, request_id, source_op, hub, action, channel, channel_id, scoped_id, display_address, signal_id,
             ok, committed, outcome_unknown, authority_changed, error, error_code, warning, maintenance_warning, target, receipt_authority, origin_authority
        case operationField = "operation"
        case settlement, policy, trust_domain, grants
    }

    init(op: String, request_id: String?, source_op: String? = nil, error: String? = nil) {
        self.op = op; self.request_id = request_id; self.source_op = source_op; self.error = error
    }
    var channel: String?
    var channel_id: String?
    var scoped_id: String?, display_address: String?
    @OptionalProjection var signal_id: String?

    var composerReference: ComposerReference? {
        guard op == "composer_result", request_id?.isEmpty == false, ok == true || committed == true,
              let hub, !hub.isEmpty, let signal_id, !signal_id.isEmpty else { return nil }
        return .init(hub: hub, scopedID: signal_id)
    }
    var ok: Bool?
    var committed: Bool?
    @OptionalProjection var outcome_unknown: Bool?
    var authority_changed: Bool?
    var error: String?
    var warning: String?
    var maintenance_warning: String?

    var advisoryText: String? {
        // composer_result mirrors maintenance_warning into the legacy warning field.
        // Other operations can carry two independent advisories.
        let maintenance = maintenance_warning?.trimmedWhitespace
        if op == "composer_result", let maintenance, !maintenance.isEmpty { return maintenance }
        let warnings = [warning?.trimmedWhitespace, maintenance].compactMap { $0 }.filter { !$0.isEmpty }
        return warnings.isEmpty ? nil : warnings.joined(separator: "\n")
    }
    var channelTestWarning: String? { maintenance_warning ?? warning }
    var failed: Bool { op == "error" || ok == false }
}

@dynamicMemberLookup
struct Frame {
    private let envelope: ReceiptEnvelope
    private let projection: FrameProjection

    subscript<T>(dynamicMember key: KeyPath<ReceiptEnvelope, T>) -> T { envelope[keyPath: key] }
    subscript<T>(dynamicMember key: KeyPath<FrameProjection, T>) -> T { projection[keyPath: key] }

    private typealias Receiver = (ReceiptEnvelope, () -> Frame?) -> Void
    private struct Incoming: Decodable {
        static let receiverKey = CodingUserInfoKey(rawValue: "cito.ui.frameReceiver")!

        init(from decoder: Decoder) throws {
            let receipt = try ReceiptEnvelope(from: decoder)
            let receive = decoder.userInfo[Self.receiverKey] as? Receiver
            // The closure is synchronous: retire correlated controls before reading
            // the projection, using the same parsed JSON and the same receipt keys.
            receive?(receipt) {
                do {
                    let projection = try FrameProjection(from: decoder)
                    #if CITO_HEADLESS_ORACLE
                    FleetWireTrace.observe(receipt, projection)
                    #endif
                    return Frame(envelope: receipt, projection: projection)
                } catch {
                    #if CITO_HEADLESS_ORACLE
                    if FleetWireTrace.enabled { diagnostic("fleet-wire decode failed: \(error)") }
                    #endif
                    return nil
                }
            }
        }
    }

    static func read(_ data: Data, receive: @escaping (ReceiptEnvelope, () -> Frame?) -> Void) throws {
        let decoder = JSONDecoder()
        decoder.userInfo[Incoming.receiverKey] = receive
        _ = try decoder.decode(Incoming.self, from: data)
    }
}

#if CITO_HEADLESS_ORACLE
private struct FleetWireTrace: Encodable {
    static let enabled = Companion.isHeadless &&
        ProcessInfo.processInfo.environment["CITO_UI_FLEET_WIRE_TRACE"] == "1"
    let request_id: String?
    let fleet: [FleetEntry]
    let host_name: HostNameSettings

    static func observe(_ receipt: ReceiptEnvelope, _ projection: FrameProjection) {
        guard enabled, let fleet = projection.fleet, let hostName = projection.settings?.host_name else { return }
        let trace = Self(request_id: receipt.request_id, fleet: fleet, host_name: hostName)
        if let data = try? JSONEncoder().encode(trace) {
            diagnostic("fleet-wire " + String(decoding: data, as: UTF8.self))
        }
    }
}
#endif

struct ComposerReference: Equatable {
    let hub: String
    @OpaqueSignalID var scopedID: String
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

struct FrameProjection: Decodable {
    @OptionalProjection var seq: Int64?
    @OptionalProjection var directory_revision: DirectoryRevision?
    @OptionalProjection var composer_reconcile_only: Bool?
    let reopen_id: String?
    let config: HubInviteConfig?
    let warnings: [String]?
    let warning_kinds: [String: String]?
    let effective_scope: DirectoryCoverage.Scope?
    @OptionalProjection var directory_membership: DirectoryCoverage.Membership?
    let query_outcome: DirectoryCoverage.Outcome?
    let hub_outcomes: [DirectoryCoverage.HubOutcome]?
    let code: String?
    let instruction: String?
    let pairing_command: String?
    let pairing_url: String?
    @OptionalProjection var expires_at_ms: UInt64?
    let detail: String?
    let hubs: [Hub]?
    let listeners: [Listener]?
    let available: [Candidate]?
    let local_candidates: [DirectoryCandidate]?
    let local_candidate_total: Int?
    @OptionalProjection var global_shortcut: GlobalHotKey.Preference?
    let update: UpdateState?
    let fleet: [FleetEntry]?
    let directory_online_count: Int?
    let unread_count: Int?
    @OptionalProjection var approvals_observed_authorities: Set<ChannelAuthority>?
    @OptionalProjection var pending_approvals: [ManagementApproval]?
    @OptionalProjection var recent_approvals: [ManagementApproval]?
    let activity: [ActivityItem]?
    let harnesses: [HarnessMeta]?
    let discovery: [DiscoveryState]?
    let settings: SettingsPayload?
    let peers: [RemotePeer]?
    let matched_count: Int?
    let online_count: Int?
    let query: String?
    let scope: String?
    let harness: String?
    let harness_mode: String?
    let activity_total: Int?
    let activity_has_any: Bool?
    let activity_unread_count: Int?
    let activity_hub: String?
    let activity_filter: String?
    let activity_query: String?
    let activity_snapshot: String?
    @OptionalProjection var activity_offset: UInt64?
    @OptionalProjection var activity_next_offset: UInt64?
    @OptionalProjection var activity_bulk: ProtectedActivityBulk?
    let message: String?
}

/// Main-run-loop authority for short-lived feedback, independent of mounted views.
final class TransientFeedbackStore {
    static let shared = TransientFeedbackStore()

    enum Action { case control, menuCopy, directoryCopy, activityCopy, appCheck, hostPort, channelPair, channelSave }
    struct Key: Hashable {
        let action: Action
        let target: String
        let authority: String

        init(_ action: Action, _ target: String = "", authority: String = "") {
            self.action = action; self.target = target; self.authority = authority
        }
    }
    private struct Entry {
        let until: Date
        var observers: [ObjectIdentifier: () -> Void] = [:]
    }
    private var entries: [Key: Entry] = [:]
    private var timer: Timer?
    var didExpire: ((Set<Action>) -> Void)?

    // The deadline schedules expiry; membership changes only when expiry restores the views.
    func deadline(_ key: Key) -> Date? { entries[key]?.until }
    func contains(_ key: Key) -> Bool { deadline(key) != nil }
    func set(_ key: Key, until: Date?) {
        guard let until, until > Date() else { expire(key); return }
        entries[key] = Entry(until: until, observers: entries[key]?.observers ?? [:])
        schedule()
    }
    func observe(_ key: Key, owner: AnyObject, restore: @escaping () -> Void) {
        entries[key]?.observers[ObjectIdentifier(owner)] = restore
    }
    // The channel summary has a single presentation slot per key.
    func observe(_ key: Key, restore: @escaping () -> Void) {
        observe(key, owner: self, restore: restore)
    }
    func unobserve(_ key: Key, owner: AnyObject) {
        entries[key]?.observers.removeValue(forKey: ObjectIdentifier(owner))
    }
    func expire(_ key: Key) {
        if let entry = entries.removeValue(forKey: key) {
            for restore in entry.observers.values { restore() }
        }
        schedule()
    }
    func deadlines(for action: Action) -> [String: Date] {
        entries.reduce(into: [:]) { result, pair in
            if pair.key.action == action { result[pair.key.target] = pair.value.until }
        }
    }
    private func schedule() {
        let next = entries.values.map(\.until).min()
        if let timer, timer.isValid, timer.fireDate == next { return }
        timer?.invalidate()
        timer = nil
        guard let next else { return }
        let timer = Timer(fire: next, interval: 0, repeats: false) { [weak self] _ in self?.expireDue() }
        timer.tolerance = 0
        self.timer = timer
        RunLoop.main.add(timer, forMode: .common)
        RunLoop.main.add(timer, forMode: .eventTracking)
    }
    private func expireDue() {
        let now = Date()
        let expired = entries.filter { $0.value.until <= now }
        for key in expired.keys { entries.removeValue(forKey: key) }
        for entry in expired.values {
            for restore in entry.observers.values { restore() }
        }
        schedule()
        if !expired.isEmpty { didExpire?(Set(expired.keys.map(\.action))) }
    }
}

struct ChannelUiState: Equatable {
    var editingGateway = false
    var editingPersonal = false
    var manualEntry = false
    var drafts: [String: String] = [:]
    var deliveryModeDraft: ChannelDeliveryMode?
    struct Pairing: Equatable {
        enum Origin: Equatable {
            case requested(String), displayed(String), inventory

            var id: String? {
                switch self {
                case .requested(let id), .displayed(let id): return id
                case .inventory: return nil
                }
            }
        }
        var origin: Origin
        var instruction = ""
        var command: String?
        var url: String?
        var expiresAtMs: UInt64?
    }
    var pairing: Pairing?
    var waitingForPairCode: Bool { if case .requested = pairing?.origin { return true }; return false }
    var pairingInstruction: String { pairing?.instruction ?? "" }
    struct TestResult: Equatable {
        enum Tone { case success, advisory, failure }
        let tone: Tone
        let detail: String
        let requestID: String?
    }
    enum TestEvidence: Equatable {
        case latest(TestResult), previous(TestResult)

        func visible(overWarning: Bool) -> TestResult? {
            switch self {
            case .latest(let result): return result
            case .previous(let result): return overWarning ? nil : result
            }
        }
    }
    var testEvidence: TestEvidence?

    mutating func beginTest() {
        if case .latest(let result) = testEvidence { testEvidence = .previous(result) }
    }

    mutating func resetPersonal(preservePendingPair: Bool = false) {
        editingPersonal = false
        manualEntry = false
        if preservePendingPair { clearPairingInstructions() }
        else { pairing = nil }
    }
    mutating func clearPairingInstructions() {
        if let origin = pairing?.origin, waitingForPairCode { pairing = .init(origin: origin) }
        else { pairing = nil }
    }
}
