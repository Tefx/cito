import Combine
import Foundation

enum AppPresentationState: Equatable {
    case unconfigured, checking, healthy, reloadNeeded, repairNeeded

    var primaryActionTitle: String? {
        switch self {
        case .unconfigured: "Set Up"
        case .repairNeeded: "Repair"
        default: nil
        }
    }

    var showsActionsMenu: Bool { self == .healthy || self == .reloadNeeded || self == .repairNeeded }
    var health: SurfaceHealth {
        switch self {
        case .unconfigured: .neutral
        case .checking: .pending
        case .healthy: .healthy
        case .reloadNeeded, .repairNeeded: .attention
        }
    }

    init(_ row: AppSetupItem, checking: Bool = false) {
        if checking || row.status == "checking" { self = .checking }
        else if row.status == "error" || row.status == "repair_needed" { self = .repairNeeded }
        else if row.installed == false { self = .unconfigured }
        else if !row.isConfigured { self = .unconfigured }
        else if row.needs_reload == true { self = .reloadNeeded }
        else { self = .healthy }
    }
}

enum PersonalChannelState: Equatable {
    case unpaired, reusableAvailable, pairing, editing, connected, paused, attention

    init(_ row: ChannelSetupItem, editing: Bool = false, pairing: Bool = false) {
        if pairing || row.pairing_code != nil || row.status == "pairing_pending" { self = .pairing }
        else if editing { self = .editing }
        else if row.error_origin != nil || (row.configured && row.warning == true) { self = .attention }
        else if row.configured { self = row.enabled && row.inbox_paused != true ? .connected : .paused }
        else { self = row.reusable_binding == nil ? .unpaired : .reusableAvailable }
    }
}

enum HubServicePresentationState: Equatable {
    case unconfigured, summary(changeTitle: String), editing

    static func setupTitle(_ row: ChannelSetupItem) -> String { row.service_save_label ?? "Set Up Service…" }

    init(_ row: ChannelSetupItem, editing: Bool = false) {
        if editing { self = .editing }
        // `has_hub_service` describes the plugin's schema, not a configured service.
        else if row.hub_ready ?? row.hub_provided {
            self = .summary(changeTitle: row.service_change_label ?? "Manage Service…")
        } else { self = .unconfigured }
    }
}

@MainActor
final class SettingsStore: ObservableObject {
    enum Tab: String, CaseIterable { case apps = "Apps", channels = "Channels", hubs = "Hubs & Network", updates = "Updates" }
    enum ChannelScope: String, Hashable { case personal = "user", service = "hub" }
    enum ChannelAction: Equatable { case save, linkReusable, pair, cancelPair, test, enable(Bool), remove }
    enum DiagnosticSheet: Hashable { case hubEditor, hubInvite, updates, channel(ChannelTarget, ChannelScope) }
    struct DiagnosticOwner: Equatable {
        let tab: Tab
        let sheet: DiagnosticSheet?
        fileprivate let visit = UUID()
    }
    struct Diagnostic: Equatable {
        enum Kind { case error, status }
        let owner: DiagnosticOwner
        let operation: OutboundOp
        let kind: Kind
        let message: String
    }
    enum FirstSignalStep: Equatable { case setup(String), listen(app: String, hub: String?), test(hub: String) }
    struct GettingStartedStep: Identifiable, Equatable {
        enum ID { case connectApp, listen, sendOrJoin }
        let id: ID
        let title: String
        let complete: Bool
    }
    struct HubManagementRequest: Equatable, Identifiable {
        let id = UUID()
        let hub: String
    }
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
        let deliverySummary: String
    }
    struct AttachmentReview: Equatable {
        let hub: String
        let authority: ChannelAuthority
        let attachment: ThisMacHuman
    }
    struct ChannelInventory: Equatable {
        let status: ChannelInventoryStatus
        let channels: [ChannelSetupItem]
        let failure: ChannelInventoryFailure?
    }
    struct InviteReview: Equatable {
        fileprivate let requestID: String
        let config: HubInviteConfig
        var revisedName: String?
        var defaultChoice: Bool?
        var trustChoice: HubTrust?
        var autoListenChoice: Bool?
        // The immutable review owns both the destination and this local credential.
        fileprivate enum TokenReview: Equatable { case checking(String), ready(String) }
        fileprivate var tokenReview: TokenReview?
        fileprivate(set) var token = ""
        var showsTokenField: Bool { config.access == .token && !usesInviteToken }
        var canKeepToken: Bool { isRejoin && config.review?.has_saved_token == true }
        fileprivate var revision: String? {
            if !showsTokenField || (canKeepToken && token.isEmpty) { return config.review?.revision }
            if case .ready(let revision) = tokenReview { return revision }
            return nil
        }
        fileprivate func intent(_ raw: String) -> [String: Any] {
            var fields: [String: Any] = ["invite": raw, "changes": [String: String]()]
            fields["revision"] = revision ?? config.review?.revision
            if showsTokenField, !token.isEmpty {
                fields["changes"] = ["token": token]
                fields["token_url"] = config.url ?? config.endpoint
            }
            return fields
        }
        var name: OpaqueString? {
            let candidate: String?
            if let revisedName { candidate = revisedName }
            else if let resolved = config.resolved_name { candidate = resolved }
            else { candidate = config.name }
            return candidate.flatMap { $0.isEmpty ? nil : .init(wrappedValue: $0) }
        }
        var canJoin: Bool { name != nil && config.review.map { !$0.revision.isEmpty } == true && config.endpoint?.isEmpty == false }
        var usesInviteToken: Bool { config.review?.has_invite_token == true }
        var isRejoin: Bool { config.review?.rejoin == true }
    }
    struct HubField: Hashable { let name: String; let key: String }
    struct ChannelField: Hashable {
        let hub: String
        let channel: String
        let scope: ChannelScope
        let key: String
        var authority: ChannelAuthority? = nil
    }
    private struct OpeningInvite { let raw: String; let request: String; let diagnosticOwner: DiagnosticOwner }
    struct HubNameProposal: Equatable {
        let name: OpaqueString
        let revised: Bool
        let access: HubFormAuthMode
    }
    struct HubNameTarget: Equatable {
        @OpaqueString var url: String
        let profile: ControlFence?
        let addAccess: HubFormAuthMode?
        init(_ url: String, original: Hub? = nil, auth: HubFormAuthMode = .auto) {
            _url = .init(wrappedValue: url)
            profile = original.map { ControlFence($0) }
            addAccess = original == nil ? auth : nil
        }
    }
    private enum HubNamePreview {
        case requesting(HubNameTarget, request: String)
        case resolved(HubNameTarget, proposal: HubNameProposal)
        case saving(HubNameTarget, proposal: HubNameProposal, request: String)
        case unavailable(HubNameTarget)
    }
    struct ChannelTarget: Hashable { let hub: String; let channel: String }
    struct ChannelTestResult: Equatable {
        let detail: String?
        let warning: String?
    }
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
        let action: ChannelAction
        let wireOp: OutboundOp
        let fence: ControlFence
        let diagnosticOwner: DiagnosticOwner
        let failureTitle: String
        var awaitsReadback = false
    }
    private struct ChannelReadback<Value> {
        let fence: ControlFence
        let value: Value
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
    @Published private(set) var diagnosticOwner = DiagnosticOwner(tab: .apps, sheet: nil)
    @Published private var diagnostics: [Diagnostic] = []
    private enum FirstSignalGuide: Equatable { case eligible, dismissed, presented(String) }
    @Published private var firstSignalGuide = FirstSignalGuide.eligible
    var activeFirstSignalGuideApp: String? {
        if case .presented(let id) = firstSignalGuide { return id }
        return nil
    }
    private var observedUnconfiguredApps = Set<String>()
    @Published private var gettingStartedDismissed = false
    @Published private var observedSend = false
    private static let gettingStartedKey = "gettingStartedDismissed"
    @Published private(set) var hubManagementRequest: HubManagementRequest?
    private struct InviteExportIntent {
        let hub: String
        let mode: String
        let includesToken: Bool
    }
    private var inviteExportIntent: InviteExportIntent?

    @Published private var inviteInput: OpeningInvite?
    var inviteReviewPending: Bool { inviteInput != nil && invite == nil }
    private var submittedInvite: InviteReview?
    @Published private var hubNamePreview: HubNamePreview?
    @Published private var manualListenChoice: (target: HubNameTarget, access: HubFormAuthMode, enabled: Bool)?
    private var submittedFields: [String: [AppStore.Editor: AppStore.Draft]] = [:]
    @Published private var channelRequests: [ChannelTarget: ChannelRequest] = [:]
    @Published private var testReadbacks: [ChannelTarget: ChannelReadback<ChannelTestResult>] = [:]
    @Published private var pairReadbacks: [ChannelTarget: ChannelReadback<PairCodeFrame>] = [:]
    var pendingActionByChannel: [ChannelTarget: ChannelAction] {
        channelRequests.filter { isCurrentChannelAuthority($0.key, fence: $0.value.fence) }.mapValues(\.action)
    }
    var testResultByChannel: [ChannelTarget: ChannelTestResult] { channelReadbacks(testReadbacks) }
    var pairCodeByChannel: [ChannelTarget: PairCodeFrame] { channelReadbacks(pairReadbacks) }
    @Published private var channelFailures: [ChannelOperation: (fence: ControlFence, message: String)] = [:]
    @Published private var grantRequest: GrantRequest?
    private struct CommandRequest {
        let id: String
        let failureOrigin: ControlFence?
        let diagnosticOwner: DiagnosticOwner
        let appID: String?
    }
    @Published private var commandRequests: [OutboundOp: CommandRequest] = [:]
    private var selectedHub: String?
    private var scrollOrigins: [Tab: CGPoint] = [:]

    func scrollOrigin(for tab: Tab) -> CGPoint? { scrollOrigins[tab] }
    func recordScrollOrigin(_ origin: CGPoint, for tab: Tab) { scrollOrigins[tab] = origin }
    private var channelAuthority: ControlFence?
    @Published private var listeners: [Listener] = []
    var copyFeedback: CopyFeedback? { app?.copyFeedback }
    var bindShortcut: ((GlobalHotKey.Binding?) -> Bool)?
    var shortcutChanging: Bool { commandRequests[.setGlobalShortcut] != nil }
    var hubSavePending: Bool { commandRequests[.setupSaveHub] != nil }

    var hubs: [Hub] { payload?.hubs ?? app?.hubs ?? [] }
    var apps: [AppSetupItem] { payload?.apps ?? [] }
    var selectedChannelHub: String? {
        if let hub = subscription.hub { return hub }
        if let selectedHub { return selectedHub }
        return app?.defaultHub?.name
    }
    func tabIsHealthy(_ tab: Tab) -> Bool { tabHealth(tab) == .healthy }

    func tabHealth(_ tab: Tab) -> SurfaceHealth {
        func aggregate(_ states: [SurfaceHealth]) -> SurfaceHealth {
            if states.contains(.attention) { return .attention }
            if states.contains(.pending) { return .pending }
            return states.contains(.healthy) ? .healthy : .neutral
        }
        switch tab {
        case .apps: return aggregate(apps.map { appPresentationState($0).health })
        case .channels:
            if case .failed = subscription { return .attention }
            if case .waiting = subscription { return .pending }
            if channelInventory?.status == .error { return .attention }
            guard channelInventory?.status == .current else { return .neutral }
            let personal: [SurfaceHealth] = channels(.personal).map { row in
                if channelFailure(row, scope: .personal) != nil { return .attention }
                switch personalChannelState(row) {
                case .attention: return .attention
                case .connected: return .healthy
                case .pairing: return .pending
                default: return .neutral
                }
            }
            let services: [SurfaceHealth] = channels(.service).map { row in
                if row.error_origin == "hub" || channelFailure(row, scope: .service) != nil { return .attention }
                if case .summary = hubServicePresentationState(row) { return .healthy }
                return .neutral
            }
            return aggregate(personal + services + [sharedInbox?.paused == false ? .healthy : .neutral])
        case .hubs:
            if liveHost?.error != nil || liveHost?.action_error != nil { return .attention }
            return aggregate(hubs.map(\.connectionHealth))
        case .updates: return updateRecovery == nil ? .neutral : .attention
        }
    }

    var remoteMCP: [(hub: String, url: String)] { hubs.compactMap { hub in hub.advertisedMCPURL.map { (hub.name, $0) } } }
    var updateOwnership: UpdateState.Ownership { app?.update?.install_ownership ?? .unmanaged }
    var liveHost: HostHubSummary? { payload?.host_hub }
    var sharingPending: Bool { commandRequests[.setHostHub] != nil }
    var shortcut: GlobalHotKey.Preference { app?.shortcut ?? .default }
    var inspectedConfiguredAppCount: Int? {
        guard let rows = payload?.apps, rows.allSatisfy(\.hasDefinitiveInspection) else { return nil }
        return rows.filter(\.isKnownConfigured).count
    }

    var firstSignalHub: Hub? {
        let live = app?.hubs ?? []
        let rows = live.isEmpty ? hubs : live
        let preferred = rows.first(where: \.is_default) ?? hubs.first(where: \.is_default)
        if let preferred, rows.contains(preferred), preferred.readiness == .connected { return preferred }
        return rows.first { $0.readiness == .connected } ?? preferred
    }

    var firstSignalStep: FirstSignalStep? {
        guard let row = apps.first(where: { $0.id == activeFirstSignalGuideApp }) else { return nil }
        if !row.hasCleanInspection { return .setup(row.display_name) }
        let hub = firstSignalHub
        if let hub, hub.readiness == .connected, listeners.contains(where: { $0.hub == hub.name && $0.harness == row.id }) {
            return .test(hub: hub.name)
        }
        return .listen(app: row.display_name, hub: hub?.name)
    }

    var gettingStartedSteps: [GettingStartedStep]? {
        guard payload != nil, !gettingStartedDismissed, firstSignalStep == nil else { return nil }
        let live = app?.hubs ?? []
        let eligible = live.filter { $0.enabled && ($0.is_builtin == true || $0.name == app?.defaultHub?.name) }
        let auto = eligible.contains { $0.auto_listen == true }
        let active = listeners.contains { row in
            row.harness != "human" && eligible.contains { $0.name == row.hub && $0.readiness == .connected }
        }
        let remoteConnected = live.contains { $0.readiness == .connected && $0.is_builtin != true && $0.resolvedEndpoint != "local://" }
        let steps: [GettingStartedStep] = [
            .init(id: .connectApp, title: "Connect an agent app", complete: apps.contains(where: \.isKnownConfigured)),
            .init(id: .listen, title: auto ? "Auto-listen is on for This Mac" : active ? "Listening on This Mac" : "Start listening on This Mac",
                  complete: auto || active),
            .init(id: .sendOrJoin, title: "Send a test message or add a Hub", complete: observedSend || remoteConnected),
        ]
        return steps.allSatisfy(\.complete) ? nil : steps
    }

    func loadLocalPreferences(_ preferences: UserDefaults) {
        gettingStartedDismissed = preferences.bool(forKey: Self.gettingStartedKey)
    }

    func dismissGettingStarted() {
        gettingStartedDismissed = true
        app?.localPreferences?.set(true, forKey: Self.gettingStartedKey)
    }

    func observeSentSignal() { if !observedSend { observedSend = true } }

    func observeOutboundActivity(_ page: ActivityPage) {
        if !observedSend, page.activity?.contains(where: { $0.outbound == true && $0.sent_by_me == true }) == true {
            observeSentSignal()
        }
    }

    func appPresentationState(_ row: AppSetupItem) -> AppPresentationState {
        .init(row, checking: commandRequests[.setupApply]?.appID == row.id)
    }

    func openFirstSignalGuide(for id: String) {
        guard apps.contains(where: { $0.id == id }) else { return }
        firstSignalGuide = .presented(id)
    }

    func dismissFirstSignalGuide() {
        firstSignalGuide = .dismissed
    }

    private func observeFirstSignalApps(_ rows: [AppSetupItem]) {
        let ids = Set(rows.map(\.id))
        observedUnconfiguredApps.formIntersection(ids)
        if let activeFirstSignalGuideApp, !ids.contains(activeFirstSignalGuideApp) { dismissFirstSignalGuide() }
        for row in rows {
            switch AppPresentationState(row) {
            case .checking: break // Preserve the last verified pre-image while inspection runs.
            case .unconfigured: observedUnconfiguredApps.insert(row.id)
            case .repairNeeded: observedUnconfiguredApps.remove(row.id)
            case .healthy, .reloadNeeded:
                if observedUnconfiguredApps.remove(row.id) != nil, firstSignalGuide == .eligible {
                    openFirstSignalGuide(for: row.id)
                }
            }
        }
    }

    func tabDiagnostic(in tab: Tab, operation: OutboundOp? = nil) -> Diagnostic? {
        guard diagnosticOwner.tab == tab, diagnosticOwner.sheet == nil else { return nil }
        return diagnostic(for: diagnosticOwner, operation: operation)
    }

    func sheetDiagnostic(for owner: DiagnosticOwner, operation: OutboundOp? = nil) -> Diagnostic? {
        guard owner.sheet != nil else { return nil }
        return diagnostic(for: owner, operation: operation)
    }

    private func diagnostic(for owner: DiagnosticOwner, operation: OutboundOp?) -> Diagnostic? {
        guard diagnosticOwner == owner else { return nil }
        return diagnostics.last { operation == nil || $0.operation == operation }
    }

    @discardableResult
    func openDiagnosticSheet(_ sheet: DiagnosticSheet) -> DiagnosticOwner {
        resetDiagnostics(tab: tab, sheet: sheet)
        return diagnosticOwner
    }

    func dismissDiagnosticSheet(_ owner: DiagnosticOwner) {
        guard diagnosticOwner == owner, owner.sheet != nil else { return }
        if owner.sheet == .hubInvite { clearInviteReview() }
        resetDiagnostics(tab: tab)
    }

    func reportDiagnostic(_ message: String?, operation: OutboundOp, owner: DiagnosticOwner, kind: Diagnostic.Kind = .error) {
        guard diagnosticOwner == owner else { return }
        var next = diagnostics.filter { $0.operation != operation }
        if let message { next.append(.init(owner: owner, operation: operation, kind: kind, message: message)) }
        if diagnostics != next { diagnostics = next }
    }

    private func resetDiagnostics(tab: Tab, sheet: DiagnosticSheet? = nil) {
        diagnosticOwner = .init(tab: tab, sheet: sheet)
        diagnostics.removeAll()
        channelFailures.removeAll()
    }

    func open(tab: Tab? = nil, hub: String? = nil) {
        app?.noteExplicitNavigation()
        if let tab, self.tab != tab {
            self.tab = tab
            resetDiagnostics(tab: tab)
        }
        if !isOpen { isOpen = true }
        let preferredHub: String?
        if let hub { preferredHub = hub }
        else if let selectedHub { preferredHub = selectedHub }
        else { preferredHub = app?.defaultHub?.name }
        if let name = preferredHub, subscription.hub != name || subscription == .closed {
            selectChannelHub(name)
        }
    }

    func close() {
        guard isOpen else { return }
        if case .waiting(_, let request) = subscription { app?.retire(request) }
        clearHubNamePreview()
        clearInviteReview()
        hubManagementRequest = nil
        isOpen = false
        subscription = .closed
        channelAuthority = nil
        channelInventory = nil
        resetDiagnostics(tab: tab)
        pairReadbacks.removeAll()
        testReadbacks.removeAll()
        app?.emit(.init(.closeSettings))
    }

    func selectChannelHub(_ name: String) {
        guard isOpen, let app, let hub = app.hub(name) else { return }
        if case .waiting(_, let request) = subscription { app.retire(request) }
        let authority = ControlFence(hub)
        if selectedHub != name || channelAuthority?.sharesProfileAuthority(with: authority) != true {
            channelInventory = nil
        } else if let cached = channelInventory {
            channelInventory = .init(status: .stale, channels: cached.channels, failure: nil)
        }
        selectedHub = name
        channelFailures.removeAll()
        channelAuthority = authority
        if let id = app.submit(.init(.openSettings, fields: ["hub": name])) {
            subscription = .waiting(hub: name, request: id)
        } else {
            subscription = .failed(hub: name, message: "Could not request Settings. Retry to refresh.")
        }
    }

    func applySnapshot(_ snapshot: StateFrame.Snapshot) {
        if snapshot.has_sent_signal == true { observeSentSignal() }
        if listeners != snapshot.listeners { listeners = snapshot.listeners }
        let obsolete = channelRequests.compactMap { target, request in
            request.awaitsReadback && !isCurrentChannelAuthority(target, fence: request.fence) ? target : nil
        }
        for target in obsolete { channelRequests[target] = nil }
        guard isOpen, let app else { return }
        let staleTests = testReadbacks.compactMap { key, entry in isCurrentChannelAuthority(key, fence: entry.fence) ? nil : key }
        let stalePairs = pairReadbacks.compactMap { key, entry in isCurrentChannelAuthority(key, fence: entry.fence) ? nil : key }
        for key in staleTests { testReadbacks[key] = nil }
        for key in stalePairs { pairReadbacks[key] = nil }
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
        if self.payload?.apps != payload.apps { observeFirstSignalApps(payload.apps) }
        if self.payload != payload { self.payload = payload }
        if let hostName = payload.host_name { applyHostName(hostName) }
        if receipt.operation == OutboundOp.setHostHub.rawValue, receipt.committed == true,
           let command = commandRequests[.setHostHub], command.id == receipt.request_id {
            reportDiagnostic(payload.host_hub.action_error, operation: .setHostHub, owner: command.diagnosticOwner)
        }
        guard case .observing(let name) = subscription, payload.settings_hub == name,
              let hub = app?.hub(name), channelAuthority?.sharesProfileAuthority(with: .init(hub)) == true else { return }
        let status = payload.channel_inventory_status ?? (payload.channels == nil ? .unfetched : .current)
        let channels = status == .current ? payload.channels ?? [] : channelInventory?.channels ?? payload.channels ?? []
        let next = ChannelInventory(status: status, channels: channels, failure: payload.inventoryFailure)
        if channelInventory != next { channelInventory = next }
        if status == .current {
            let readBack = channelRequests.compactMap { target, request in target.hub == name && request.awaitsReadback ? target : nil }
            for target in readBack { channelRequests[target] = nil }
            let staleTests = testReadbacks.keys.filter { $0.hub == name && channelReview($0)?.fence != testReadbacks[$0]?.fence }
            let stalePairs = pairReadbacks.keys.filter { $0.hub == name && channelReview($0)?.fence != pairReadbacks[$0]?.fence }
            for key in staleTests { testReadbacks[key] = nil }
            for key in stalePairs { pairReadbacks[key] = nil }
        }
    }

    func applyFailedPortReadback(_ payload: SettingsPayload) {
        // An unsuccessful Apply can report a live listener and a separate error.
        // Retain the live listener on a failed/unavailable readback.
        if let liveHost, liveHost.running, !payload.host_hub.running { return }
        self.payload = payload
    }

    func applyHostName(_ name: HostNameSettings) { if hostName != name { hostName = name } }

    func settle(_ result: ReceiptTracker.Settlement, resolvedHubName: String?) {
        if let submitted = submittedFields.removeValue(forKey: result.requestID), result.outcome == .committed {
            for (editor, draft) in submitted { app?.commit(editor, submitted: draft) }
        }
        if var request = channelRequests.values.first(where: { $0.id == result.requestID }) {
            let target = request.operation.target
            if request.action == .save, result.outcome == .committed, target.hub == selectedChannelHub,
               channelInventory?.status != .current, isCurrentChannelAuthority(target, fence: request.fence) {
                // The save settled, but the editor has no authoritative
                // readback yet. Keep its progress until this Hub is current.
                request.awaitsReadback = true
                channelRequests[target] = request
            } else { channelRequests[target] = nil }
            if result.outcome != .accepted && result.outcome != .committed,
               isCurrentChannelAuthority(target, fence: request.fence) {
                let detail = result.receipt?.error ?? "The daemon did not confirm the action. Refresh before trying again."
                reportChannelFailure("\(request.failureTitle) \(detail)", operation: request.operation,
                                     wireOp: request.wireOp, fence: request.fence, owner: request.diagnosticOwner)
            }
        }
        settleGrants(result)
        let command = commandRequests[result.op]
        let ownsCommand = command?.id == result.requestID
        if ownsCommand {
            commandRequests[result.op] = nil
            if result.op == .exportHubInvite { inviteExportIntent = nil }
        }
        if case .waiting(let hub, let id) = subscription, id == result.requestID {
            subscription = .failed(hub: hub, message: result.receipt?.error ?? "Could not load this Hub’s Settings. Retry to refresh.")
        }
        if case .requesting(let target, let request) = hubNamePreview, request == result.requestID {
            hubNamePreview = .unavailable(target)
        }
        if case .checking(let request) = invite?.tokenReview, request == result.requestID {
            invite?.tokenReview = nil
            reportDiagnostic(result.receipt?.error ?? "Could not review this token. Re-enter it or review the invite again.",
                             operation: .pasteHubInvite, owner: diagnosticOwner)
        }
        if let opening = inviteInput, opening.request == result.requestID, result.outcome != .accepted {
            inviteInput = nil
            invite = nil
            reportDiagnostic(result.receipt?.error ?? "Could not review this invite.", operation: .pasteHubInvite, owner: opening.diagnosticOwner)
        }
        if result.op == .setupSaveHub, ownsCommand {
            // Only a correlated, explicitly uncommitted refusal can replace
            // the name reviewed for this request. Never retry automatically.
            let revised = result.outcome == .failed && result.receipt?.committed == false
                ? resolvedHubName.flatMap { $0.isEmpty ? nil : $0 } : nil
            if case .saving(let target, let proposal, let request) = hubNamePreview, request == result.requestID {
                if let revised, !proposal.name.wrappedValue.utf8.elementsEqual(revised.utf8) {
                    hubNamePreview = .resolved(target, proposal: .init(name: .init(wrappedValue: revised), revised: true, access: proposal.access))
                } else if result.outcome == .committed || result.outcome == .accepted {
                    hubNamePreview = .resolved(target, proposal: proposal)
                } else {
                    hubNamePreview = .unavailable(target)
                    if result.receipt?.error_code == .staleGeneration { manualListenChoice = nil }
                }
            }
            if let submittedInvite, invite == submittedInvite {
                if let revised { invite?.revisedName = revised }
                else { inviteInput = nil; invite = nil }
            }
            submittedInvite = nil
        }
        guard ownsCommand, let command, result.outcome != .accepted && result.outcome != .committed else { return }
        if let origin = command.failureOrigin {
            guard let hub = app?.hub(origin.hub), origin.sharesProfileAuthority(with: ControlFence(hub)) else { return }
        }
        let message = result.receipt?.error ?? "The daemon did not confirm the action. Refresh before trying again."
        if result.op == .setGlobalShortcut { _ = bindShortcut?(shortcut.binding) }
        reportDiagnostic(message, operation: result.op, owner: command.diagnosticOwner)
    }

    func configureApp(_ row: AppSetupItem, remove: Bool = false) {
        guard apps.contains(where: { $0.id == row.id }) else { return }
        send(.init(remove ? .setupRemoveApp : .setupApply, fields: ["harness": row.id]), appID: row.id)
    }

    func setShortcut(_ preference: GlobalHotKey.Preference) {
        guard app?.draftEditFenceActive == false, !shortcutChanging else { return }
        let previous = shortcut
        if let bindShortcut, !bindShortcut(preference.binding) { shortcutRegistrationFailed(); return }
        if send(.init(.setGlobalShortcut, fields: ["global_shortcut": preference.wireValue])) == nil {
            _ = bindShortcut?(previous.binding)
        }
    }

    func shortcutRegistrationFailed() {
        reportDiagnostic("This keyboard shortcut is not available. The previous shortcut remains active.",
                         operation: .setGlobalShortcut, owner: diagnosticOwner)
    }

    func setLaunchAtLogin(_ enabled: Bool) { send(.init(.setLaunchAtLogin, fields: ["enabled": enabled])) }
    var updateRecovery: AppStore.UpdateFailure? {
        if let diagnostic = sheetDiagnostic(for: diagnosticOwner), diagnostic.owner.sheet == .updates, diagnostic.kind == .error {
            if diagnostic.operation == .checkForUpdates { return .check }
            if diagnostic.operation == .installUpdate { return .install }
        }
        return app?.updateFailure
    }
    var updateCommandPending: Bool { commandRequests[.checkForUpdates] != nil || commandRequests[.installUpdate] != nil }
    func checkForUpdates() {
        guard !updateCommandPending, send(.init(.checkForUpdates)) != nil else { return }
        reportDiagnostic(nil, operation: .installUpdate, owner: diagnosticOwner)
    }
    func install(_ candidate: UpdateCandidate, confirmedMajor: Bool) {
        guard !updateCommandPending, app?.candidate == candidate, updateOwnership == .standaloneManaged, !candidate.homebrew,
              !candidate.major || confirmedMajor else { return }
        if send(.init(.installUpdate, fields: ["version": candidate.version, "confirm_major": confirmedMajor])) != nil {
            reportDiagnostic(nil, operation: .checkForUpdates, owner: diagnosticOwner)
        }
    }

    var sharedInbox: SharedInbox? { selectedChannelHub.flatMap { sharedInbox(for: $0) } }

    func sharedInbox(for name: String) -> SharedInbox? {
        guard let hub = app?.hub(name), hub.readiness == .connected,
              let authority = hub.action_authority, let node = hub.human_listener_id, !node.isEmpty,
              let revision = hub.human_control_revision else { return nil }
        let summary: String
        if hub.human_paused == true { summary = "Delivery is paused for this Inbox and its linked destinations." }
        else if selectedChannelHub == name, channelInventory?.status == .current, let channels = channelInventory?.channels {
            let count = channels.filter { $0.configured && $0.enabled }.count
            summary = count == 0 ? "Receives messages on this Hub. No external destinations are enabled."
                : "Receives messages on this Hub and delivers to \(count) external \(count == 1 ? "destination" : "destinations")."
        } else { summary = "Receives messages on this Hub. External delivery status is not confirmed." }
        return .init(hub: name, authority: authority, node: .init(wrappedValue: node), revision: revision,
                     paused: hub.human_paused, scope: hub.human_scope, acknowledgeOnDelivery: hub.human_ack_on_delivery,
                     canSetScope: hub.human_can_set_scope == true, deliverySummary: summary)
    }

    func managedInbox(for hub: Hub) -> SharedInbox? {
        let accessFields: Set<String> = ["url", "auth", "user", "token", "issuer", "clientID", "port"]
        guard let app, let live = app.hub(hub.name), live.canSetInboxVisibility,
              ControlFence(live) == ControlFence(hub), !hubSavePending, !app.draftEditFenceActive,
              !accessFields.contains(where: { app.drafts[.settingsHubField(.init(name: hub.name, key: $0))]?.dirty == true }) else { return nil }
        return sharedInbox(for: hub.name)
    }

    func updateManagedInbox(for hub: Hub, scope: SessionVisibility) {
        guard let inbox = managedInbox(for: hub) else { return }
        updateInbox(inbox, scope: scope.rawValue)
    }

    @discardableResult
    func updateInbox(_ displayed: SharedInbox, paused: Bool? = nil, scope: String? = nil, ackOnDelivery: Bool? = nil) -> String? {
        guard let current = sharedInbox(for: displayed.hub), current.authority == displayed.authority, current.node == displayed.node,
              current.revision == displayed.revision, scope == nil ||
                  (current.canSetScope && SessionVisibility(rawValue: scope ?? "") != nil && current.scope != scope) else { return nil }
        var fields: [String: Any] = ["hub": displayed.hub, "expected_authority": displayed.authority.wireValue,
                                    "expected_control_revision": displayed.revision, "expected_node_id": displayed.node.wrappedValue]
        fields["principal_id"] = displayed.authority.principal_id
        fields["paused"] = paused
        fields["scope"] = scope
        fields["ack_on_delivery"] = ackOnDelivery
        return send(.init(.humanInboxUpdate, fields: fields), fence: { [weak self] in
            guard let self, let current = sharedInbox(for: displayed.hub), current.authority == displayed.authority,
                  current.node == displayed.node, current.revision == displayed.revision, let hub = app?.hub(displayed.hub) else { return nil }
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

    func channelTarget(_ row: ChannelSetupItem) -> ChannelTarget? {
        selectedChannelHub.map { .init(hub: $0, channel: row.id) }
    }

    func personalChannelState(_ row: ChannelSetupItem, editing: Bool = false) -> PersonalChannelState {
        guard let target = channelTarget(row), let review = channelReview(target), sameChannel(row, review.row) else {
            return .init(row, editing: editing)
        }
        let request = channelRequests[target]
        let pairing = (request?.action == .pair && request?.fence == review.fence) || pairReadbacks[target]?.fence == review.fence
        return .init(row, editing: editing, pairing: pairing)
    }

    func hubServicePresentationState(_ row: ChannelSetupItem, editing: Bool = false) -> HubServicePresentationState {
        .init(row, editing: editing)
    }

    private func isCurrentChannelAuthority(_ target: ChannelTarget, fence: ControlFence) -> Bool {
        guard let hub = app?.hub(target.hub) else { return false }
        return ControlFence(hub, target: fence.target) == fence
    }

    private func channelReadbacks<Value>(_ records: [ChannelTarget: ChannelReadback<Value>]) -> [ChannelTarget: Value] {
        records.filter { target, entry in
            isCurrentChannelAuthority(target, fence: entry.fence) &&
                (target.hub != selectedChannelHub || channelReview(target)?.fence == entry.fence)
        }.mapValues(\.value)
    }

    private func reportChannelFailure(_ message: String, operation: ChannelOperation, wireOp: OutboundOp,
                                      fence: ControlFence, owner: DiagnosticOwner) {
        guard diagnosticOwner == owner else { return }
        if case .channel(operation.target, operation.scope) = owner.sheet {
            reportDiagnostic(message, operation: wireOp, owner: owner)
        } else if owner.sheet == nil {
            channelFailures[operation] = (fence, message)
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
            case .personal: row.reusable_binding != nil || row.can_edit_personal == true || row.fields.contains { $0.scope == scope.rawValue } || row.pairing_supported
            case .service: row.hub_provided || row.has_hub_service == true || row.can_configure_hub == true ||
                (row.hub_ready == true && row.supports_outbound_only == true)
            }
        }
    }

    // Editor identity is local and remains bound to the cached account while
    // inventory is stale. Commands still require a current channelReview.
    func channelField(_ displayed: ChannelSetupItem, scope: ChannelScope, key: String) -> ChannelField? {
        guard let target = channelTarget(displayed), let hub = app?.hub(target.hub),
              channelAuthority?.sharesProfileAuthority(with: ControlFence(hub)) == true,
              let cached = channelInventory?.channels.first(where: { $0.id == target.channel }),
              cached.channel_authority?.logicalIdentity == displayed.channel_authority?.logicalIdentity else { return nil }
        return .init(hub: target.hub, channel: displayed.id, scope: scope, key: key, authority: displayed.channel_authority?.logicalIdentity)
    }

    func channelActionsAvailable(_ displayed: ChannelSetupItem) -> Bool {
        guard let target = channelTarget(displayed), let live = channelReview(target) else { return false }
        return sameChannel(displayed, live.row) && channelRequests[target] == nil && app?.draftEditFenceActive == false
    }

    func editChannel(_ key: ChannelField, text: String, original: String) {
        guard let live = channelReview(.init(hub: key.hub, channel: key.channel)),
              key.authority == live.row.channel_authority?.logicalIdentity else { return }
        app?.edit(.settingsChannelField(key), text: text, original: original)
    }

    func linkReusableBinding(_ displayed: ChannelSetupItem) { actOnChannel(.linkReusable, scope: .personal, displayed: displayed) }

    func actOnChannel(_ intent: ChannelAction, scope: ChannelScope, displayed: ChannelSetupItem,
                      values: [String: String] = [:], inboundMode: String? = nil) {
        guard let app, !app.draftEditFenceActive, let name = selectedChannelHub,
              let review = channelReview(.init(hub: name, channel: displayed.id)), sameChannel(displayed, review.row),
              channelRequests[review.target] == nil else { return }
        let row = review.row
        let diagnosticOrigin = diagnosticOwner
        let operation = ChannelOperation(target: review.target, scope: scope)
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
                let message = "The Hub account changed. Re-enter this destination or service configuration for the current account."
                reportChannelFailure(message, operation: operation, wireOp: scope == .personal ? .channelSave : .saveHubService,
                                     fence: review.fence, owner: diagnosticOrigin)
                return
            }
        }
        let op: OutboundOp
        switch (scope, intent) {
        case (.personal, .save) where row.can_edit_personal == true:
            op = .channelSave; fields["values"] = filtered
        case (.personal, .linkReusable) where !row.configured:
            guard let binding = row.reusable_binding, binding == displayed.reusable_binding,
                  let source = binding.source_authority, source.hub == binding.source_hub, source.hub != name,
                  app.hub(binding.source_hub)?.action_authority == source,
                  let target = row.channel_authority, target.hub == name,
                  row.service_identity?.isEmpty == false else { return }
            op = .channelSave
            fields["scope"] = scope.rawValue
            fields["values"] = binding.values
            fields["enabled"] = true
            fields["expected_reuse_source"] = source.wireValue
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
        let failureTitle: String = switch intent {
        case .save: scope == .personal ? "Could not save destination." : "Could not save Hub service."
        case .linkReusable: "Could not link the reusable destination."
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
                reportChannelFailure("\(failureTitle) The action was not sent.", operation: operation,
                                     wireOp: op, fence: review.fence, owner: diagnosticOrigin)
                return
            }
            channelFailures[operation] = nil
            reportDiagnostic(nil, operation: op, owner: diagnosticOrigin)
            channelRequests[review.target] = .init(id: id, operation: operation, action: intent, wireOp: op,
                fence: review.fence, diagnosticOwner: diagnosticOrigin, failureTitle: failureTitle)
            if intent == .test { testReadbacks[review.target] = nil }
            if intent == .pair || intent == .cancelPair || intent == .remove { pairReadbacks[review.target] = nil }
            if intent == .save {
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

    private func channelReadbackRequest(_ receipt: ReceiptEnvelope, action: ChannelAction) -> ChannelRequest? {
        guard let id = receipt.request_id, !receipt.failed, receipt.authority_changed != true,
              let request = channelRequests.values.first(where: { $0.id == id && $0.action == action }),
              receipt.hub == nil || receipt.hub == request.operation.target.hub,
              receipt.agreesWithChannel(request.operation.target.channel),
              channelReview(request.operation.target)?.fence == request.fence else { return nil }
        return request
    }

    func applyPairCode(_ code: PairCodeFrame, receipt: ReceiptEnvelope) {
        guard let request = channelReadbackRequest(receipt, action: .pair) else { return }
        pairReadbacks[request.operation.target] = .init(fence: request.fence, value: code)
    }

    func applyTestResult(_ result: ChannelTestFrame, receipt: ReceiptEnvelope) {
        guard let request = channelReadbackRequest(receipt, action: .test) else { return }
        testReadbacks[request.operation.target] = .init(fence: request.fence,
            value: .init(detail: result.detail, warning: receipt.channelTestWarning))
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
            reportDiagnostic("\(hub.name) changed. Review its current profile before trying again.", operation: .hubAction, owner: diagnosticOwner)
            return
        }
        var fields: [String: Any] = ["hub": live.name, "action": verb]
        fields["expected_profile_generation"] = live.profile_generation
        // Sign-in may replace the account on success. Scope only its failure.
        send(.init(.hubAction, fields: fields), failureOrigin: origin)
    }

    func showHubs() {
        open(tab: .hubs)
        app?.onShowSettings()
    }

    func manageHub(_ name: String) {
        guard hubs.contains(where: { $0.name == name }) || app?.hub(name) != nil else { return }
        open(tab: .hubs)
        hubManagementRequest = .init(hub: name)
        app?.onShowSettings()
    }

    func consumeHubManagementRequest(_ request: HubManagementRequest) {
        if hubManagementRequest == request { hubManagementRequest = nil }
    }

    private func currentInviteProfile(_ displayed: Hub) -> Hub? {
        let live = app?.hub(displayed.name) ?? hubs.first { $0.name == displayed.name }
        guard let live, live.is_builtin != true, live.resolvedEndpoint != "local://",
              live.profile_generation == displayed.profile_generation, ControlFence(live) == ControlFence(displayed),
              let mode = HubFormAuthMode(rawValue: live.auth_mode), mode != .auto else { return nil }
        return live
    }

    var inviteExportPending: Bool { commandRequests[.exportHubInvite] != nil }
    func canCopyHubInvite(_ hub: Hub) -> Bool { currentInviteProfile(hub) != nil }
    func canCopyHubInviteWithToken(_ hub: Hub) -> Bool {
        currentInviteProfile(hub).map { $0.auth_mode == "token" && $0.has_saved_token == true } == true
    }

    func copyHubInvite(_ displayed: Hub, includeToken: Bool = false) {
        guard !inviteExportPending, let hub = currentInviteProfile(displayed) else { return }
        if !includeToken { requestInviteExport(hub, includeToken: false); return }
        guard canCopyHubInviteWithToken(hub) else { return }
        let owner = diagnosticOwner
        app?.enqueue(.init(surface: .settings, title: "Copy Invite with Access Token?",
                           detail: "Anyone with this invite can use the shared access token. Share it only with people you trust.",
                           acceptTitle: "Copy with Access Token", defaultAction: .cancel,
                           isCurrent: { [weak self] in
                               self?.diagnosticOwner == owner && self?.canCopyHubInviteWithToken(hub) == true
                           },
                           complete: { [weak self] accepted in if accepted { self?.requestInviteExport(hub, includeToken: true) } }))
    }

    private func requestInviteExport(_ hub: Hub, includeToken: Bool) {
        guard send(.init(.exportHubInvite, fields: ["hub": hub.name, "include_token": includeToken]), fence: { [weak self] in
            self?.currentInviteProfile(hub).map { ControlFence($0) }
        }) != nil else { return }
        inviteExportIntent = .init(hub: hub.name, mode: hub.auth_mode, includesToken: includeToken)
    }

    func applyInviteExport(_ export: HubInviteExport, request: String?) {
        guard let app, let command = commandRequests[.exportHubInvite], command.id == request,
              command.diagnosticOwner == diagnosticOwner, let intent = inviteExportIntent else { return }
        guard intent.hub == export.hub, intent.mode == export.auth_mode, intent.includesToken == export.includes_token,
              !export.invite.isEmpty, app.workspace.copyText(export.invite) else {
            reportDiagnostic("The Hub invite could not be copied.", operation: .exportHubInvite, owner: command.diagnosticOwner)
            return
        }
        reportDiagnostic(export.notice, operation: .exportHubInvite, owner: command.diagnosticOwner, kind: .status)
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
            if !previous.trimmedWhitespace.utf8.elementsEqual(text.trimmedWhitespace.utf8) {
                clearHubNamePreview()
            }
            if !HubFormProfile.sameDestination(previous.trimmedWhitespace, text.trimmedWhitespace) {
                app.discard(.settingsHubField(.init(name: key.name, key: "trust")))
            }
        }
        if key.key == "auth" { manualListenChoice = nil }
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
                 issuer: String? = nil, clientID: String? = nil, redirectPort: Int? = nil,
                 defaultSessionScope: SessionVisibility? = nil, setDefault: Bool? = nil) -> Bool {
        guard let app, original.map({ row in hubs.contains { $0.name == row.name && ControlFence($0) == ControlFence(row) } }) != false,
              defaultSessionScope == nil || (auth == .oidc && original?.is_builtin != true) else { return false }
        let authoredURL = url.trimmedWhitespace
        let explicitName = name.trimmedWhitespace
        let target = HubNameTarget(authoredURL, original: original, auth: auth)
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
            // Automatic access still owns a preview when the user supplies the name.
            proposal = target.addAccess == .auto ? hubNameProposal(for: target) : nil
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
        if auth == .token || manualAccess(for: target) == .token, let token, !token.trimmedWhitespace.isEmpty {
            guard tokenURL?.utf8.elementsEqual(authoredURL.utf8) == true else {
                reportDiagnostic("Re-enter the token for the current Hub URL. Tokens are not transferred between destinations.",
                                 operation: .setupSaveHub, owner: diagnosticOwner)
                return false
            }
            fields["token"] = token
            fields["token_url"] = authoredURL
        }
        if auth == .oidc {
            fields["issuer"] = issuer; fields["client_id"] = clientID; fields["redirect_port"] = redirectPort
        }
        if original == nil {
            guard let enabled = manualAutoListen(for: target) else { return false }
            if auth == .auto { fields["expected_auth_mode"] = proposal?.access.rawValue }
            fields["auto_listen"] = enabled
            fields["set_default"] = setDefault
        }
        if let defaultSessionScope {
            var config: [String: Any] = ["default_session_scope": defaultSessionScope.rawValue]
            for key in ["url", "auth_mode", "user", "token", "issuer", "client_id", "redirect_port", "trust"] {
                config[key] = fields.removeValue(forKey: key)
            }
            fields["config"] = config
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
        guard let app, !app.draftEditFenceActive, Self.validInviteURL(target.url) else { return }
        if case .requesting(_, let request) = hubNamePreview { app.retire(request) }
        var fields: [String: Any] = ["invite": target.url, "parse_only": true]
        fields["original_name"] = target.profile?.hub
        fields["resolve_auth"] = target.addAccess == .auto
        guard let id = app.submit(.init(.pasteHubInvite, fields: fields)) else { hubNamePreview = .unavailable(target); return }
        hubNamePreview = .requesting(target, request: id)
    }

    func clearHubNamePreview() {
        let previous = hubNamePreview
        hubNamePreview = nil
        manualListenChoice = nil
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

    /// Call on input changes (typed or pasted). The daemon parses the invite and
    /// returns the revision bound to these exact bytes; preview never saves a Hub.
    func reviewInvite(_ input: String) {
        guard let app, !app.draftEditFenceActive, !app.hasHubProfileDraft, !hubSavePending else { return }
        let text = input.trimmedWhitespace
        let raw: String
        if text.hasPrefix("{") || Self.isSetupInvite(text) { raw = text }
        else if Self.validInviteURL(text) {
            // The daemon accepts lowercase HTTP(S) URL prefixes directly.
            // Keep other accepted URL spellings byte-exact in the JSON form.
            if text.hasPrefix("https://") || text.hasPrefix("http://") { raw = text }
            else if let data = try? JSONEncoder().encode(["url": text]) { raw = String(decoding: data, as: UTF8.self) }
            else { return }
        } else {
            clearInviteReview()
            if !text.isEmpty {
                reportDiagnostic("Enter a Cito setup invite, JSON invite, or Hub URL.", operation: .pasteHubInvite, owner: diagnosticOwner)
            }
            return
        }
        if inviteInput?.raw.utf8.elementsEqual(raw.utf8) == true { return }
        clearInviteReview()
        if let id = app.submit(.init(.pasteHubInvite, fields: ["invite": raw, "parse_only": true, "resolve_auth": true, "changes": [String: String]()])) {
            inviteInput = .init(raw: raw, request: id, diagnosticOwner: diagnosticOwner)
        } else {
            reportDiagnostic("Could not start the Hub review.", operation: .pasteHubInvite, owner: diagnosticOwner)
        }
    }

    private static func isSetupInvite(_ text: String) -> Bool {
        let words = text.split(maxSplits: 2, whereSeparator: \.isWhitespace)
        return words.count == 3 && words[0] == "cito" && words[1] == "setup"
    }

    func retryInviteReview() {
        guard let input = inviteInput, !hubSavePending else { return }
        clearInviteReview()
        reviewInvite(input.raw)
    }

    func clearInviteReview() {
        if case .checking(let request) = invite?.tokenReview { app?.retire(request) }
        let previous = inviteInput
        inviteInput = nil
        invite = nil
        if let previous { app?.retire(previous.request) }
        reportDiagnostic(nil, operation: .pasteHubInvite, owner: diagnosticOwner)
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
                hubNamePreview = .resolved(target, proposal: .init(name: .init(wrappedValue: name), revised: false, access: config.access))
            } else { hubNamePreview = .unavailable(target) }
        } else if case .checking(let expected) = invite?.tokenReview, request == expected {
            guard let invite, let review = config.review, review.has_invite_token, !review.revision.isEmpty,
                  let url = config.url, invite.config.url?.utf8.elementsEqual(url.utf8) == true else { return }
            self.invite?.tokenReview = .ready(review.revision)
        } else if inviteInput?.request == request {
            invite = .init(requestID: request, config: config)
        }
    }

    func editInviteToken(_ text: String, for review: InviteReview) {
        guard !hubSavePending, app?.draftEditFenceActive == false, review.requestID == invite?.requestID,
              review.showsTokenField, invite?.token.utf8.elementsEqual(text.utf8) == false else { return }
        if case .checking(let request) = invite?.tokenReview { app?.retire(request) }
        invite?.tokenReview = nil
        invite?.token = text
        reportDiagnostic(nil, operation: .pasteHubInvite, owner: diagnosticOwner)
    }

    // A revision covers the exact patch, including changes.token. Re-admit the
    // edited draft locally, without sending the credential to the Hub.
    func reviewInviteToken(_ review: InviteReview) {
        guard let input = inviteInput, review.requestID == input.request, review.showsTokenField,
              !review.token.trimmedWhitespace.isEmpty, invite?.token.utf8.elementsEqual(review.token.utf8) == true,
              invite?.tokenReview == nil, !hubSavePending else { return }
        var fields = review.intent(input.raw)
        fields["parse_only"] = true
        if let request = app?.submit(.init(.pasteHubInvite, fields: fields)) {
            invite?.tokenReview = .checking(request)
        } else {
            reportDiagnostic("Could not review this token. Re-enter it to try again.", operation: .pasteHubInvite, owner: diagnosticOwner)
        }
    }

    var joinTrust: HubTrust {
        get {
            guard let invite else { return .untrusted }
            if let choice = invite.trustChoice { return choice }
            // Only a locally configured profile can supply an inherited guard.
            guard invite.isRejoin, let url = invite.config.url,
                  let profile = hubs.first(where: { $0.name == invite.config.name })?.formProfile,
                  profile.matches(url: url, endpoint: invite.config.endpoint) else { return .untrusted }
            return profile.trust
        }
        set {
            guard !hubSavePending, app?.draftEditFenceActive == false, invite?.canJoin == true else { return }
            invite?.trustChoice = newValue
        }
    }

    static func addHubAutoListenDefault(for auth: HubFormAuthMode) -> Bool? {
        switch auth {
        case .auto: nil
        case .none, .token: true
        case .oidc: false
        }
    }

    func manualAccess(for target: HubNameTarget) -> HubFormAuthMode {
        guard let auth = target.addAccess else { return .auto }
        return auth == .auto ? hubNameProposal(for: target)?.access ?? .auto : auth
    }

    func manualAutoListen(for target: HubNameTarget) -> Bool? {
        let access = manualAccess(for: target)
        if let choice = manualListenChoice, choice.target == target, choice.access == access { return choice.enabled }
        return Self.addHubAutoListenDefault(for: access)
    }

    func setManualAutoListen(_ enabled: Bool, for target: HubNameTarget) {
        let access = manualAccess(for: target)
        guard access != .auto, !hubSavePending, app?.draftEditFenceActive == false else { return }
        manualListenChoice = (target, access, enabled)
    }

    var joinAutoListen: Bool? {
        guard let invite, invite.config.access != .auto else { return nil }
        if let choice = invite.autoListenChoice { return choice }
        if invite.isRejoin { return hubs.first { $0.name == invite.config.name }?.auto_listen }
        return Self.addHubAutoListenDefault(for: invite.config.access)
    }

    func setJoinAutoListen(_ enabled: Bool) {
        guard !hubSavePending, app?.draftEditFenceActive == false, invite?.canJoin == true else { return }
        invite?.autoListenChoice = enabled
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

    var canSubmitInvite: Bool { invite?.canJoin == true && invite?.revision != nil && joinAutoListen != nil }

    @discardableResult
    func joinInvite(_ displayed: InviteReview, editedURL: String? = nil) -> Bool {
        guard let app, !app.draftEditFenceActive, !app.hasHubProfileDraft, !hubSavePending,
              displayed == invite, displayed.canJoin, let input = inviteInput, input.request == displayed.requestID,
              let name = displayed.name else { return false }
        if let editedURL, displayed.config.url?.utf8.elementsEqual(editedURL.utf8) != true {
            guard Self.validInviteURL(editedURL) else {
                reportDiagnostic("Enter a valid Hub URL before reviewing again.", operation: .setupSaveHub, owner: diagnosticOwner)
                return false
            }
            // A different spelling may select a different endpoint. Review it
            // without carrying the source invite or any credentials forward.
            reviewInvite(editedURL)
            return false
        }
        guard canSubmitInvite, let enabled = joinAutoListen else { return false }
        let choice = joinDefault
        var fields: [String: Any] = ["reviewed_invite": displayed.intent(input.raw), "expected_name": name.wrappedValue,
                                     "set_default": choice, "auto_listen": enabled]
        if displayed.config.review?.enabled != false || enabled {
            fields["expected_auth_mode"] = displayed.config.access.rawValue
        }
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
        guard let port = Int(draft.text.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines)), (1...65535).contains(port) else {
            reportDiagnostic("Use a port between 1 and 65535.", operation: .setHostHub, owner: diagnosticOwner)
            return
        }
        if let id = send(.init(.setHostHub, fields: ["port": port])) {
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
    private func send(_ action: OutboundRequest, fence: (() -> ControlFence?)? = nil, failureOrigin: ControlFence? = nil,
                      appID: String? = nil) -> String? {
        guard let app, !app.draftEditFenceActive, commandRequests[action.op] == nil,
              let id = app.submit(action, fence: fence) else { return nil }
        commandRequests[action.op] = .init(id: id, failureOrigin: failureOrigin, diagnosticOwner: diagnosticOwner, appID: appID)
        reportDiagnostic(nil, operation: action.op, owner: diagnosticOwner)
        return id
    }
}
