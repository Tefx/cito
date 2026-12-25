import Combine
import Foundation

@MainActor
final class SettingsStore: ObservableObject {
    enum Tab: String, CaseIterable { case apps = "Apps", channels = "Channels", hubs = "Hubs & Network", updates = "Updates" }
    enum ChannelScope: String, Hashable { case personal = "user", service = "hub" }
    enum ChannelAction { case save, pair, cancelPair, test, enable(Bool), remove }
    enum FirstSignalStep: Equatable { case setup(String), listen(app: String, hub: String?), test(hub: String) }
    enum Subscription: Equatable {
        case closed, waiting(hub: String, request: String), observing(hub: String), failed(hub: String, message: String)
        var hub: String? {
            switch self {
            case .closed: nil
            case .waiting(let hub, _), .observing(let hub), .failed(let hub, _): hub
            }
        }
    }
    struct SharedInbox: Equatable {
        let hub: String
        let authority: ChannelAuthority
        let node: OpaqueString
        let revision: Int
        let paused: Bool?
        let scope: String?
        let acknowledgeOnDelivery: Bool?
        let canSetScope: Bool
    }
    struct AttachmentReview: Equatable {
        let hub: String
        let authority: ChannelAuthority
        let attachment: ThisMacHuman
    }
    struct ChannelInventory {
        let status: ChannelInventoryStatus
        let channels: [ChannelSetupItem]
        let failure: ChannelInventoryFailure?
    }
    struct InviteReview: Equatable {
        let config: HubInviteConfig
        var revisedName: String?
        var defaultChoice: Bool?
        var trustChoice: HubTrust?
        var name: OpaqueString? {
            (revisedName ?? config.resolved_name ?? config.name).flatMap { $0.isEmpty ? nil : .init(wrappedValue: $0) }
        }
        var canJoin: Bool { name != nil && config.review.map { !$0.revision.isEmpty } == true && config.endpoint?.isEmpty == false }
        var usesInviteToken: Bool { config.review?.has_invite_token == true }
    }
    struct HubField: Hashable { let name: String; let key: String }
    struct ChannelField: Hashable {
        let hub: String
        let channel: String
        let scope: ChannelScope
        let key: String
        var authority: ChannelAuthority? = nil
    }
    private struct OpeningInvite { let raw: String; let request: String }
    struct HubNameProposal: Equatable {
        let name: OpaqueString
        let revised: Bool
    }
    struct HubNameTarget: Equatable {
        @OpaqueString var url: String
        let profile: ControlFence?
        init(_ url: String, original: Hub? = nil) {
            _url = .init(wrappedValue: url)
            profile = original.map { ControlFence($0) }
        }
    }
    private enum HubNamePreview {
        case requesting(HubNameTarget, request: String)
        case resolved(HubNameTarget, proposal: HubNameProposal)
        case saving(HubNameTarget, proposal: HubNameProposal, request: String)
        case unavailable(HubNameTarget)
    }
    private struct ChannelTarget: Hashable { let hub: String; let channel: String }
    private struct ChannelReview {
        let target: ChannelTarget
        let row: ChannelSetupItem
        let fence: ControlFence
    }
    private struct ChannelOperation: Hashable {
        let target: ChannelTarget
        let scope: ChannelScope
    }
    private struct ChannelRequest {
        let id: String
        let operation: ChannelOperation
        let fence: ControlFence
        let failureTitle: String
    }
    private enum GrantStep {
        case review
        case revalidate([SessionGrant])
        case revoke(remaining: ArraySlice<SessionGrant>, confirmed: Int)
    }
    private struct GrantRequest {
        let id: String
        let authority: ChannelAuthority
        let step: GrantStep
    }

    weak var app: AppStore?
    @Published private(set) var tab = Tab.apps
    @Published private(set) var isOpen = false
    @Published private(set) var subscription = Subscription.closed
    @Published private(set) var payload: SettingsPayload?
    @Published private(set) var hostName: HostNameSettings?
    @Published private(set) var channelInventory: ChannelInventory?
    @Published private(set) var invite: InviteReview?
    @Published private(set) var error: String?
    @Published private(set) var portError: String?
    @Published private(set) var pairCode: PairCodeFrame?
    @Published private(set) var channelTest: ChannelTestFrame?
    @Published private(set) var shortcutError: String?
    @Published private(set) var firstSignalApp: String?

    private var inviteInput: OpeningInvite?
    private var submittedInvite: InviteReview?
    @Published private var hubNamePreview: HubNamePreview?
    private var pairRequest: (id: String, review: ChannelReview)?
    private var submittedFields: [String: [AppStore.Editor: AppStore.Draft]] = [:]
    private var channelRequests: [ChannelTarget: ChannelRequest] = [:]
    @Published private var channelFailures: [ChannelOperation: (fence: ControlFence, message: String)] = [:]
    @Published private var grantRequest: GrantRequest?
    private struct CommandRequest {
        let id: String
        let failureOrigin: ControlFence?
    }
    @Published private var commandRequests: [OutboundOp: CommandRequest] = [:]
    private var selectedHub: String?
    private var channelAuthority: ControlFence?
    private var listeners: [Listener] = []
    var bindShortcut: ((GlobalHotKey.Binding?) -> Bool)?
    var shortcutChanging: Bool { commandRequests[.setGlobalShortcut] != nil }
    var hubSavePending: Bool { commandRequests[.setupSaveHub] != nil }

    var hubs: [Hub] { payload?.hubs ?? app?.hubs ?? [] }
    var apps: [AppSetupItem] { payload?.apps ?? [] }
    var selectedChannelHub: String? { subscription.hub ?? selectedHub ?? app?.defaultHub?.name }
    var remoteMCP: [(hub: String, url: String)] { hubs.compactMap { hub in hub.advertisedMCPURL.map { (hub.name, $0) } } }
    var updateOwnership: UpdateState.Ownership { app?.update?.install_ownership ?? .unmanaged }
    var liveHost: HostHubSummary? { payload?.host_hub }
    var sharingPending: Bool { commandRequests[.setHostHub] != nil }
    var shortcut: GlobalHotKey.Preference { app?.shortcut ?? .default }
    var firstSignalStep: FirstSignalStep? {
        guard let row = apps.first(where: { $0.id == firstSignalApp }) else { return nil }
        if !row.hasCleanInspection { return .setup(row.display_name) }
        let local = hubs.first { $0.enabled && $0.is_builtin == true }
        if let local, local.readiness == .connected, listeners.contains(where: { $0.hub == local.name && $0.harness == row.id }) {
            return .test(hub: local.name)
        }
        return .listen(app: row.display_name, hub: local?.name)
    }

    func startFirstSignalGuide(app id: String) {
        guard apps.contains(where: { $0.id == id }) else { return }
        firstSignalApp = id
    }

    func open(tab: Tab? = nil, hub: String? = nil) {
        if let tab { self.tab = tab }
        isOpen = true
        if let name = hub ?? selectedHub ?? app?.defaultHub?.name, subscription.hub != name || subscription == .closed {
            selectChannelHub(name)
        }
    }

    func close() {
        guard isOpen else { return }
        if case .waiting(_, let request) = subscription { app?.retire(request) }
        clearHubNamePreview()
        isOpen = false
        subscription = .closed
        channelAuthority = nil
        channelInventory = nil
        channelFailures.removeAll()
        pairCode = nil
        channelTest = nil
        app?.emit(.init(.closeSettings))
    }

    func selectChannelHub(_ name: String) {
        guard isOpen, let app, let hub = app.hub(name) else { return }
        if case .waiting(_, let request) = subscription { app.retire(request) }
        selectedHub = name
        channelFailures.removeAll()
        channelAuthority = .init(hub)
        channelInventory = nil
        pairCode = nil
        channelTest = nil
        if let id = app.submit(.init(.openSettings, fields: ["hub": name])) {
            subscription = .waiting(hub: name, request: id)
        }
    }

    func applySnapshot(_ snapshot: StateFrame.Snapshot) {
        listeners = snapshot.listeners
        guard isOpen, let app else { return }
        if let selected = subscription.hub, let hub = app.hub(selected) {
            if let before = channelAuthority, !before.sharesProfileAuthority(with: .init(hub)) { selectChannelHub(selected) }
        } else if let name = app.defaultHub?.name { selectChannelHub(name) }
        else {
            subscription = .closed
            channelAuthority = nil
            channelInventory = nil
        }
    }

    func apply(_ payload: SettingsPayload, receipt: ReceiptEnvelope) {
        if case .waiting(let name, let id) = subscription, receipt.operation == OutboundOp.openSettings.rawValue {
            guard receipt.request_id == id, receipt.hub == name, payload.settings_hub == name else { return }
            subscription = .observing(hub: name)
        } else if receipt.operation == OutboundOp.openSettings.rawValue, receipt.request_id != nil { return }
        self.payload = payload
        if let hostName = payload.host_name { self.hostName = hostName }
        if receipt.operation == OutboundOp.setHostHub.rawValue && receipt.committed == true { portError = payload.host_hub.action_error }
        guard case .observing(let name) = subscription, payload.settings_hub == name,
              let hub = app?.hub(name), channelAuthority?.sharesProfileAuthority(with: .init(hub)) == true else { return }
        let status = payload.channel_inventory_status ?? (payload.channels == nil ? .unfetched : .current)
        channelInventory = .init(status: status, channels: payload.channels ?? [], failure: payload.inventoryFailure)
    }

    func applyFailedPortReadback(_ payload: SettingsPayload) {
        // An unsuccessful Apply can report a live listener and a separate error.
        // Retain the live listener on a failed/unavailable readback.
        if let liveHost, liveHost.running, !payload.host_hub.running { return }
        self.payload = payload
    }

    func applyHostName(_ name: HostNameSettings) { hostName = name }

    func settle(_ result: ReceiptTracker.Settlement, resolvedHubName: String?) {
        if let submitted = submittedFields.removeValue(forKey: result.requestID), result.outcome == .committed {
            for (editor, draft) in submitted { app?.commit(editor, submitted: draft) }
        }
        if let request = channelRequests.values.first(where: { $0.id == result.requestID }) {
            channelRequests[request.operation.target] = nil
            if result.outcome != .accepted && result.outcome != .committed,
               channelReview(request.operation.target)?.fence == request.fence {
                let detail = result.receipt?.error ?? "The daemon did not confirm the action. Refresh before trying again."
                channelFailures[request.operation] = (request.fence, "\(request.failureTitle) \(detail)")
            }
        }
        settleGrants(result)
        let command = commandRequests[result.op]
        let ownsCommand = command?.id == result.requestID
        if ownsCommand { commandRequests[result.op] = nil }
        if case .waiting(let hub, let id) = subscription, id == result.requestID {
            subscription = .failed(hub: hub, message: result.receipt?.error ?? "Could not load this Hub’s Settings. Retry to refresh.")
        }
        if pairRequest?.id == result.requestID {
            pairRequest = nil
            pairCode = nil
        }
        if case .requesting(let target, let request) = hubNamePreview, request == result.requestID {
            hubNamePreview = .unavailable(target)
        }
        if inviteInput?.request == result.requestID, result.outcome != .accepted {
            inviteInput = nil
            invite = nil
            error = result.receipt?.error ?? "Could not review this invite."
        }
        if result.op == .setupSaveHub, ownsCommand {
            // Only a correlated, explicitly uncommitted refusal can replace
            // the name reviewed for this request. Never retry automatically.
            let revised = result.outcome == .failed && result.receipt?.committed == false
                ? resolvedHubName.flatMap { $0.isEmpty ? nil : $0 } : nil
            if case .saving(let target, let proposal, let request) = hubNamePreview, request == result.requestID {
                if let revised, !proposal.name.wrappedValue.utf8.elementsEqual(revised.utf8) {
                    hubNamePreview = .resolved(target, proposal: .init(name: .init(wrappedValue: revised), revised: true))
                } else if result.outcome == .committed || result.outcome == .accepted {
                    hubNamePreview = .resolved(target, proposal: proposal)
                } else { hubNamePreview = .unavailable(target) }
            }
            if let submittedInvite, invite == submittedInvite {
                if let revised { invite?.revisedName = revised }
                else { inviteInput = nil; invite = nil }
            }
            submittedInvite = nil
        }
        guard ownsCommand, result.outcome != .accepted && result.outcome != .committed else { return }
        if let origin = command?.failureOrigin {
            guard let hub = app?.hub(origin.hub), origin.sharesProfileAuthority(with: ControlFence(hub)) else { return }
        }
        let message = result.receipt?.error ?? "The daemon did not confirm the action. Refresh before trying again."
        if result.op == .setHostHub { portError = message }
        else if result.op == .setGlobalShortcut {
            _ = bindShortcut?(shortcut.binding)
            shortcutError = message
        }
        else { error = message }
    }

    func configureApp(_ row: AppSetupItem, remove: Bool = false) {
        guard apps.contains(where: { $0.id == row.id }) else { return }
        send(.init(remove ? .setupRemoveApp : .setupApply, fields: ["harness": row.id]))
    }

    func setShortcut(_ preference: GlobalHotKey.Preference) {
        guard app?.draftEditFenceActive == false, !shortcutChanging else { return }
        let previous = shortcut
        if let bindShortcut, !bindShortcut(preference.binding) { shortcutRegistrationFailed(); return }
        shortcutError = nil
        if send(.init(.setGlobalShortcut, fields: ["global_shortcut": preference.wireValue])) == nil {
            _ = bindShortcut?(previous.binding)
        }
    }

    func shortcutRegistrationFailed() { shortcutError = "This keyboard shortcut is not available. The previous shortcut remains active." }

    func setLaunchAtLogin(_ enabled: Bool) { send(.init(.setLaunchAtLogin, fields: ["enabled": enabled])) }
    func checkForUpdates() { send(.init(.checkForUpdates)) }
    func install(_ candidate: UpdateCandidate, confirmedMajor: Bool) {
        guard app?.candidate == candidate, updateOwnership == .standaloneManaged, !candidate.homebrew,
              !candidate.major || confirmedMajor else { return }
        send(.init(.installUpdate, fields: ["version": candidate.version, "confirm_major": confirmedMajor]))
    }

    var sharedInbox: SharedInbox? {
        guard let name = selectedChannelHub, let hub = app?.hub(name), hub.readiness == .connected,
              let authority = hub.action_authority, let node = hub.human_listener_id, !node.isEmpty,
              let revision = hub.human_control_revision else { return nil }
        return .init(hub: name, authority: authority, node: .init(wrappedValue: node), revision: revision,
                     paused: hub.human_paused, scope: hub.human_scope, acknowledgeOnDelivery: hub.human_ack_on_delivery,
                     canSetScope: hub.human_can_set_scope == true)
    }

    func updateInbox(_ displayed: SharedInbox, paused: Bool? = nil, scope: String? = nil, ackOnDelivery: Bool? = nil) {
        guard sharedInbox == displayed, scope == nil || displayed.canSetScope else { return }
        var fields: [String: Any] = ["hub": displayed.hub, "expected_authority": displayed.authority.wireValue,
                                    "expected_control_revision": displayed.revision, "expected_node_id": displayed.node.wrappedValue]
        fields["principal_id"] = displayed.authority.principal_id
        fields["paused"] = paused
        fields["scope"] = scope
        fields["ack_on_delivery"] = ackOnDelivery
        send(.init(.humanInboxUpdate, fields: fields), fence: { [weak self] in
            guard let self, sharedInbox == displayed, let hub = app?.hub(displayed.hub) else { return nil }
            return .init(hub, target: .init(node: displayed.node, controlRevision: Int64(displayed.revision)))
        })
    }

    var thisMacAttachment: AttachmentReview? {
        guard let name = selectedChannelHub, let hub = app?.hub(name), let a = hub.this_mac_human,
              let stamp = hub.action_authority else { return nil }
        return .init(hub: name, authority: stamp, attachment: a)
    }

    func setThisMacAttachment(_ reviewed: AttachmentReview, attach: Bool) {
        guard thisMacAttachment == reviewed, attach ? reviewed.attachment.can_attach : reviewed.attachment.can_detach,
              let app, !app.draftEditFenceActive else { return }
        let apply: () -> Void = { [weak self] in
            let review = reviewed.attachment.binding.map(OutboundRequest.BindingReview.binding) ?? .absent
            self?.send(.setHumanDevice(hub: reviewed.hub, attach: attach, authority: reviewed.authority, binding: review), fence: { [weak self] in
                guard let self, thisMacAttachment == reviewed, let hub = self.app?.hub(reviewed.hub) else { return nil }
                return .init(hub, target: .init(binding: reviewed.attachment.binding.map(ControlFence.Target.Binding.present) ?? .absent))
            })
        }
        if attach { apply(); return }
        app.enqueue(.init(surface: .settings, title: "Detach This Mac?", detail: "Stops delivery on this Mac without pausing the Shared Inbox or changing personal destinations.",
                          acceptTitle: "Detach This Mac", defaultAction: .cancel, destructive: true,
                          isCurrent: { [weak self] in self?.thisMacAttachment == reviewed },
                          complete: { if $0 { apply() } }))
    }

    func canReviewGrants(_ hub: Hub) -> Bool {
        guard let authority = hub.action_authority else { return false }
        return grantRequest == nil && app?.draftEditFenceActive == false && grantFence(authority) != nil
    }

    func reviewGrants(_ hub: Hub) {
        guard canReviewGrants(hub), let authority = hub.action_authority else { return }
        sendGrantStep(.review, authority: authority)
    }

    private func grantFence(_ authority: ChannelAuthority) -> ControlFence? {
        guard isOpen, authority.instance != nil, let name = authority.hub, let hub = app?.hub(name), hub.readiness == .connected,
              hub.can_manage_trust == true, hub.action_authority == authority else { return nil }
        return ControlFence(hub)
    }

    private func sendGrantStep(_ step: GrantStep, authority: ChannelAuthority) {
        guard let hub = authority.hub else { return }
        var fields: [String: Any] = ["hub": hub, "expected_authority": authority.wireValue]
        if case .revoke(let remaining, _) = step {
            guard let grant = remaining.first else { return }
            fields["revoke_grant_id"] = grant.grant_id
        }
        if app?.draftEditFenceActive == false,
           let id = app?.submit(.init(.sessionGrants, fields: fields), fence: { [weak self] in self?.grantFence(authority) }) {
            grantRequest = .init(id: id, authority: authority, step: step)
        } else if isOpen {
            app?.notice("Grant action not sent", "The Hub or account changed, or Settings is busy. Review the grant list again.")
        }
    }

    private func settleGrants(_ result: ReceiptTracker.Settlement) {
        guard let request = grantRequest, request.id == result.requestID else { return }
        grantRequest = nil
        let authority = request.authority
        guard isOpen, let app, let hub = authority.hub else { return }
        switch request.step {
        case .review, .revalidate:
            guard result.outcome == .accepted, grantFence(authority) != nil,
                  let entries = result.receipt?.grants,
                  Set(entries.map(\.grant_id)).count == entries.count,
                  entries.allSatisfy({ !$0.grant_id.isEmpty }) else {
                app.notice("Could not review grants", result.receipt?.error ?? "Refresh the Hub and try again.")
                return
            }
            let grants = entries.sorted { $0.grant_id < $1.grant_id }
            if case .revalidate(let reviewed) = request.step {
                guard grants == reviewed else {
                    app.notice("Grant list changed", "No revocations were sent. Review the current grants before continuing.")
                    return
                }
                sendGrantStep(.revoke(remaining: grants[...], confirmed: 0), authority: authority)
            } else if grants.isEmpty {
                app.notice("No active grants", "There are no active manager grants on \(hub).")
            } else {
                let list = grants.map { grant in
                    let session = singleLineDisplayText(grant.listener_id)
                    return grant.host_id.map { "\(session) · \(singleLineDisplayText($0))" } ?? session
                }.joined(separator: "\n")
                app.enqueue(.init(surface: .settings, title: "Revoke reviewed manager grants?",
                                  detail: "Hub: \(hub)\nOnly these \(grants.count) reviewed grants will be revoked:\n\n\(list)",
                                  acceptTitle: "Revoke All", defaultAction: .cancel, destructive: true,
                                  isCurrent: { [weak self] in self?.grantFence(authority) != nil && self?.grantRequest == nil },
                                  complete: { [weak self] accepted in
                    if accepted { self?.sendGrantStep(.revalidate(grants), authority: authority) }
                }))
            }
        case .revoke(let remaining, let confirmed):
            guard result.outcome == .committed, grantFence(authority) != nil,
                  let grants = result.receipt?.grants, let current = remaining.first,
                  !grants.contains(where: { $0.grant_id == current.grant_id }) else {
                app.notice("Revocation incomplete", "\(confirmed) revocations were confirmed. \(result.receipt?.error ?? "Refresh the grant list before retrying.")")
                return
            }
            let pending = remaining.dropFirst()
            guard Set(grants).isSuperset(of: pending) else {
                app.notice("Grant list changed", "\(confirmed + 1) revocations were confirmed. Review the remaining grants before continuing.")
                return
            }
            if pending.isEmpty {
                app.notice("Reviewed grants revoked", "\(confirmed + 1) reviewed grants are no longer active on \(hub).")
            } else {
                sendGrantStep(.revoke(remaining: pending, confirmed: confirmed + 1), authority: authority)
            }
        }
    }

    func channelFailure(_ row: ChannelSetupItem, scope: ChannelScope) -> String? {
        guard let hub = selectedChannelHub else { return nil }
        let target = ChannelTarget(hub: hub, channel: row.id)
        guard let failure = channelFailures[.init(target: target, scope: scope)],
              channelReview(target)?.fence == failure.fence else { return nil }
        return failure.message
    }

    func channels(_ scope: ChannelScope) -> [ChannelSetupItem] {
        (channelInventory?.channels ?? []).filter { row in
            switch scope {
            case .personal: row.can_edit_personal == true || row.fields.contains { $0.scope == scope.rawValue } || row.pairing_supported
            case .service: row.hub_provided || row.has_hub_service == true || row.can_configure_hub == true
            }
        }
    }

    func channelField(_ displayed: ChannelSetupItem, scope: ChannelScope, key: String) -> ChannelField? {
        guard let hub = selectedChannelHub, let live = channelReview(.init(hub: hub, channel: displayed.id)),
              sameChannel(displayed, live.row) else { return nil }
        return .init(hub: hub, channel: displayed.id, scope: scope, key: key, authority: displayed.channel_authority?.logicalIdentity)
    }

    func editChannel(_ key: ChannelField, text: String, original: String) {
        guard let live = channelReview(.init(hub: key.hub, channel: key.channel)),
              key.authority == live.row.channel_authority?.logicalIdentity else { return }
        app?.edit(.settingsChannelField(key), text: text, original: original)
    }

    func actOnChannel(_ intent: ChannelAction, scope: ChannelScope, displayed: ChannelSetupItem,
                      values: [String: String] = [:], inboundMode: String? = nil) {
        guard let app, !app.draftEditFenceActive, let name = selectedChannelHub,
              let review = channelReview(.init(hub: name, channel: displayed.id)), sameChannel(displayed, review.row),
              channelRequests[review.target] == nil else { return }
        let row = review.row
        var fields: [String: Any] = ["hub": name, "channel_id": row.id]
        fields["expected_authority"] = row.channel_authority?.wireValue
        fields["expected_channel_binding"] = row.channel_binding_revision
        fields["expected_service_identity"] = row.service_identity
        let approvedKeys = Set(row.fields.filter { $0.scope == scope.rawValue }.map(\.key))
        let filtered = values.filter { approvedKeys.contains($0.key) }
        let owner = row.channel_authority?.logicalIdentity
        for (editor, draft) in app.drafts {
            guard case .settingsChannelField(let key) = editor, key.hub == name, key.channel == row.id, key.scope == scope,
                  draft.dirty, key.authority != owner, filtered[key.key].map(OpaqueString.init(wrappedValue:)) == draft.text else { continue }
            var currentKey = key
            currentKey.authority = owner
            guard app.drafts[.settingsChannelField(currentKey)]?.text == draft.text else {
                error = "The Hub account changed. Re-enter this destination or service configuration for the current account."
                return
            }
        }
        let op: OutboundOp
        switch (scope, intent) {
        case (.personal, .save) where row.can_edit_personal == true:
            op = .channelSave; fields["values"] = filtered
        case (.service, .save) where row.can_configure_hub == true:
            op = .saveHubService; fields["scope"] = "hub"; fields["values"] = filtered
            if row.supports_outbound_only == true, let inboundMode, ["primary", "outbound_only"].contains(inboundMode) { fields["inbound_mode"] = inboundMode }
        case (.personal, .pair) where row.can_pair == true: op = .channelPair
        case (.personal, .cancelPair): op = .channelCancelPair
        case (.personal, .test) where row.can_test == true: op = .channelTest; fields["values"] = filtered
        case (.personal, .enable(let enabled)) where row.configured && row.can_edit_personal == true:
            op = .channelToggle; fields["enabled"] = enabled
        case (.personal, .remove) where row.can_unpair == true:
            op = .channelUnpair; fields["reset_user"] = true; fields["expected_service_identity"] = row.service_identity as Any? ?? NSNull()
        case (.service, .remove) where row.can_clear_hub == true:
            op = .disconnectHumanChannel; fields["reset_hub"] = true; fields["expected_service_identity"] = row.service_identity as Any? ?? NSNull()
            fields["expected_service_config_generation"] = row.service_config_generation
        default: return
        }
        let request = OutboundRequest(op, fields: fields)
        let operation = ChannelOperation(target: review.target, scope: scope)
        let failureTitle: String = switch intent {
        case .save: scope == .personal ? "Could not save destination." : "Could not save Hub service."
        case .pair: "Could not start pairing."
        case .cancelPair: "Could not cancel pairing."
        case .test: "Could not send test."
        case .enable(let enabled): enabled ? "Could not enable destination." : "Could not disable destination."
        case .remove: scope == .personal ? "Could not remove destination." : "Could not clear Hub service."
        }
        let fence: () -> ControlFence? = { [weak self] in self?.channelReview(review.target)?.fence }
        let perform: () -> Void = { [weak self] in
            guard let self, let app = self.app, !app.draftEditFenceActive,
                  fence() == review.fence, channelRequests[review.target] == nil else { return }
            guard let id = app.submit(request, fence: fence) else {
                channelFailures[operation] = (review.fence, "\(failureTitle) The action was not sent.")
                return
            }
            channelFailures[operation] = nil
            channelRequests[review.target] = .init(id: id, operation: operation, fence: review.fence, failureTitle: failureTitle)
            if op == .channelPair { pairRequest = (id, review) }
            if op == .channelSave || op == .saveHubService {
                submittedFields[id] = app.drafts.filter { editor, draft in
                    guard case .settingsChannelField(let key) = editor else { return false }
                    return key.hub == name && key.channel == row.id && key.scope == scope && key.authority == owner &&
                        filtered[key.key].map(OpaqueString.init(wrappedValue:)) == draft.text
                }
            }
        }
        if case .remove = intent {
            let personal = scope == .personal
            let title = personal ? "Remove personal destination?" : "Clear Hub service?"
            app.enqueue(.init(surface: .settings, title: title,
                              detail: personal ? "The shared service and other accounts will not change." : "The shared service stops for everyone on this Hub. Personal bindings are kept.",
                              acceptTitle: personal ? "Remove Destination" : "Clear Service", defaultAction: .cancel, destructive: true,
                              isCurrent: { fence() == review.fence }, complete: { if $0 { perform() } }))
        } else { perform() }
    }

    private func sameChannel(_ a: ChannelSetupItem, _ b: ChannelSetupItem) -> Bool {
        a.channel_authority == b.channel_authority && a.channel_binding_revision == b.channel_binding_revision &&
            a.service_identity == b.service_identity && a.service_config_generation == b.service_config_generation
    }

    private func channelReview(_ target: ChannelTarget) -> ChannelReview? {
        guard case .observing(let selected) = subscription, selected == target.hub,
              channelInventory?.status == .current, let hub = app?.hub(selected), hub.readiness == .connected,
              let row = channelInventory?.channels.first(where: { $0.id == target.channel }),
              row.channel_authority == hub.action_authority else { return nil }
        let coordinates = ControlFence.Target(channel: .init(wrappedValue: row.id), service: row.service_identity.map(OpaqueString.init(wrappedValue:)),
                                              serviceGeneration: row.service_config_generation.map(OpaqueString.init(wrappedValue:)),
                                              bindingRevision: row.channel_binding_revision.map(OpaqueString.init(wrappedValue:)))
        return .init(target: target, row: row, fence: .init(hub, target: coordinates))
    }

    func applyPairCode(_ code: PairCodeFrame, receipt: ReceiptEnvelope) {
        guard let pairRequest, pairRequest.id == receipt.request_id, !receipt.failed, receipt.authority_changed != true,
              receipt.agreesWithChannel(pairRequest.review.target.channel),
              channelReview(pairRequest.review.target)?.fence == pairRequest.review.fence else { return }
        pairCode = code
    }

    func applyTestResult(_ result: ChannelTestFrame, receipt: ReceiptEnvelope) {
        guard let id = receipt.request_id, channelRequests.values.contains(where: { $0.id == id }) else { return }
        channelTest = result
    }

    func canDisableOrRemove(_ hub: Hub) -> Bool {
        hubs.contains { $0.name == hub.name && ControlFence($0) == ControlFence(hub) } &&
            (!hub.enabled || hubs.contains { $0.enabled && $0.name != hub.name })
    }

    func setHubEnabled(_ hub: Hub, enabled: Bool) {
        guard hub.enabled != enabled, enabled || canDisableOrRemove(hub) else { return }
        profileAction(.setupToggleHub, hub, fields: ["enabled": enabled])
    }

    func removeHub(_ hub: Hub) {
        guard let app, hub.is_builtin != true, canDisableOrRemove(hub) else { return }
        app.enqueue(.init(surface: .settings, title: "Remove \(hub.name)?", detail: "Remove this Hub profile from Cito.",
                          acceptTitle: "Remove Hub", defaultAction: .cancel, destructive: true,
                          isCurrent: { [weak self] in self?.canDisableOrRemove(hub) == true },
                          complete: { [weak self] in if $0 { self?.profileAction(.setupRemoveHub, hub) } }))
    }

    func setDefaultHub(_ hub: Hub) { if hub.enabled && !hub.is_default { profileAction(.setupSetDefaultHub, hub) } }
    func moveHub(_ hub: Hub, up: Bool) { profileAction(.setupReorderHub, hub, fields: ["direction": up ? "up" : "down"]) }
    func accessHub(_ hub: Hub, action: HubReadiness.Recovery) {
        guard let verb = action.hubAction else { return }
        let origin = ControlFence(hub)
        // The Settings payload can outlive a visit. Authenticate only against
        // the live Hub, including when Directory opens Settings before dispatch.
        guard let live = app?.hub(hub.name), ControlFence(live) == origin else {
            error = "\(hub.name) changed. Review its current profile before trying again."
            return
        }
        var fields: [String: Any] = ["hub": live.name, "action": verb]
        fields["expected_profile_generation"] = live.profile_generation
        // Sign-in may replace the account on success. Scope only its failure.
        send(.init(.hubAction, fields: fields), failureOrigin: origin)
    }

    private func profileAction(_ op: OutboundOp, _ hub: Hub, fields: [String: Any] = [:]) {
        guard hubs.contains(where: { $0.name == hub.name && ControlFence($0) == ControlFence(hub) && $0.enabled == hub.enabled }) else { return }
        var fields = fields
        fields["hub"] = hub.name
        fields["expected_profile_generation"] = hub.profile_generation
        send(.init(op, fields: fields))
    }

    func editHub(_ key: HubField, text: String, original: String) {
        guard let app else { return }
        if key.key == "url" {
            let previous = app.drafts[.settingsHubField(key)]?.text.wrappedValue ?? original
            if !HubFormProfile.sameDestination(previous.trimmedWhitespace, text.trimmedWhitespace) {
                app.discard(.settingsHubField(.init(name: key.name, key: "trust")))
            }
        }
        app.edit(.settingsHubField(key), text: text, original: original)
    }

    struct PromptGuardChoice {
        let trust: HubTrust
        @OpaqueString var url: String

        var fields: [String: String] { ["trust": trust.rawValue, "trust_url": url] }
    }

    private func editedPromptGuard(original: Hub?, url: String) -> PromptGuardChoice? {
        let name = original?.name ?? ""
        guard let drafts = app?.drafts,
              let draft = drafts[.settingsHubField(.init(name: name, key: "trust"))] else { return nil }
        let edited = drafts[.settingsHubField(.init(name: name, key: "url"))]?.text.wrappedValue
        guard HubFormProfile.sameDestination((edited ?? original?.formProfile.url ?? "").trimmedWhitespace, url) else { return nil }
        return .init(trust: HubTrust(projected: draft.text.wrappedValue), url: url)
    }

    func promptGuard(original: Hub?, url: String) -> HubTrust {
        if let choice = editedPromptGuard(original: original, url: url) { return choice.trust }
        guard let profile = original?.formProfile, profile.matches(url: url, endpoint: nil) else { return .untrusted }
        return profile.trust
    }

    @discardableResult
    func saveHub(original: Hub?, name: String, url: String, auth: HubFormAuthMode, reviewedName: OpaqueString? = nil,
                 promptGuard: PromptGuardChoice? = nil, user: String? = nil, token: String? = nil, tokenURL: String? = nil,
                 issuer: String? = nil, clientID: String? = nil, redirectPort: Int? = nil) -> Bool {
        guard let app, original.map({ row in hubs.contains { $0.name == row.name && ControlFence($0) == ControlFence(row) } }) != false else { return false }
        let authoredURL = url.trimmedWhitespace
        let explicitName = name.trimmedWhitespace
        let target = HubNameTarget(authoredURL, original: original)
        var fields: [String: Any] = ["name_explicit": !explicitName.isEmpty]
        if let original, original.is_builtin == true {
            guard explicitName == original.name, promptGuard == nil else { return false }
        } else {
            guard Self.validInviteURL(authoredURL) else { return false }
            // Without an explicit Edit choice, the daemon decides whether saved trust applies.
            let choice = promptGuard ?? editedPromptGuard(original: original, url: authoredURL)
            if let reviewed = choice ?? (original == nil ? .init(trust: .untrusted, url: authoredURL) : nil) {
                guard reviewed.url.utf8.elementsEqual(authoredURL.utf8) else { return false }
                fields.merge(reviewed.fields) { _, new in new }
            }
        }
        let proposal: HubNameProposal?
        if explicitName.isEmpty {
            guard case .resolved(let reviewed, let current) = hubNamePreview, reviewed == target, reviewedName == current.name else { return false }
            if original != nil { fields["reset_name"] = true }
            fields["expected_name"] = current.name.wrappedValue
            proposal = current
        } else {
            fields["name"] = explicitName
            proposal = nil
        }
        if original?.is_builtin != true, original?.formProfile.url.utf8.elementsEqual(authoredURL.utf8) != true { fields["url"] = authoredURL }
        if let original {
            fields["edit"] = true; fields["original_name"] = original.name
            fields["expected_profile_generation"] = original.profile_generation
            if original.is_builtin != true { fields["expected_url"] = original.formProfile.url }
        }
        if auth != .auto, original?.is_builtin != true { fields["auth_mode"] = auth.rawValue }
        if original?.is_builtin == true {
            if let user = user?.trimmedWhitespace, user != original?.formProfile.user {
                fields["user"] = user.isEmpty ? NSNull() : user
            }
        } else { fields["user"] = user }
        if auth == .token, let token, !token.trimmedWhitespace.isEmpty {
            guard tokenURL?.utf8.elementsEqual(authoredURL.utf8) == true else {
                error = "Re-enter the token for the current Hub URL. Tokens are not transferred between destinations."
                return false
            }
            fields["token"] = token
            fields["token_url"] = authoredURL
        }
        if auth == .oidc {
            fields["issuer"] = issuer; fields["client_id"] = clientID; fields["redirect_port"] = redirectPort
        }
        guard let id = send(.init(.setupSaveHub, fields: fields)) else { return false }
        if let proposal { hubNamePreview = .saving(target, proposal: proposal, request: id) }
        submittedFields[id] = app.drafts.filter { editor, _ in
            guard case .settingsHubField(let key) = editor else { return false }
            return key.name == (original?.name ?? "")
        }
        return true
    }

    func previewHubName(for target: HubNameTarget) {
        clearHubNamePreview()
        guard let app, !app.draftEditFenceActive, Self.validInviteURL(target.url) else { return }
        var fields: [String: Any] = ["invite": target.url, "parse_only": true]
        fields["original_name"] = target.profile?.hub
        guard let id = app.submit(.init(.pasteHubInvite, fields: fields)) else { return }
        hubNamePreview = .requesting(target, request: id)
    }

    func clearHubNamePreview() {
        let previous = hubNamePreview
        hubNamePreview = nil
        if case .requesting(_, let request) = previous { app?.retire(request) }
    }

    func hubNameProposal(for target: HubNameTarget) -> HubNameProposal? {
        switch hubNamePreview {
        case .resolved(let reviewed, let proposal), .saving(let reviewed, let proposal, _):
            reviewed == target ? proposal : nil
        default: nil
        }
    }

    func hubNamePreviewUnavailable(for target: HubNameTarget) -> Bool {
        if case .unavailable(let reviewed) = hubNamePreview { return reviewed == target }
        return false
    }

    func reviewInvite(_ pasted: String) {
        guard let app, !app.draftEditFenceActive, !app.drafts.contains(where: { editor, draft in
            if case .settingsHubField = editor { return draft.dirty }
            return false
        }) else { return }
        if let inviteInput { app.retire(inviteInput.request) }
        inviteInput = nil
        invite = nil
        let input = pasted.trimmedWhitespace
        let raw: String
        if Self.validInviteURL(input), let data = try? JSONEncoder().encode(["url": input]) {
            raw = String(decoding: data, as: UTF8.self)
        } else if input.hasPrefix("cito setup ") || input.hasPrefix("{") { raw = input }
        else { error = "The clipboard does not contain a Hub invite or HTTP(S) URL."; return }
        if let id = app.submit(.init(.pasteHubInvite, fields: ["invite": raw, "parse_only": true])) {
            inviteInput = .init(raw: raw, request: id)
            error = nil
        }
    }

    static func validInviteURL(_ raw: String) -> Bool {
        guard !raw.contains(where: \.isWhitespace), !raw.contains("\\"), let url = URL(string: raw),
              let scheme = url.scheme?.lowercased(), ["http", "https"].contains(scheme), url.host?.isEmpty == false,
              url.user == nil, url.password == nil, url.query == nil, url.fragment == nil else { return false }
        return url.port.map { (1...65535).contains($0) } ?? true
    }

    func applyInvite(_ config: HubInviteConfig, request: String?) {
        guard let request else { return }
        if case .requesting(let target, let expected) = hubNamePreview, request == expected {
            if let name = config.resolved_name, !name.isEmpty {
                hubNamePreview = .resolved(target, proposal: .init(name: .init(wrappedValue: name), revised: false))
            } else { hubNamePreview = .unavailable(target) }
        } else if inviteInput?.request == request {
            invite = .init(config: config)
        }
    }

    var joinTrust: HubTrust {
        get {
            guard let invite else { return .untrusted }
            if let choice = invite.trustChoice { return choice }
            // Only a locally configured profile can supply an inherited guard.
            guard invite.config.review?.rejoin == true, let url = invite.config.url,
                  let profile = hubs.first(where: { $0.name == invite.config.name })?.formProfile,
                  profile.matches(url: url, endpoint: invite.config.endpoint) else { return .untrusted }
            return profile.trust
        }
        set {
            guard !hubSavePending, app?.draftEditFenceActive == false, invite?.canJoin == true else { return }
            invite?.trustChoice = newValue
        }
    }

    var joinDefault: Bool {
        get {
            guard let invite, invite.config.review?.enabled == true else { return false }
            if let choice = invite.defaultChoice { return choice }
            return (invite.config.set_default ?? true) && !hubs.contains { $0.enabled && $0.is_default && $0.is_builtin != true }
        }
        set {
            guard !hubSavePending, app?.draftEditFenceActive == false, invite?.config.review?.enabled == true else { return }
            invite?.defaultChoice = newValue
        }
    }

    @discardableResult
    func joinInvite(_ displayed: InviteReview, editedURL: String? = nil) -> Bool {
        guard displayed == invite, displayed.canJoin, let raw = inviteInput?.raw,
              let review = displayed.config.review, let name = displayed.name else { return false }
        if let editedURL, displayed.config.url?.utf8.elementsEqual(editedURL.utf8) != true {
            guard Self.validInviteURL(editedURL) else { error = "Enter a valid Hub URL before reviewing again."; return false }
            // A different spelling may select a different endpoint. Review it
            // without carrying the source invite or any credentials forward.
            reviewInvite(editedURL)
            return false
        }
        let intent: [String: Any] = ["invite": raw, "revision": review.revision, "changes": [String: String]()]
        let choice = joinDefault
        var fields: [String: Any] = ["reviewed_invite": intent, "expected_name": name.wrappedValue, "set_default": choice]
        if let trust = displayed.trustChoice, let url = displayed.config.url ?? displayed.config.endpoint {
            fields.merge(PromptGuardChoice(trust: trust, url: url).fields) { _, new in new }
        }
        guard send(.init(.setupSaveHub, fields: fields)) != nil else { return false }
        // A name-only revision must not recompute the reviewed choice from a later snapshot.
        invite?.defaultChoice = choice
        submittedInvite = invite
        return true
    }

    func editHostName(_ name: String) {
        app?.edit(.settingsHostName, text: name, original: hostName?.configured ?? "")
    }

    func applyHostName() {
        guard let draft = app?.drafts[.settingsHostName], draft.dirty, hostName?.env_override == false else { return }
        if let id = send(.init(.setHostName, fields: ["host_name": draft.text.wrappedValue])) {
            submittedFields[id] = [.settingsHostName: draft]
        }
    }

    func editHostPort(_ port: String) { app?.edit(.settingsHostPort, text: port, original: liveHost.map { String($0.port) } ?? "") }

    func applyHostPort() {
        guard let draft = app?.drafts[.settingsHostPort], draft.dirty else { return }
        guard let port = Int(draft.text.wrappedValue), (1...65535).contains(port) else { portError = "Use a port between 1 and 65535."; return }
        if let id = send(.init(.setHostHub, fields: ["port": port])) {
            portError = nil
            submittedFields[id] = [.settingsHostPort: draft]
        }
    }

    func setHostTrust(_ trust: HubTrust, from reviewed: HostHubSummary) {
        guard liveHost == reviewed, HubTrust(projected: reviewed.trust) != trust else { return }
        send(.init(.setHostHub, fields: ["target": "trust", "trust": trust.rawValue]))
    }

    func setHostAccess(_ access: HostHubSummary.Access, from reviewed: HostHubSummary) {
        guard liveHost == reviewed, reviewed.access != access else { return }
        send(.init(.setHostHub, fields: ["auth_mode": access.rawValue]))
    }

    func setHostSharing(_ enabled: Bool, from reviewed: HostHubSummary) {
        guard liveHost == reviewed, reviewed.enabled != enabled else { return }
        send(.init(.setHostHub, fields: ["enabled": enabled]))
    }

    @discardableResult
    private func send(_ action: OutboundRequest, fence: (() -> ControlFence?)? = nil, failureOrigin: ControlFence? = nil) -> String? {
        guard let app, !app.draftEditFenceActive, commandRequests[action.op] == nil,
              let id = app.submit(action, fence: fence) else { return nil }
        commandRequests[action.op] = .init(id: id, failureOrigin: failureOrigin)
        error = nil
        return id
    }
}
