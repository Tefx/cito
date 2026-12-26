import Combine
import Foundation

@MainActor
final class MenuStore: ObservableObject {
    enum DeviceID: Hashable { case thisMac, remote(OpaqueString) }
    struct Device: Identifiable, Equatable {
        let id: DeviceID
        let hostID: OpaqueString?
        let title: String
        let online: Bool
        let sessions: [FleetEntry]
        let autoListen: Bool?
        let control: DeviceControlStatus?
        let canManage: Bool
        var activeCount: Int { sessions.filter { $0.availability == "ACTIVE" }.count }
        var autoApplication: DeviceControlStatus.AutoApplication { control?.autoApplication ?? .reported(autoListen) }
    }
    struct DirectoryDevice {
        let hub: String
        let id: OpaqueString
        let title: String
    }

    func deviceTitle(_ device: Device) -> String {
        guard let id = device.hostID else { return device.title }
        let collides = devices.contains { $0.id != device.id && $0.title.caseInsensitiveCompare(device.title) == .orderedSame }
        return deviceTitleWithSuffix(device.title, id: id, collides: collides)
    }

    func directoryDevice(_ displayed: Device) -> DirectoryDevice? {
        guard let hub = currentHub, let live = devices.first(where: { $0.id == displayed.id }),
              let id = displayed.hostID, live.hostID == id else { return nil }
        return .init(hub: hub.name, id: id, title: live.title)
    }

    struct HubAttention: Equatable {
        let hub: String
        let readiness: HubReadiness?
        let inboxPaused: Bool
        let thisMacDetached: Bool
    }
    enum AlertStrip: Equatable {
        case pendingApprovals([ManagementApproval])
        case currentHub(HubAttention)
        case otherHubs([String])
    }
    enum SessionAction: Equatable {
        case message, copyAddress, rename(String), visibility(SessionVisibility), attachment(ControlCommand.AttachmentAction)
    }
    struct DiscoveryGroup: Identifiable, Equatable {
        let id: String
        let preview: [Candidate]
        let total: Int
    }
    private struct GroupKey: Hashable { let hub: String; let device: DeviceID }
    private struct RenameContext {
        let row: FleetEntry
        let authority: ControlFence
    }

    weak var app: AppStore?
    @Published private(set) var selectedHub: String?
    @Published private(set) var devices: [Device] = []
    @Published private(set) var alertStrips: [AlertStrip] = []
    @Published private(set) var approvalChoice: ManagementApproval.ID?
    @Published var needsYouExpanded = true
    @Published private(set) var available: [Candidate] = []
    @Published private(set) var availableExpanded = true
    @Published private(set) var expandedDevices = Set<DeviceID>()
    @Published private(set) var renaming: FleetEntry?
    @Published private(set) var harnesses: [HarnessMeta] = []
    private(set) var harnessByID: [String: HarnessMeta] = [:]
    func harness(_ id: String) -> HarnessMeta? { harnessByID[id] }
    @Published private(set) var discovery: [DiscoveryState] = []
    @Published private(set) var registeredGlobalShortcut: GlobalHotKey.Binding?
    private var networkOnlineCount = 0
    private var expandedOverrides: [GroupKey: Bool] = [:]
    private var availabilityOverrides: [String: Bool] = [:]
    private var fleet: [FleetEntry] = []
    private var discovered: [Candidate] = []
    private var renameContext: RenameContext?
    private var renameRequests: [String: AppStore.Draft] = [:]

    var currentHub: Hub? { selectedHub.flatMap { app?.hub($0) } ?? app?.defaultHub }
    var activeSessionCount: Int { devices.reduce(0) { $0 + $1.activeCount } }
    @Published private(set) var selectedDevice: DeviceID?
    var displayedDevices: [Device] { devices.filter { $0.id == .thisMac || includesSessions(on: $0.id) } }
    var displayedActiveCount: Int {
        if let selectedDevice { return devices.first { $0.id == selectedDevice }?.activeCount ?? 0 }
        return currentHub?.fleet_active_count ?? activeSessionCount
    }
    func includesSessions(on id: DeviceID) -> Bool { selectedDevice == nil || selectedDevice == id }

    func selectDevice(_ id: DeviceID?) {
        guard let hub = currentHub, id != selectedDevice,
              id.map({ id in devices.contains { $0.id == id } }) != false else { return }
        selectedDevice = id
        if let id { expandedOverrides[.init(hub: hub.name, device: id)] = true }
        recomputeExpansion()
    }

    var reloadCount: Int {
        guard let hub = currentHub, hub.readiness == .connected else { return 0 }
        return max(hub.needs_reload_count ?? 0, available.filter { $0.needs_reload == true }.count)
    }
    var reloadCommands: [String] {
        var seen = Set<String>()
        return available.filter { $0.needs_reload == true }.compactMap(reloadCommand).filter { seen.insert($0).inserted }
    }
    func reloadCommand(_ candidate: Candidate) -> String? {
        [candidate.reload_command, harness(candidate.harness)?.reload_command]
            .compactMap { $0 }.first { !$0.isEmpty }
    }
    static let appShortcutDisplay = "⌘K in Cito"
    var globalShortcutDisplay: String { registeredGlobalShortcut.map { "\($0.title) Global" } ?? "Off" }
    var localDiscoveryGroups: [DiscoveryGroup] {
        let grouped = Dictionary(grouping: available, by: \.harness)
        return grouped.keys.sorted().compactMap { id in
            grouped[id].map { .init(id: id, preview: Array($0.prefix(8)), total: $0.count) }
        }
    }
    var copyFeedback: CopyFeedback? { app?.copyFeedback }

    func setRegisteredGlobalShortcut(_ binding: GlobalHotKey.Binding?) {
        if registeredGlobalShortcut != binding { registeredGlobalShortcut = binding }
    }

    func statusItemPresentation(unreadCount: Int?) -> StatusItemPresentation {
        let hubs = app?.hubs.filter(\.enabled) ?? []
        let connected = hubs.filter { $0.readiness == .connected }
        // The daemon counts active agent fleet entries, local and remote, before
        // any device or selected-Hub filtering in the popover.
        let listeningAgentCount = hubs.reduce(0) { count, hub in
            count + (hub.fleet_active_count ?? fleet.lazy.filter {
                $0.hub == hub.name && $0.is_self_principal && $0.harness != "human" && $0.availability == "ACTIVE"
            }.count)
        }
        return .init(needsAttention: hubs.contains { $0.connectionHealth == .attention },
        connectedHubCount: connected.count, connecting: hubs.contains { $0.readiness == .connecting },
        personalInboxActive: connected.contains { $0.human_paused != true && $0.human_availability == "ACTIVE" },
        paused: hubs.contains { $0.human_paused == true }, listeningAgentCount: listeningAgentCount,
        onlineCount: networkOnlineCount, unreadCount: unreadCount,
        pendingApprovals: app?.approvalAttentionCount ?? 0,
        detachedHubs: hubs.filter { $0.this_mac_human?.state == .detached }.map(\.name))
    }

    func open() { app?.emit(.init(.openMenu, fields: currentHub.map { ["hub": $0.name] } ?? [:])) }
    func close() {
        approvalChoice = nil
        app?.emit(.init(.closeMenu))
    }
    func refreshAvailable() { app?.emit(.init(.refreshAvailable, fields: currentHub.map { ["hub": $0.name] } ?? [:])) }

    func apply(_ snapshot: StateFrame.Snapshot, previousHubs: [Hub]) {
        if let count = snapshot.directory_online_count { networkOnlineCount = count }
        if let rows = snapshot.fleet { fleet = rows }
        else {
            // A partial snapshot cannot transfer cached identities to a replacement authority.
            let unchanged = Set(previousHubs.filter { $0.enabled && app?.hub($0.name)?.action_authority == $0.action_authority }.map(\.name))
            fleet.removeAll { !unchanged.contains($0.hub) }
        }
        if let rows = snapshot.available { discovered = rows }
        if let rows = snapshot.harnesses, harnesses != rows {
            harnessByID = Dictionary(rows.map { ($0.id, $0) }, uniquingKeysWith: { _, last in last })
            harnesses = rows
        }
        if let rows = snapshot.discovery, discovery != rows { discovery = rows }
        let configured = Set(snapshot.hubs.map(\.name))
        let replaced = Set(previousHubs.compactMap { old -> String? in
            guard let next = snapshot.hubs.first(where: { $0.name == old.name }),
                  !ControlFence(old).sharesDraftAuthority(with: ControlFence(next)) else { return nil }
            return old.name
        })
        expandedOverrides = expandedOverrides.filter { configured.contains($0.key.hub) && !replaced.contains($0.key.hub) }
        availabilityOverrides = availabilityOverrides.filter { configured.contains($0.key) && !replaced.contains($0.key) }
        if let choice = approvalChoice, let name = choice.authority.hub,
           !configured.contains(name) || replaced.contains(name) { approvalChoice = nil }
        if let selectedHub, app?.hub(selectedHub) == nil { self.selectedHub = nil }
        project()
    }

    func selectHub(_ hub: String) {
        guard app?.hub(hub) != nil, selectedHub != hub else { return }
        selectedHub = hub
        project()
        refreshAlerts()
        open()
    }

    private var projectedHub: String?

    private func project() {
        if currentHub?.name != projectedHub {
            if selectedDevice != nil { selectedDevice = nil }
            projectedHub = currentHub?.name
        }
        guard let hub = currentHub else {
            if !devices.isEmpty { devices = [] }
            if !available.isEmpty { available = [] }
            if !expandedDevices.isEmpty { expandedDevices = [] }
            if !availableExpanded { availableExpanded = true }
            return
        }
        let rows = fleet.filter { $0.hub == hub.name && $0.is_self_principal }
        let local = rows.filter(\.is_local)
        let localSessions = local.filter { $0.harness != "human" }
        let localHost = localSessions.first?.host_id ?? local.first?.host_id ?? hub.attachments?.first(where: { $0.is_local })?.host_id
        let thisMac = Device(id: .thisMac, hostID: localHost.map(OpaqueString.init(wrappedValue:)), title: "This Mac",
                             online: hub.readiness == .connected, sessions: localSessions, autoListen: hub.auto_listen,
                             control: nil, canManage: hub.auto_listen != nil)
        let remote = Dictionary(grouping: rows.filter { !$0.is_local && !$0.host_id.isEmpty }) { OpaqueString(wrappedValue: $0.host_id) }
        let remoteDevices = remote.compactMap { (id, entries) -> Device? in
            guard let first = entries.first else { return nil }
            let metadata = entries.compactMap(\.device_control).first { $0.host_id.utf8.elementsEqual(id.wrappedValue.utf8) }
            let name = deviceDisplayName(first.host_name)
            return .init(id: .remote(id), hostID: id, title: name.isEmpty ? "Remote Device" : name,
                         online: entries.contains { $0.availability == "ACTIVE" }, sessions: entries.filter { $0.harness != "human" },
                         autoListen: metadata?.reported_auto_listen, control: metadata,
                         canManage: metadata?.supports_remote_management == true && metadata?.supports_policy_cas == true &&
                            hub.action_authority?.instance != nil && entries.contains { $0.device_can_manage == true })
        }.sorted {
            let lhs = $0.title.lowercased(), rhs = $1.title.lowercased()
            return lhs == rhs ? ($0.hostID?.wrappedValue ?? "").utf8.lexicographicallyPrecedes(($1.hostID?.wrappedValue ?? "").utf8) : lhs < rhs
        }
        let nextDevices = [thisMac] + remoteDevices
        if devices != nextDevices { devices = nextDevices }
        if let selectedDevice, !nextDevices.contains(where: { $0.id == selectedDevice }) { self.selectedDevice = nil }
        let nextAvailable = discovered.filter { candidate in
            !(candidate.listening_hubs ?? []).contains(hub.name) && !localSessions.contains {
                $0.harness == candidate.harness && $0.session_id?.utf8.elementsEqual(candidate.session_id.utf8) == true
            }
        }
        if available != nextAvailable { available = nextAvailable }
        let nextExpansion = availabilityOverrides[hub.name] ?? (activeSessionCount == 0)
        if availableExpanded != nextExpansion { availableExpanded = nextExpansion }
        recomputeExpansion()
    }

    private func recomputeExpansion() {
        guard let hub = currentHub else { return }
        let smallFleet = devices.count <= 3
        let expanded = Set(devices.filter { device in
            guard includesSessions(on: device.id), !device.sessions.isEmpty else { return false }
            if let explicit = expandedOverrides[.init(hub: hub.name, device: device.id)] { return explicit }
            if device.id == .thisMac { return true }
            return device.online && device.activeCount > 0 && smallFleet
        }.map(\.id))
        if expandedDevices != expanded { expandedDevices = expanded }
    }

    func toggleDevice(_ id: DeviceID, all: Bool = false) {
        let applicable = displayedDevices.filter { includesSessions(on: $0.id) && !$0.sessions.isEmpty }
        guard let hub = currentHub, applicable.contains(where: { $0.id == id }) else { return }
        if all {
            setAllDevicesExpanded(!applicable.allSatisfy { expandedDevices.contains($0.id) })
        } else {
            expandedOverrides[.init(hub: hub.name, device: id)] = !expandedDevices.contains(id)
            recomputeExpansion()
        }
    }

    func setAllDevicesExpanded(_ expanded: Bool) {
        guard let hub = currentHub else { return }
        for device in devices where !device.sessions.isEmpty {
            expandedOverrides[.init(hub: hub.name, device: device.id)] = expanded
        }
        recomputeExpansion()
    }

    func toggleAvailable() {
        guard let hub = currentHub else { return }
        availableExpanded.toggle()
        availabilityOverrides[hub.name] = availableExpanded
    }

    private func attention(_ hub: Hub) -> HubAttention? {
        let readiness: HubReadiness?
        readiness = hub.connectionHealth == .attention ? hub.readiness : nil
        let paused = hub.human_paused == true
        let detached = hub.this_mac_human?.state == .detached
        guard readiness != nil || paused || detached else { return nil }
        return .init(hub: hub.name, readiness: readiness, inboxPaused: paused, thisMacDetached: detached)
    }

    func refreshAlerts() {
        guard let app else { return }
        var strips: [AlertStrip] = []
        let pending = app.pendingApprovals
        if !pending.isEmpty { strips.append(.pendingApprovals(pending)) }
        let current = currentHub
        if let current, let value = attention(current) { strips.append(.currentHub(value)) }
        let others = app.hubs.filter { $0.enabled && $0.name != current?.name && attention($0) != nil }.map(\.name)
        if !others.isEmpty { strips.append(.otherHubs(others)) }
        if alertStrips != strips { alertStrips = strips }
    }

    func chooseApproval(_ id: ManagementApproval.ID) {
        guard app?.pendingApprovals.contains(where: { $0.id == id }) == true else { return }
        if approvalChoice != id { approvalChoice = id }
    }

    func selectedApproval(in approvals: [ManagementApproval]) -> ManagementApproval? {
        if let approvalChoice { return approvals.first { $0.id == approvalChoice } }
        return approvals.count == 1 ? approvals.first : nil
    }

    func approvalHeadline(for approval: ManagementApproval) -> ApprovalHeadline {
        let verified = projectedHub == approval.hub && currentHub?.action_authority == approval.hub_authority
        return ApprovalHeadline(approval, devices: verified ? devices : [], harnessByID: harnessByID)
    }

    func review(_ approval: ManagementApproval) { app?.reviewApproval(approval) }
    func deny(_ approval: ManagementApproval) { app?.decideApproval(approval, decision: .deny) }
    func approveOnce(_ approval: ManagementApproval) { app?.decideApproval(approval, decision: .approve) }

    func stopSnapshot(host: String) -> DeviceStopSnapshot? {
        guard let hub = currentHub, hub.readiness == .connected, let stamp = hub.action_authority,
              stamp.hub == hub.name, let device = devices.first(where: { $0.hostID?.wrappedValue.utf8.elementsEqual(host.utf8) == true }),
              device.id != .thisMac, device.online, device.canManage, let control = device.control else { return nil }
        return .remote(authority: stamp, status: control)
    }

    func setAutoListen(_ device: Device, enabled: Bool) {
        guard let app, !app.draftEditFenceActive, let hub = currentHub,
              let live = devices.first(where: { $0.id == device.id }), live.canManage, live.hostID == device.hostID,
              live.autoListen == device.autoListen else { return }
        if live.id == .thisMac {
            if let previous = live.autoListen, previous != enabled { send(.setAutoListen, hub: hub, fields: ["enabled": enabled]) }
            return
        }
        guard live.online, let host = live.hostID, let status = live.control,
              status.desired_revision == device.control?.desired_revision else { return }
        switch status.autoApplication {
        case .pending(let desired, _) where desired == enabled: return
        case .reported(let reported) where reported == enabled: return
        default: break // A failed application can be retried at the reviewed revision.
        }
        sendControl(.device(hostID: host.wrappedValue, action: .setAutoListen(enabled: enabled)), hub: hub,
                    extra: ["expected_revision": status.desired_revision])
    }

    private func session(_ displayed: FleetEntry) -> FleetEntry? {
        guard currentHub?.name == displayed.hub else { return nil }
        return fleet.first {
            $0.hub == displayed.hub && $0.is_self_principal && $0.harness != "human" && $0.is_local == displayed.is_local &&
                $0.listener_id.utf8.elementsEqual(displayed.listener_id.utf8) && $0.host_id.utf8.elementsEqual(displayed.host_id.utf8) &&
                $0.local_binding == displayed.local_binding &&
                $0.session_id.map(OpaqueString.init(wrappedValue:)) == displayed.session_id.map(OpaqueString.init(wrappedValue:)) &&
                $0.scope_generation.map(OpaqueString.init(wrappedValue:)) == displayed.scope_generation.map(OpaqueString.init(wrappedValue:))
        }
    }

    func beginRename(_ row: FleetEntry) {
        guard let app, !app.draftEditFenceActive, let live = session(row), live.can_rename, let hub = currentHub,
              app.drafts[.rename]?.dirty != true else { return }
        renaming = live
        renameContext = .init(row: live, authority: .init(hub))
        let title = live.title ?? ""
        app.edit(.rename, text: title, original: title)
    }

    func editRename(_ value: String) {
        guard let row = renaming else { return }
        app?.edit(.rename, text: value, original: row.title ?? "")
    }

    func cancelRename() {
        guard app?.draftEditFenceActive != true else { return }
        app?.discard(.rename)
        renaming = nil
        renameContext = nil
    }

    func submitRename() {
        guard let app, let context = renameContext, let hub = currentHub, ControlFence(hub) == context.authority,
              let draft = app.drafts[.rename], draft.dirty, let id = perform(.rename(draft.text.wrappedValue), on: context.row) else { return }
        renameRequests[id] = draft
    }

    func settle(_ result: ReceiptTracker.Settlement) {
        guard let submitted = renameRequests.removeValue(forKey: result.requestID), result.outcome == .committed else { return }
        app?.commit(.rename, submitted: submitted)
        if app?.drafts[.rename]?.dirty != true { cancelRename() }
    }

    @discardableResult
    func perform(_ action: SessionAction, on displayed: FleetEntry) -> String? {
        guard let app, let row = session(displayed), let hub = currentHub else { return nil }
        switch action {
        case .copyAddress:
            let address = preferredCopyAddress(copy: nil, display: row.display_address)
            guard !address.isEmpty, app.copyFeedback.perform(WorkspaceStore.addressCopyKey(row.routeID), copy: {
                app.workspace.copyText(address)
            }) else { return nil }
            app.emit(.init(.recordDirectoryReference, fields: ["scoped_id": row.routeID]))
            return nil
        case .message:
            guard row.can_message else { return nil }
            app.workspace.openComposer(hub: hub.name, target: row.routeID, display: row.display_address)
            return nil
        case .rename, .visibility, .attachment: break
        }
        guard !app.draftEditFenceActive else { return nil }
        let binding = row.local_binding
        var fields: [String: Any] = ["listener_id": row.listener_id]
        fields["expected_binding"] = binding?.wireValue
        if row.is_local && (hub.action_authority != nil) != (binding != nil) { return nil }
        switch action {
        case .rename(let title) where row.can_rename:
            guard !title.trimmedWhitespace.isEmpty else { return nil }
            if !row.is_local { return sendControl(.node(listenerID: row.listener_id, action: .rename(title: title)), hub: hub) }
            guard let id = row.session_id else { return nil }
            fields["harness"] = row.harness; fields["session_id"] = id; fields["title"] = title
            return send(.renameSession, hub: hub, fields: fields, row: row)
        case .visibility(let visibility) where row.can_set_scope && hub.supportsSessionVisibility:
            if !row.is_local { return sendControl(.node(listenerID: row.listener_id, action: .setVisibility(visibility)), hub: hub) }
            fields["scope"] = visibility.rawValue
            return send(.setScope, hub: hub, fields: fields, row: row)
        case .attachment(let intent) where intent == .stop ? row.can_stop : row.can_pin:
            if !row.is_local {
                guard !row.host_id.isEmpty else { return nil }
                return sendControl(.attachment(listenerID: row.listener_id, hostID: row.host_id, action: intent), hub: hub,
                                   extra: binding.map { ["expected_binding": $0.wireValue] } ?? [:])
            }
            if intent == .stop {
                guard let id = row.session_id else { return nil }
                fields["harness"] = row.harness; fields["session_id"] = id
                return send(.unlistenSession, hub: hub, fields: fields, row: row)
            }
            fields["listen_mode"] = intent == .pin ? "manual" : "auto"
            return send(.setListenMode, hub: hub, fields: fields, row: row)
        default: return nil
        }
    }

    @discardableResult
    private func send(_ op: OutboundOp, hub: Hub, fields: [String: Any], row: FleetEntry? = nil) -> String? {
        var fields = fields
        fields["hub"] = hub.name
        fields["expected_authority"] = hub.action_authority?.wireValue
        return app?.submit(.init(op, fields: fields), fence: { [weak self] in
            guard let self, let live = app?.hub(hub.name) else { return nil }
            var target = ControlFence.Target()
            if let row {
                guard let liveRow = session(row) else { return nil }
                target.listener = .init(wrappedValue: row.listener_id)
                target.binding = liveRow.local_binding.map(ControlFence.Target.Binding.present) ?? .notApplicable
            }
            return ControlFence(live, target: target)
        })
    }

    @discardableResult
    private func sendControl(_ command: ControlCommand, hub: Hub, extra: [String: Any] = [:]) -> String? {
        guard hub.action_authority?.instance != nil, let data = try? JSONEncoder().encode(command),
              let wire = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        var fields = extra
        fields["command"] = wire
        return send(.control, hub: hub, fields: fields)
    }
}
