import Combine
import Foundation

extension RemotePeer {
    var attachedDeviceIDs: [OpaqueString] {
        placements.compactMap(\.deviceID)
    }

    var canMessage: Bool {
        !routeID.isEmpty && (can_message ?? (harness != "human" || is_self_principal != true))
    }
}

/// Menu order is reset, then a divider only when at least one section has choices.
struct CitoFilterMenuModel<Value: Hashable> {
    struct Choice: Equatable, Identifiable {
        let id: Value
        let title: String
    }
    struct Section: Equatable {
        let title: String?
        let choices: [Choice]
    }
    let reset: Choice
    let sections: [Section]
    var showsResetDivider: Bool { sections.contains { !$0.choices.isEmpty } }
}

@MainActor
final class WorkspaceStore: ObservableObject {
    struct ActivityBodyTarget: Equatable {
        let row: ActivityRowID
        let generation: OpaqueString?

        init(_ item: ActivityItem) {
            row = .init(item)
            generation = (item.body_generation ?? item.row_generation).map(OpaqueString.init(wrappedValue:))
        }
    }

    enum ActivityMenuAction: CaseIterable {
        case reply, followUp, markRead, copy, details, remove

        var title: String {
            switch self {
            case .reply: "Reply"
            case .followUp: "Follow Up…"
            case .markRead: "Mark Read"
            case .copy: "Copy"
            case .details: "Details…"
            case .remove: "Remove…"
            }
        }
    }
    struct ActivityMenu {
        struct Target: Equatable {
            let scope: DirectoryQueryAttempt.Scope
            let authority: ControlFence?
            let row: ActivityBodyTarget
            let snapshot: OpaqueString?
        }
        let target: Target
        let commands: [(action: ActivityMenuAction, enabled: Bool)]
    }

    struct ActivityMutation: Equatable {
        let origin: DirectoryQueryAttempt.Scope
        let removing: ActivityRowID?
        var marking: ActivityRowID? = nil
        var bulk = false
        var acknowledgingReply = false
    }
    enum DirectoryRecovery: Equatable {
        case clearSearch, clearFilter, settings(String), authenticate(ControlFence, HubReadiness.Recovery)

        var title: String {
            switch self {
            case .clearSearch: "Clear Search"
            case .clearFilter: "Clear Filter"
            case .settings(let hub): "Open Hub Settings… · \(hub)"
            case .authenticate(let fence, let action): "\(action.title) · \(fence.hub)"
            }
        }

        @MainActor func title(in settings: SettingsStore) -> String {
            if case .authenticate(let fence, _) = self, settings.hubAuthState(for: fence.hub) != nil { return "Signing In…" }
            return title
        }
    }
    struct AuthRecoveryBanner: Equatable {
        enum Action: Equatable {
            case signIn(ControlFence), switchAccount(ControlFence), manage(ControlFence), openHubs

            var title: String {
                switch self {
                case .signIn: "Sign In…"
                case .switchAccount: "Switch Account"
                case .manage: "Manage…"
                case .openHubs: "Open Hubs…"
                }
            }

            @MainActor func title(in settings: SettingsStore) -> String {
                switch self {
                case .signIn(let fence), .switchAccount(let fence):
                    settings.hubAuthState(for: fence.hub) == nil ? title : "Signing In…"
                case .manage, .openHubs: title
                }
            }
        }
        let message: String
        let action: Action
    }

    struct ComposerVisibilityNotice: Equatable {
        fileprivate let editor: UUID
        fileprivate let inbox: SettingsStore.SharedInbox?
        let message: String
        var canSetEveryone: Bool { inbox?.canSetScope == true }
    }

    enum DeviceScope: Hashable { case all, device(OpaqueString), cloudRemoteMCP }
    enum DirectoryType: Hashable { case all, people, harness(String) }

    struct Query: Equatable {
        var hub = ""
        var text = OpaqueString(wrappedValue: "")
        var mode = DirectoryMode.directory
        var scope = DirectoryScopeFilter.all
        var filter = ActivityFilter.me
        var harness = "all"
        var harnessMode = "all"
    }
    struct BulkReview: Equatable {
        enum Effect: Equatable {
            case markRead(acknowledged: Int, skipped: Int)
            case clearHistory(hidden: Int, acknowledged: Int)
        }
        let effect: Effect
        let scope: Query
        let accounts: [ProtectedActivityBulk.Account]
        let token: OpaqueString
        let context: DirectoryQueryAttempt.Scope
        var action: OutboundRequest.ActivityBulkAction {
            switch effect {
            case .markRead: .markRead
            case .clearHistory: .clearHistory
            }
        }
        var title: String {
            switch effect {
            case .markRead: "Mark all reviewed messages read?"
            case .clearHistory(_, 0): "Clear local history?"
            case .clearHistory: "Clear reviewed history?"
            }
        }
        var consequence: String {
            switch effect {
            case .markRead(let acknowledged, let skipped):
                "Mark the reviewed unread messages read across devices. This does not remove history.\n" +
                    "Unread messages to mark read: \(acknowledged)." + (skipped > 0 ? "\nUnread messages skipped: \(skipped)." : "")
            case .clearHistory(let hidden, 0):
                switch scope.filter {
                case .sent:
                    "Remove \(hidden) sent message\(hidden == 1 ? "" : "s") from history on this Mac? This won't recall \(hidden == 1 ? "it" : "them")."
                case .all:
                    "Remove \(hidden) message\(hidden == 1 ? "" : "s") from history on this Mac? Any sent messages won't be recalled."
                case .me, .unread:
                    "Remove \(hidden) message\(hidden == 1 ? "" : "s") from history on this Mac? This only removes local history."
                }
            case .clearHistory(let hidden, let acknowledged):
                "Hide the reviewed records from local history. Acknowledgements sync across devices.\n" +
                    "History records to hide: \(hidden).\nUnread messages to acknowledge (mark read): \(acknowledged)."
            }
        }
    }
    private struct QueryIntent {
        let op: OutboundOp
        let offset: UInt64?
        let snapshot: String?
        let restoreOffset: UInt64?
        var selection: DirectorySelection?
    }
    @Published private var deferredQuery: QueryIntent?

    private struct QueryRequest {
        let id: String
        let selector: Query
        let scope: DirectoryQueryAttempt.Scope
        let offset: UInt64?
        let restoreOffset: UInt64?
        var selection: DirectorySelection?
    }
    private struct Enrollment {
        let id: String
        var scope: DirectoryQueryAttempt.Scope
        let authority: ControlFence
        let selection: DirectorySelection
        var composeOnCommit: Bool
    }
    struct EnrollmentFeedback: Equatable {
        let message: String
        let confirmed: Bool
    }
    struct ApprovalReview: Equatable, Identifiable {
        let id = UUID()
        let approval: ManagementApproval.ID
    }
    enum DirectorySelection: Equatable {
        case peer(OpaqueString), candidate(hub: String, harness: String, session: OpaqueString)
    }
    enum DirectoryControl: Equatable {
        case rename, visibility, listenMode, stop
    }

    fileprivate struct DirectoryControlTarget: Equatable {
        enum Route: Equatable {
            case reviewed(NodeControlReview)
            case local(LocalBinding, session: OpaqueString)
            case visibility(OpaqueString, binding: LocalBinding?, scope: String?)
        }
        let hub: ChannelAuthority
        let listener: OpaqueString
        let route: Route
        var host: OpaqueString?
        var mode: ChannelAttachment.ListenMode?
    }

    struct InspectorRename {
        let peer: RemotePeer
        fileprivate var generation: UUID
        fileprivate let owner: ComposerAttempts.Owner
        fileprivate let target: DirectoryControlTarget
        fileprivate var submission: (id: String, draft: AppStore.Draft)?
        var pending: Bool { submission != nil }
        var failure: String?

        func owns(_ row: RemotePeer) -> Bool {
            peer.hub == row.hub && peer.routeID.utf8.elementsEqual(row.routeID.utf8) &&
                peer.listener_id.utf8.elementsEqual(row.listener_id.utf8)
        }
    }

    private enum ActivityValidity: Equatable {
        case current
        case revoked(incomingSnapshot: OpaqueString?)
    }
    private struct Transfer {
        let request: String
        let scope: DirectoryQueryAttempt.Scope
        let target: ActivityBodyTarget
    }
    private struct ReplyReview {
        let scope: DirectoryQueryAttempt.Scope
        let row: ActivityRowID
        let listener: OpaqueString
        let generation: OpaqueString
        let target: OpaqueString
        let authority: ControlFence
        let deadline: Date
    }
    enum ComposerStatus: Equatable { case ready, sending, checkSendStatus, accepted, retryable(String), blocked(String) }

    weak var app: AppStore?
    @Published private(set) var query = Query()
    @Published private(set) var isOpen = false
    @Published private(set) var directory: DirectoryFrame.Page?
    @Published private(set) var directoryCoverage: DirectoryFrame.Page.Coverage?
    var queryPending: Bool { request != nil || deferredQuery != nil }
    @Published private(set) var error: String?
    @Published private(set) var selectedDeviceScope = DeviceScope.all
    private(set) var deviceHandoff: MenuStore.DirectoryDevice?
    @Published private(set) var directorySelection: DirectorySelection?
    @Published private(set) var inspectorRename: InspectorRename?
    @Published private(set) var selectedActivity: ActivityRowID?
    @Published private(set) var activity: ActivityPage?
    @Published private var supportsSent = false
    var activityViews: [ActivityFilter] { ActivityFilter.allCases.filter { $0 != .sent || supportsSent } }
    var hasActivityFilters: Bool { !query.hub.isEmpty || !query.text.wrappedValue.trimmedWhitespace.isEmpty }

    func resetActivityFilters() {
        guard isOpen, query.mode == .activity else { return }
        var next = query
        next.hub = ""
        next.text = .init(wrappedValue: "")
        changeQuery(next)
    }
    @Published private var activityValidity = ActivityValidity.current
    var unreadCount: Int? { app?.unreadCount }
    var scopedUnreadCount: Int? { activity?.activity_unread_count }
    @Published private(set) var approvalReview: ApprovalReview?
    @Published private var activeDraft: ComposerAttempts.Draft?
    private(set) var draft: ComposerAttempts.Draft? {
        get {
            guard let activeDraft, let owner = ComposerAttempts.Owner(activeDraft.pin.authority),
                  currentDraftAuthority(owner.hub).flatMap(ComposerAttempts.Owner.init) == owner else { return nil }
            return activeDraft
        }
        set { activeDraft = newValue }
    }
    @Published private(set) var composerStatus = ComposerStatus.ready
    @Published private(set) var authRecoveryBanner: AuthRecoveryBanner?
    @Published private(set) var composerDisplayTarget: String?
    @Published private var publication: ComposerAttempts.Publication?
    @Published private(set) var selectedMessageBody: String?
    @Published private(set) var searchFocusRevision = 0

    func focusSearch() { searchFocusRevision += 1 }

    private var visit = 0
    private var revision = 0
    private var directoryRevision: DirectoryRevision?
    private var resolver: (scope: DirectoryCoverage.Scope, membership: DirectoryCoverage.Membership?)?
    @Published private var request: QueryRequest?
    @Published private var enrollment: Enrollment?
    @Published private(set) var enrollmentFeedback: EnrollmentFeedback?
    var enrollmentPending: Bool { enrollment != nil }
    func isEnrolling(_ selection: DirectorySelection) -> Bool { enrollment?.selection == selection }
    @Published private var bodyTransfer: Transfer?
    private var attemptedEagerBody: ActivityBodyTarget?
    private var excerptPrefill: Task<Void, Never>?
    @Published private var copyTransfer: (transfer: Transfer, clipboardRevision: Int)?
    enum ReaderAction { case loadOriginal, copy }
    struct ReaderFailure {
        let action: ReaderAction
        let message: String
    }
    @Published private(set) var readerFailure: ReaderFailure?
    var loadingOriginal: Bool { bodyTransfer != nil }
    var copyingOriginal: Bool { copyTransfer != nil }
    @Published private(set) var pendingActivityMutations: [String: ActivityMutation] = [:]
    private var attempts = ComposerAttempts()
    private var replyReviews: [String: ReplyReview] = [:]
    private var deferredReplyReads: [ActivityRowID: ReplyReview] = [:]
    private static let activityMutationLimit = 128
    private typealias ReplySource = (row: ActivityItem, scope: DirectoryQueryAttempt.Scope)
    private struct ParkedDraft {
        var draft: ComposerAttempts.Draft
        let display: String?
    }
    private var replySource: ReplySource?
    private var parkedDrafts: [ComposerAttempts.Owner: ParkedDraft] = [:]
    private var parkedRenames: [ComposerAttempts.Owner: (rename: InspectorRename, draft: AppStore.Draft)] = [:]
    var hasParkedDrafts: Bool { !parkedDrafts.isEmpty || !parkedRenames.isEmpty }

    private func currentDraftAuthority(_ hub: String) -> ControlFence? {
        guard let row = app?.hub(hub), row.hasEstablishedAuthority else { return nil }
        return ControlFence(row)
    }
    private var supportsLookup = false
    private var composerTimer: Timer?
    private var authorityByHub: [String: ControlFence] = [:]

    var showSettings: () -> Void = {}
    var copyText: (String) -> Bool = { _ in false }
    var clipboardRevision: () -> Int = { 0 }
    var queryScope: DirectoryQueryAttempt.Scope? {
        isOpen ? .init(visit: visit, revision: revision, surface: app?.querySurface(for: self) ?? .directory) : nil
    }
    var peers: [RemotePeer] { directory?.peers ?? [] }
    var activityRows: [ActivityItem] { activity?.activity ?? [] }
    var recipientDiscriminators: [ActivityRowID: String] { ActivityItem.recipientDiscriminators(in: activityRows) }
    var unreadSummary: String {
        let global = unreadCount.map { "\($0) unread" } ?? "Global unread count unavailable"
        return scopedUnreadCount.map { "\(global) · \($0) in this view" } ?? global
    }
    var hasActivitySnapshot: Bool { !queryPending && activityValidity == .current && activity?.activity_snapshot?.isEmpty == false }
    var directoryActionsAvailable: Bool { isOpen && query.mode == .directory && !queryPending && directory != nil }

    /// Only a complete, unfiltered All result can prove Mine is redundant.
    /// A filtered or partial page may conceal another account; keep the reset
    /// reachable when Mine is already selected.
    var showsDirectoryScopeFilter: Bool {
        guard query.mode == .directory else { return false }
        guard query.scope == .all, query.text.wrappedValue.trimmedWhitespace.isEmpty,
              selectedDirectoryType == .all, let directory, directoryCoverage?.status == .ok,
              directory.matched_count == directory.peers.count else { return true }
        return directory.peers.contains { $0.is_self_principal != true }
    }

    var localDiscoveryReason: DirectoryFrame.Page.LocalDiscoveryReason? { directory?.local_discovery_reason }
    var activityPageSize: Int { 80 }
    private static let remoteMCPHarness = "mcp"

    var selectedDirectoryType: DirectoryType {
        switch query.harnessMode {
        case "human": .people
        case "plugin": .harness(query.harness)
        default: .all
        }
    }

    func selectDirectoryType(_ type: DirectoryType) {
        var next = query
        switch type {
        case .all: (next.harness, next.harnessMode) = ("all", "all")
        case .people: (next.harness, next.harnessMode) = ("human", "human")
        case .harness(let id): (next.harness, next.harnessMode) = (id, "plugin")
        }
        changeQuery(next)
    }

    var directoryTypeMenu: CitoFilterMenuModel<DirectoryType> {
        let metadata = app?.menu.harnessByID.values.sorted { ($0.order, $0.id) < ($1.order, $1.id) } ?? []
        let agents: [CitoFilterMenuModel<DirectoryType>.Choice] = metadata.compactMap { type in
            guard type.id != "human", type.id != Self.remoteMCPHarness,
                  type.kind == nil || type.kind == "agent" || type.kind == "agent-harness" else { return nil }
            return .init(id: .harness(type.id), title: singleLineDisplayText(type.display_name))
        }
        var sections: [CitoFilterMenuModel<DirectoryType>.Section] = [
            .init(title: nil, choices: [.init(id: .people, title: "People")])
        ]
        if !agents.isEmpty { sections.append(.init(title: "Agent Apps", choices: agents)) }
        let remote = DirectoryType.harness(Self.remoteMCPHarness)
        if selectedDirectoryType == remote || app?.menu.harness(Self.remoteMCPHarness) != nil ||
            peers.contains(where: { $0.harness == Self.remoteMCPHarness }) {
            sections.append(.init(title: nil, choices: [.init(id: remote, title: NodePlacement.remoteMCPTitle)]))
        }
        return .init(reset: .init(id: .all, title: "All Types"), sections: sections)
    }

    /// Shared by Directory and Inbox; a reset-only menu never ends in a divider.
    var hubFilterMenu: CitoFilterMenuModel<String> {
        let hubs = (app?.hubs ?? []).filter(\.enabled).map {
            CitoFilterMenuModel<String>.Choice(id: $0.name, title: singleLineDisplayText($0.name))
        }
        return .init(reset: .init(id: "", title: "All Hubs"), sections: hubs.isEmpty ? [] : [.init(title: nil, choices: hubs)])
    }

    var deviceFilterMenu: CitoFilterMenuModel<DeviceScope> {
        var devices = deviceIDs
        if case .device(let id) = selectedDeviceScope, !devices.contains(id) { devices.append(id) }
        var sections: [CitoFilterMenuModel<DeviceScope>.Section] = []
        if !devices.isEmpty {
            sections.append(.init(title: nil, choices: devices.map { .init(id: .device($0), title: deviceTitle($0)) }))
        }
        if hasCloudPeers || selectedDeviceScope == .cloudRemoteMCP {
            sections.append(.init(title: nil, choices: [.init(id: .cloudRemoteMCP, title: NodePlacement.cloudGroupTitle)]))
        }
        return .init(reset: .init(id: .all, title: "All Devices"), sections: sections)
    }

    var deviceIDs: [OpaqueString] {
        var seen = Set<OpaqueString>()
        return peers.flatMap(\.attachedDeviceIDs).filter { seen.insert($0).inserted }
    }
    func deviceTitle(_ id: OpaqueString) -> String {
        if let title = deviceTitleIndex[id] { return title }
        if let handoff = deviceHandoff, handoff.id == id {
            let key = DeviceKey(hub: handoff.hub, host: id)
            return app?.deviceInventory[key]?.name.displayName ?? handoff.title
        }
        return deviceTitleWithSuffix("", id: id, collides: false)
    }

    func deviceName(for peer: RemotePeer) -> String {
        let placements = peer.placements
        if case .device(let id) = selectedDeviceScope, placements.contains(.device(id)) {
            return attachmentDeviceName(for: peer, id: id)
        }
        let primary = NodePlacement(hostID: peer.host_id)
        let devices = placements.compactMap(\.deviceID)
        if placements.contains(.hubHosted), selectedDeviceScope == .cloudRemoteMCP || primary == .hubHosted || devices.isEmpty {
            return peer.harness == "human" ? "Via Hub" : NodePlacement.remoteMCPTitle
        }
        if let id = primary?.deviceID, devices.contains(id) {
            return attachmentDeviceName(for: peer, id: id)
        }
        if let id = devices.first { return attachmentDeviceName(for: peer, id: id) }
        return deviceDisplayName(peer.host_name)
    }

    func senderLocation(for item: ActivityItem) -> (label: String, value: String)? {
        switch NodePlacement(hostID: item.fromHostId) {
        case .hubHosted:
            let source = item.from_harness == Self.remoteMCPHarness ? NodePlacement.remoteMCPTitle : singleLineDisplayText(item.from_host_name)
            return ("From", source.isEmpty ? "Via Hub" : "\(source) (via Hub)")
        case .device:
            let name = deviceDisplayName(item.from_host_name)
            return name.isEmpty ? nil : ("From device", name)
        case nil:
            let name = singleLineDisplayText(item.from_host_name)
            return name.isEmpty ? nil : ("From", name)
        }
    }

    private func attachmentDeviceName(for peer: RemotePeer, id: OpaqueString) -> String {
        if peer.is_self_principal == true, let hub = peer.hub,
           let row = app?.deviceInventory[.init(hub: hub, host: id)] { return row.name.displayName }
        let attachment = peer.attachments?.first { $0.placement == .device(id) }
        return deviceDisplayName(attachment?.display_name ?? peer.host_name)
    }

    @Published private var deviceTitleIndex: [OpaqueString: String] = [:]

    func refreshDeviceTitles() {
        // One physical-device filter can span multiple Hubs. Do not use one
        // Hub's custom name for rows attached on another Hub.
        var namesByHub: [OpaqueString: [String: String]] = [:]
        for peer in peers {
            let hub = peer.hub ?? ""
            for id in peer.attachedDeviceIDs where namesByHub[id]?[hub]?.isEmpty != false {
                namesByHub[id, default: [:]][hub] = attachmentDeviceName(for: peer, id: id)
            }
        }
        let names = namesByHub.mapValues { names in
            Set(names.values.filter { !$0.isEmpty }).sorted().joined(separator: " / ")
        }
        // Adjacent equal names suffice to detect case-insensitive collisions.
        let ordered = names.sorted { $0.value.caseInsensitiveCompare($1.value) == .orderedAscending }
        let next = Dictionary(uniqueKeysWithValues: ordered.indices.map { i in
            let (id, name) = ordered[i]
            let collides = (i > 0 && name.caseInsensitiveCompare(ordered[i - 1].value) == .orderedSame) ||
                (i + 1 < ordered.count && name.caseInsensitiveCompare(ordered[i + 1].value) == .orderedSame)
            return (id, deviceTitleWithSuffix(name, id: id, collides: collides))
        })
        if deviceTitleIndex != next { deviceTitleIndex = next }
    }
    private var hasCloudPeers: Bool { peers.contains { $0.placements.contains(.hubHosted) } }
    var showsDeviceFilter: Bool { selectedDeviceScope != .all || hasCloudPeers || deviceIDs.count >= 2 }
    var visiblePeers: [RemotePeer] {
        switch selectedDeviceScope {
        case .all: peers
        case .device(let id): peers.filter { $0.placements.contains(.device(id)) }
        case .cloudRemoteMCP: peers.filter { $0.placements.contains(.hubHosted) }
        }
    }

    func selectDeviceScope(_ scope: DeviceScope) {
        switch scope {
        case .device(let id) where !deviceIDs.contains(id): return
        case .cloudRemoteMCP where !hasCloudPeers: return
        default: break
        }
        deviceHandoff = nil
        if selectedDeviceScope != scope { selectedDeviceScope = scope }
    }

    func openDeviceDirectory(_ device: MenuStore.DirectoryDevice) {
        close()
        var next = Query()
        next.hub = device.hub
        changeQuery(next)
        deviceHandoff = device
        selectedDeviceScope = .device(device.id)
        open()
    }

    func open(mode: DirectoryMode = .directory) {
        if isOpen {
            if query.mode != mode { var next = query; next.mode = mode; changeQuery(next) }
            return
        }
        visit += 1
        query.mode = mode
        isOpen = true
        sendQuery(.openDirectory)
    }

    func close() {
        guard isOpen else { return }
        isOpen = false
        resolver = nil
        // Closing the view does not cancel writes already issued to the daemon.
        selectDeviceScope(.all)
        invalidatePage()
        app?.closeWorkspaceSubscriptionIfIdle()
    }

    func changeQuery(_ requested: Query) {
        var next = requested
        if next.filter == .sent && !supportsSent { next.filter = .me }
        guard query != next else { return }
        if next.hub != query.hub || next.mode != query.mode { selectDeviceScope(.all) }
        resolver = nil
        query = next
        revision += 1
        invalidatePage()
        sendQuery(.queryDirectory)
    }

    func refresh() {
        let offset = query.mode == .activity ? activity?.activity_offset : nil
        sendQuery(.queryDirectory, offset: offset.flatMap { $0 > 0 ? $0 : nil })
    }

    func resumeQuery() {
        guard let intent = deferredQuery else { return }
        sendQuery(intent.op, offset: intent.offset, snapshot: intent.snapshot,
                  restoreOffset: intent.restoreOffset, restoring: intent.selection)
    }

    func moveActivityPage(forward: Bool) {
        guard query.mode == .activity, let activity, !queryPending, activityValidity == .current else { return }
        let offset = activity.activity_offset ?? 0
        if forward {
            guard let next = activity.activity_next_offset, next > offset else { return }
            sendQuery(.queryDirectory, offset: next)
        } else if offset > 0 {
            let size = UInt64(activityPageSize)
            sendQuery(.queryDirectory, offset: offset > size ? offset - size : nil)
        }
    }

    private func sendQuery(_ op: OutboundOp, offset: UInt64? = nil, snapshot: String? = nil,
                           restoreOffset: UInt64? = nil, restoring selection: DirectorySelection? = nil) {
        guard let app, let scope = queryScope else { return }
        if !app.canDispatchQuery(from: self) {
            let verb = deferredQuery?.op == .openDirectory ? .openDirectory : op
            deferredQuery = .init(op: verb, offset: offset, snapshot: snapshot, restoreOffset: restoreOffset,
                                  selection: selection)
            return
        }
        deferredQuery = nil
        var fields: [String: Any] = ["hub": query.hub, "query": query.text.wrappedValue, "mode": query.mode.rawValue,
                                    "scope": query.scope.rawValue, "filter": query.filter.rawValue,
                                    "harness": query.harness, "harness_mode": query.harnessMode]
        if let offset, let snapshot = snapshot ?? activity?.activity_snapshot {
            fields["activity_offset"] = offset
            fields["activity_snapshot"] = snapshot
        }
        if let id = app.submit(.init(op, fields: fields), directory: scope) {
            let restoredSelection: DirectorySelection?
            if let selection { restoredSelection = selection }
            else if let directorySelection { restoredSelection = directorySelection }
            else if let enrolledSelection = enrollment?.selection { restoredSelection = enrolledSelection }
            else { restoredSelection = request?.selection }
            request = .init(id: id, selector: query, scope: scope, offset: fields["activity_offset"] as? UInt64,
                            restoreOffset: restoreOffset, selection: restoredSelection)
            app.ownQuery(id, for: self)
            if error != nil { error = nil }
        } else {
            retireQuery()
            error = "Could not load the requested page. Refresh to try again."
        }
    }

    private func retireEnrollment() {
        if let enrollment { app?.retire(enrollment.id) }
        enrollment = nil
        enrollmentFeedback = nil
    }

    private func invalidatePage() {
        retireEnrollment()
        clearPage()
    }

    private func retireQuery() {
        if let request { app?.retire(request.id) }
        request = nil
        deferredQuery = nil
    }

    private func clearPage() {
        retireQuery()
        deviceTitleIndex.removeAll()
        if directory != nil { directory = nil }
        if directoryCoverage != nil { directoryCoverage = nil }
        if directorySelection != nil { directorySelection = nil }
        clearActivityPage()
        if error != nil { error = nil }
    }

    private func clearActivityPage() {
        if activity != nil { activity = nil }
        excerptPrefill?.cancel()
        excerptPrefill = nil
        if activityValidity != .current { activityValidity = .current }
        selectActivity(nil)
    }

    /// A fresh frame is authoritative even when it omits the capability.
    private func acceptActivityCapability(_ page: ActivityPage) -> Bool {
        let available = page.activity_supports_sent == true
        if supportsSent != available { supportsSent = available }
        guard query.filter == .sent, !available else { return true }
        var next = query
        next.filter = .me
        changeQuery(next)
        return false
    }

    func applySnapshot(_ snapshot: StateFrame.Snapshot, activity page: ActivityPage) {
        let recovery = Self.projectAuthRecovery(snapshot.hubs)
        if authRecoveryBanner != recovery { authRecoveryBanner = recovery }
        supportsLookup = snapshot.composer_reconcile_only == true
        let next = Dictionary(snapshot.hubs.filter(\.enabled).map { ($0.name, ControlFence($0)) }, uniquingKeysWith: { _, last in last })
        let changed = authorityByHub.keys.filter { key in
            guard let before = authorityByHub[key], let after = next[key] else { return true }
            return !before.sharesDraftAuthority(with: after)
        }
        for key in changed { attempts.invalidate(hub: key) }
        if !changed.isEmpty {
            replyReviews = replyReviews.filter { !changed.contains($0.value.authority.hub) }
            deferredReplyReads = deferredReplyReads.filter { !changed.contains($0.key.signal.hub) }
            scheduleComposerExpiry()
        }
        if let publication, changed.contains(publication.authority.hub) { self.publication = nil }
        if let activeDraft, draft == nil, app?.draftEditFenceActive == false { parkComposer(activeDraft) }
        synchronizeInspectorRename()
        if let draft, changed.contains(draft.pin.authority.hub) {
            composerStatus = .blocked("The Hub or account changed. Your draft is preserved.")
        }
        let installed = Set(snapshot.hubs.map(\.name))
        parkedDrafts = parkedDrafts.filter { installed.contains($0.key.hub) }
        parkedRenames = parkedRenames.filter { installed.contains($0.key.hub) }
        restoreAvailableComposer()
        let added = next.keys.filter { authorityByHub[$0] == nil }
        let scopeAuthorityChanged = (changed + added).contains(where: observesHub)
        if let enrollment, next[enrollment.authority.hub] != enrollment.authority { retireEnrollment() }
        authorityByHub = next
        attempts.didReceiveLiveState()
        var changedRevision = false
        var membershipChanged = false
        if let new = snapshot.directory_revision {
            let old = directoryRevision
            directoryRevision = new
            if let resolver, let membership = resolver.membership {
                membershipChanged = Set((old?.order ?? []).filter(membership.includes).map(OpaqueString.init(wrappedValue:))) !=
                    Set(new.order.filter(membership.includes).map(OpaqueString.init(wrappedValue:)))
                changedRevision = resolver.scope.hubs.contains { old?.by_hub[$0] != new.by_hub[$0] }
            } else if let resolver, resolver.scope.all_hubs != true {
                changedRevision = resolver.scope.hubs.contains { old?.by_hub[$0] != new.by_hub[$0] }
            } else if let resolver {
                // An unchanged search can acquire a different meaning when a Hub name appears or disappears.
                membershipChanged = Set(resolver.scope.hubs.map(OpaqueString.init(wrappedValue:))) !=
                    Set(new.order.map(OpaqueString.init(wrappedValue:)))
                changedRevision = old != new
            } else if query.mode == .activity, !query.hub.isEmpty {
                changedRevision = old?.by_hub[query.hub] != new.by_hub[query.hub]
            } else {
                changedRevision = old != new
            }
        }
        guard acceptActivityCapability(page) else { return }
        if isOpen && (scopeAuthorityChanged || membershipChanged) {
            if membershipChanged { resolver = nil }
            revision += 1
            invalidatePage()
            sendQuery(.queryDirectory)
        } else if isOpen, query.mode == .directory, changedRevision {
            let selection = directorySelection ?? request?.selection
            retireQuery()
            revision += 1
            if let scope = queryScope { enrollment?.scope = scope }
            sendQuery(.queryDirectory, restoring: selection)
        } else if isOpen, query.mode == .activity, changedRevision, !queryPending,
                  !activityMatches(page) || page != activity {
            // Sender/route metadata can change without changing the Activity token.
            let token = activity?.activity_snapshot.map(OpaqueString.init(wrappedValue:))
            activityValidity = .revoked(incomingSnapshot: token)
            refresh()
        }
    }

    private func observesHub(_ name: String) -> Bool {
        if query.mode == .activity { return query.hub.isEmpty || query.hub == name }
        guard let resolver, resolver.scope.all_hubs != true else { return true }
        return resolver.scope.constraint == .resolved && resolver.scope.hubs.contains(name)
    }

    private func updateResolver(_ scope: DirectoryCoverage.Scope?, membership: DirectoryCoverage.Membership?) {
        guard query.mode == .directory, let scope else { return }
        resolver = (scope, membership)
    }

    func applyDirectory(_ page: DirectoryFrame, request id: String) {
        guard let request, request.id == id, request.scope == queryScope, request.selector == query else { return }
        guard acceptActivityCapability(page.activity) else { return }
        if query.mode == .activity {
            guard activityMatches(page.activity), (page.activity.activity_offset ?? 0) == (request.offset ?? 0) else {
                if activityValidity != .current { clearActivityPage() }
                error = "Activity changed. Refresh to review the latest page."
                return
            }
            if let desired = request.restoreOffset, let token = page.activity.activity_snapshot,
               let total = page.activity.activity_total, total > activityPageSize {
                let size = UInt64(activityPageSize)
                let offset = min(desired, UInt64(total - 1) / size * size)
                if offset > 0 {
                    sendQuery(.queryDirectory, offset: offset, snapshot: token)
                    return
                }
            }
            applyActivity(page.activity)
        } else {
            guard page.selector.query.map(OpaqueString.init(wrappedValue:)) == query.text,
                  page.selector.scope == query.scope.rawValue, page.selector.harness == query.harness,
                  page.selector.harness_mode == nil || page.selector.harness_mode == query.harnessMode else {
                resolver = nil
                deviceTitleIndex.removeAll()
                if directory != nil { directory = nil }
                if directorySelection != nil { directorySelection = nil }
                error = "The Directory reply did not match this search. Refresh to try again."
                return
            }
            if directory != page.directory {
                directory = page.directory
                refreshDeviceTitles()
            }
            let coverage = page.directory?.coverage(for: query.hub)
            if directoryCoverage != coverage { directoryCoverage = coverage }
            updateResolver(page.directory?.effective_scope, membership: page.directory?.directory_membership)
            let selection = directorySelection ?? request.selection
            switch selection {
            case .peer(let id) where visiblePeers.contains(where: { $0.routeID.utf8.elementsEqual(id.wrappedValue.utf8) }):
                if directorySelection != selection { directorySelection = selection }
            case .candidate(let hub, let harness, let session) where visibleCandidates.contains(where: {
                $0.hub == hub && $0.harness == harness && $0.session_id.utf8.elementsEqual(session.wrappedValue.utf8)
            }):
                if directorySelection != selection { directorySelection = selection }
            default:
                if directorySelection != nil { directorySelection = nil }
            }
        }
    }

    func applyPassiveActivity(_ page: ActivityPage) {
        guard page.activity != nil, acceptActivityCapability(page), let activity, activityMatches(page) else { return }
        // State carries only page one, but its token covers every page. Keep the
        // Reader mounted without authorizing actions until a correlated reply.
        let incoming = page.activity_snapshot.map(OpaqueString.init(wrappedValue:))
        let baseline = switch activityValidity {
        case .current: activity.activity_snapshot.map(OpaqueString.init(wrappedValue:))
        case .revoked(let snapshot): snapshot
        }
        guard incoming != baseline else { return }
        activityValidity = .revoked(incomingSnapshot: incoming)
        let offset = request?.offset ?? deferredQuery?.offset ?? activity.activity_offset ?? 0
        // Only the passive token attests to the latest page membership. Never
        // mount its page-one rows directly over a selected later page.
        if offset > 0, let total = page.activity_total, total > activityPageSize, let incoming {
            let size = UInt64(activityPageSize)
            sendQuery(.queryDirectory, offset: min(offset, UInt64(total - 1) / size * size), snapshot: incoming.wrappedValue)
        } else {
            sendQuery(.queryDirectory)
        }
        if !queryPending { clearActivityPage() }
    }

    func reviewApproval(_ approval: ManagementApproval) {
        var next = query
        next.mode = .activity
        if !next.hub.isEmpty, next.hub != approval.hub { next.hub = approval.hub }
        changeQuery(next)
        approvalReview = .init(approval: approval.id)
    }

    private func activityMatches(_ page: ActivityPage) -> Bool {
        query.mode == .activity && page.activity != nil && page.activity_hub == query.hub &&
            page.activity_filter == query.filter.rawValue && page.activity_query.map(OpaqueString.init(wrappedValue:)) == query.text
    }

    private func applyActivity(_ page: ActivityPage) {
        let previous = selectedActivity.flatMap { id in activityRows.first { ActivityRowID($0) == id } }
        if activity != page {
            if activity?.activity?.map(\.message) != page.activity?.map(\.message) {
                excerptPrefill?.cancel()
                excerptPrefill = ActivityExcerpt.prefill(page.activity ?? [])
            }
            activity = page
        }
        if activityValidity != .current { activityValidity = .current }
        guard let id = selectedActivity else { return }
        guard let next = activityRows.first(where: { ActivityRowID($0) == id }) else { selectActivity(nil); return }
        guard let previous else {
            if next.body_generation != nil || next.row_generation != nil { resetSelectedActivityBody() }
            return
        }
        if ActivityBodyTarget(previous) != ActivityBodyTarget(next) || previous.message_truncated != next.message_truncated ||
            !previous.message.utf8.elementsEqual(next.message.utf8) || !previous.created_at.utf8.elementsEqual(next.created_at.utf8) {
            resetSelectedActivityBody()
        }
    }

    func settle(_ result: ReceiptTracker.Settlement, failure: ErrorFrame? = nil) {
        let receipt = result.receipt
        if let current = request, result.requestID == current.id, current.scope == queryScope {
            request = nil
            switch result.outcome {
            case .committed, .accepted: break
            case .failed, .unknown, .authorityChanged:
                if result.outcome == .authorityChanged {
                    retireEnrollment()
                    resolver = nil
                    if query.mode == .activity { clearActivityPage() }
                } else {
                    updateResolver(failure?.effective_scope, membership: failure?.directory_membership)
                }
                if let offset = current.offset, receipt?.error_code == .staleGeneration {
                    sendQuery(.queryDirectory, restoreOffset: offset)
                } else if result.followUp == .retryDirectory(current.scope) {
                    sendQuery(.queryDirectory, offset: current.offset, restoreOffset: current.restoreOffset,
                              restoring: current.selection)
                } else {
                    if query.mode == .directory {
                        deviceTitleIndex.removeAll()
                        if directory != nil { directory = nil }
                        if directoryCoverage != nil { directoryCoverage = nil }
                        if directorySelection != nil { directorySelection = nil }
                    }
                    if query.mode == .directory, let failure, let scope = failure.effective_scope {
                        let outcome = failure.query_outcome ?? .init(status: .unavailable, detail: receipt?.error)
                        directoryCoverage = scope.coverage(for: query.hub, outcome: outcome, rows: failure.hub_outcomes,
                                                           warnings: failure.warnings)
                    } else { error = receipt?.error ?? "Could not load the requested page. Refresh to try again." }
                }
            }
            // A decoded matching page restores validity in applyActivity. Only
            // an outstanding retry may keep a revoked page on screen otherwise.
            if !queryPending, activityValidity != .current { clearActivityPage() }
        }
        settleInspectorRename(result)
        if let enrollment, result.requestID == enrollment.id {
            self.enrollment = nil
            // A matching refresh may no longer list the candidate (it may now be a peer).
            // An explicit selection change revokes only the composer handoff.
            let selectionMatches = directorySelection == enrollment.selection ||
                (directorySelection == nil && (!queryPending || request?.selection == enrollment.selection))
            if enrollment.scope == queryScope, let app,
               app.hub(enrollment.authority.hub).map({ ControlFence($0) }) == enrollment.authority {
                if result.outcome == .committed, let target = receipt?.scoped_id, !target.isEmpty,
                   let address = receipt?.display_address, !address.isEmpty, receipt?.hub == enrollment.authority.hub {
                    if !enrollment.composeOnCommit || !selectionMatches ||
                        !openComposer(hub: enrollment.authority.hub, target: target, display: address) {
                        enrollmentFeedback = .init(message: "Listening as \(singleLineDisplayText(address)).", confirmed: true)
                    }
                } else {
                    let fallback = result.outcome == .failed ? "Listening was refused." : "Listening could not be confirmed."
                    enrollmentFeedback = .init(message: receipt?.error ?? fallback, confirmed: false)
                }
            }
        }
        if let transfer = bodyTransfer, transfer.request == result.requestID {
            bodyTransfer = nil
            if isCurrent(transfer), selectedMessageBody == nil {
                readerFailure = .init(action: .loadOriginal, message: receipt?.error ?? "Could not confirm that the original was loaded.")
            } else if activityValidity != .current, attemptedEagerBody == transfer.target {
                attemptedEagerBody = nil
            }
        }
        if let transfer = copyTransfer?.transfer, transfer.request == result.requestID {
            copyTransfer = nil
            if isCurrent(transfer) {
                readerFailure = .init(action: .copy, message: receipt?.error ?? "Could not confirm that the original was copied.")
            }
        }
        let action: String
        switch result.op {
        case .ackSignals: action = "Mark Read"
        case .markActivityRead: action = "Mark All Read"
        case .clearActivityHistoryProtected: action = "Clear History"
        case .clearActivityHistory: action = "Remove"
        default: return
        }
        let mutation = pendingActivityMutations.removeValue(forKey: result.requestID)
        if mutation != nil { flushReplyReads() }
        let origin = mutation?.origin
        guard isOpen, query.mode == .activity, result.op != .clearActivityHistory || origin == queryScope else { return }
        switch result.outcome {
        case .accepted: return
        case .failed, .authorityChanged:
            guard let origin, queryScope == origin else { return }
        case .committed, .unknown: break
        }
        if activityValidity == .current {
            let token = activity?.activity_snapshot.map(OpaqueString.init(wrappedValue:))
            activityValidity = .revoked(incomingSnapshot: token)
        }
        if !queryPending { refresh() }
        // Starting a query clears the page error. Publish the refusal afterwards.
        if result.outcome == .failed || result.outcome == .authorityChanged {
            // Another write may already have acknowledged or removed this reply's parent.
            if mutation?.acknowledgingReply == true, receipt?.error_code == .staleGeneration { return }
            let detail = singleLineDisplayText(receipt?.error ?? "")
            error = "\(action): No change was made. Review the refreshed counts and items before retrying." +
                (detail.isEmpty ? "" : " \(detail)")
        }
    }

    private static func projectAuthRecovery(_ hubs: [Hub]) -> AuthRecoveryBanner? {
        let affected = hubs.filter { $0.enabled && $0.readiness.requiresAuthentication }
        guard let hub = affected.first else { return nil }
        if affected.count > 1 {
            return .init(message: "\(affected.count) Hubs need attention — messages from those Hubs are paused.", action: .openHubs)
        }
        let fence = ControlFence(hub)
        switch hub.readiness {
        case .oidcSignIn:
            return .init(message: "\(hub.name) sign-in expired — messages from this Hub are paused.", action: .signIn(fence))
        case .oidcRoleDenied:
            return .init(message: "\(hub.name) requires a different account.", action: .switchAccount(fence))
        case .tokenMissing, .tokenRejected, .anonymousRejected:
            return .init(message: "\(hub.name) access needs attention — messages from this Hub are paused.", action: .manage(fence))
        case .connected, .connecting, .disabled, .offline:
            return nil
        }
    }

    func recoverAuthentication(_ banner: AuthRecoveryBanner) {
        guard banner == authRecoveryBanner, let app, !app.draftEditFenceActive else { return }
        switch banner.action {
        case .openHubs: app.settings.showHubs()
        case .manage(let fence):
            guard app.hub(fence.hub).map({ ControlFence($0) }) == fence else { return }
            app.settings.manageHub(fence.hub)
        case .signIn(let fence), .switchAccount(let fence):
            guard let hub = app.hub(fence.hub), ControlFence(hub) == fence, let recovery = hub.readiness.recovery else { return }
            if let auth = app.settings.hubAuthState(for: hub.name), !auth.canOpenBrowser || auth.browserOpenFailed {
                app.settings.showHubs()
            } else {
                app.settings.accessHub(hub, action: recovery)
            }
        }
    }

    var directoryRecoveries: [DirectoryRecovery] {
        guard let coverage = directoryCoverage, let app else { return [] }
        if coverage.status == .unknown || coverage.status == .conflict {
            if !query.text.wrappedValue.isEmpty { return [.clearSearch] }
            return query.hub.isEmpty ? [] : [.clearFilter]
        }
        return coverage.failures.map { failure in
            if failure.status == .auth_required, let hub = app.hub(failure.hub),
               let action = hub.authenticationAction {
                return .authenticate(ControlFence(hub), action)
            }
            return .settings(failure.hub)
        }
    }

    func recoverDirectory(_ action: DirectoryRecovery) {
        guard let app, !app.draftEditFenceActive, directoryRecoveries.contains(action) else { return }
        var next = query
        switch action {
        case .clearSearch: next.text = .init(wrappedValue: "")
        case .clearFilter: next.hub = ""
        case .settings(let name):
            app.settings.open(tab: .hubs, hub: name)
            showSettings()
            return
        case .authenticate(let fence, let recovery):
            guard let hub = app.hub(fence.hub), ControlFence(hub) == fence else { return }
            app.settings.open(tab: .hubs, hub: fence.hub)
            showSettings()
            app.settings.accessHub(hub, action: recovery)
            return
        }
        changeQuery(next)
        focusSearch()
    }

    var directoryEmptyText: String {
        if queryPending { return "Searching…" }
        guard let coverage = directoryCoverage else { return "Search results could not be verified." }
        if let notice = coverage.notice { return notice }
        if (directory?.matched_count ?? 0) > peers.count { return "No matches in the displayed results." }
        return "No matching sessions or people."
    }

    var visibleCandidates: [DirectoryCandidate] {
        selectedDeviceScope == .all ? directory?.local_candidates ?? [] : []
    }

    var directoryActionPeer: RemotePeer? {
        guard directoryActionsAvailable else { return nil }
        switch directorySelection {
        case .peer(let id): return visiblePeers.first { $0.routeID.utf8.elementsEqual(id.wrappedValue.utf8) }
        case .candidate: return nil
        case nil:
            let peers = visiblePeers
            guard peers.count == 1, visibleCandidates.isEmpty else { return nil }
            // Don't infer uniqueness from a truncated page.
            guard (directory?.matched_count ?? self.peers.count) <= self.peers.count else { return nil }
            return peers.first
        }
    }

    /// Consume Escape before the window's navigation/close behavior. A reply belongs to Inbox.
    func handleDirectoryEscape(searchFocused: Bool, cancelRename: () -> Bool) -> Bool {
        guard isOpen, query.mode == .directory else { return false }
        let hasSearch = !query.text.wrappedValue.isEmpty
        if !(searchFocused && hasSearch) {
            if cancelRename() { return true }
            if let draft, draft.pin.origin.mode == .directory {
                requestComposerDismissal()
                return true
            }
        }
        guard hasSearch else { return false }
        var next = query
        next.text = .init(wrappedValue: "")
        changeQuery(next)
        return true
    }

    func requestComposerDismissal() {
        guard let app, let draft, !app.draftEditFenceActive, composerStatus != .sending else { return }
        if draft.text.isEmpty { closeComposer(); return }
        let current = { [weak self, weak app] in
            self?.draft?.pin == draft.pin && self?.draft?.text.utf8.elementsEqual(draft.text.utf8) == true &&
                self?.composerStatus != .sending && app?.draftEditFenceActive == false
        }
        app.enqueue(.init(surface: draft.pin.origin.mode == .directory ? .directory : .inbox,
                          title: "Discard this message draft?", detail: "Your unsent text will be lost.",
                          acceptTitle: "Discard Draft", defaultAction: .cancel, destructive: true,
                          isCurrent: current, complete: { [weak self] in if $0 { self?.closeComposer() } }))
    }

    func selectDirectory(_ selection: DirectorySelection?) {
        guard selection != directorySelection else { return }
        if enrollment?.composeOnCommit == true { enrollment?.composeOnCommit = false }
        request?.selection = selection
        deferredQuery?.selection = selection
        directorySelection = selection
    }

    var copyFeedback: CopyFeedback? { app?.copyFeedback }

    static func addressCopyKey(_ scopedID: String) -> CopyFeedbackKey {
        .init(endpoint: .peer(.init(wrappedValue: scopedID)), action: .address)
    }

    func canMessage(_ peer: RemotePeer) -> Bool {
        guard let app, !app.draftEditFenceActive, directoryActionsAvailable,
              let live = visiblePeers.first(where: { $0.routeID.utf8.elementsEqual(peer.routeID.utf8) }),
              let hub = live.hub else { return false }
        return live.canMessage && app.hub(hub)?.readiness == .connected
    }

    @discardableResult
    func copyAddress(_ peer: RemotePeer) -> Bool {
        guard let app, directoryActionsAvailable,
              let live = visiblePeers.first(where: { $0.routeID.utf8.elementsEqual(peer.routeID.utf8) }),
              live.directoryCopyAddress.utf8.elementsEqual(peer.directoryCopyAddress.utf8), !live.directoryCopyAddress.isEmpty,
              app.copyFeedback.perform(Self.addressCopyKey(live.routeID), copy: { copyText(live.directoryCopyAddress) }) else { return false }
        app.emit(.init(.recordDirectoryReference, fields: ["scoped_id": live.routeID]))
        return true
    }

    private func attachment(for peer: RemotePeer) -> ChannelAttachment? {
        let host: OpaqueString
        switch selectedDeviceScope {
        case .cloudRemoteMCP: return nil
        case .device(let selected): host = selected
        case .all:
            let placements = Set(peer.placements)
            guard placements.count == 1, let only = placements.first?.deviceID else { return nil }
            host = only
        }
        let matches = (peer.attachments ?? []).filter { $0.placement?.deviceID == host }
        guard matches.count == 1 else { return nil }
        return matches.first
    }

    func directoryListenMode(_ peer: RemotePeer) -> ChannelAttachment.ListenMode? {
        attachment(for: peer)?.listenMode
    }

    private func controlTarget(_ control: DirectoryControl, for peer: RemotePeer) -> DirectoryControlTarget? {
        guard peer.is_self_principal == true, !peer.listener_id.isEmpty, let name = peer.hub,
              let hub = app?.hub(name), let authority = hub.action_authority, authority.hub == name,
              authority.instance?.isEmpty == false else { return nil }
        let listener = OpaqueString(wrappedValue: peer.listener_id)
        let local: DirectoryControlTarget.Route? = {
            guard let binding = peer.local_binding, binding.status == "ACTIVE",
                  binding.listener_id.utf8.elementsEqual(peer.listener_id.utf8),
                  let session = peer.session_id, !session.isEmpty else { return nil }
            return .local(binding, session: .init(wrappedValue: session))
        }()
        switch control {
        case .visibility:
            guard hub.readiness == .connected, hub.supportsSessionVisibility, peer.can_set_scope == true,
                  let generation = peer.scopeGeneration, !generation.wrappedValue.isEmpty else { return nil }
            return .init(hub: authority, listener: listener, route: .visibility(generation, binding: peer.local_binding, scope: peer.scope))
        case .rename:
            guard hub.readiness == .connected, peer.can_rename == true else { return nil }
            guard let route = peer.nodeRenameReview.map(DirectoryControlTarget.Route.reviewed) ?? local else { return nil }
            return .init(hub: authority, listener: listener, route: route)
        case .listenMode, .stop:
            guard peer.harness != "human", (control == .stop ? peer.can_stop : peer.can_pin) == true,
                  let attachment = attachment(for: peer), let host = attachment.placement?.deviceID,
                  control == .stop || attachment.listenMode != nil else { return nil }
            let route: DirectoryControlTarget.Route
            if hub.readiness == .connected, let review = attachment.attachmentReview { route = .reviewed(review) }
            else if attachment.is_local, let local { route = local }
            else { return nil }
            return .init(hub: authority, listener: listener, route: route, host: host,
                         mode: control == .listenMode ? attachment.listenMode : nil)
        }
    }

    private func currentControl(_ control: DirectoryControl, for peer: RemotePeer) -> DirectoryControlTarget? {
        guard directoryActionsAvailable, app?.draftEditFenceActive == false,
              let target = controlTarget(control, for: peer) else { return nil }
        let matches = visiblePeers.filter { $0.hub == peer.hub && $0.routeID.utf8.elementsEqual(peer.routeID.utf8) }
        guard matches.count == 1, let live = matches.first, controlTarget(control, for: live) == target else { return nil }
        return target
    }

    func canControl(_ control: DirectoryControl, peer: RemotePeer) -> Bool {
        currentControl(control, for: peer) != nil
    }

    private func submitControl(_ target: DirectoryControlTarget, peer: RemotePeer,
                               title: String? = nil, visibility: SessionVisibility? = nil) -> String? {
        guard let app, let name = target.hub.hub, let hub = app.hub(name),
              hub.action_authority == target.hub,
              directorySelection == .peer(.init(wrappedValue: peer.routeID)) else { return nil }
        let listener = target.listener.wrappedValue
        let verb: ControlCommand.AttachmentAction = target.mode.map { $0 == .manual ? .unpin : .pin } ?? .stop
        var fields: [String: Any] = ["hub": name, "listener_id": listener, "expected_authority": target.hub.wireValue]
        let op: OutboundOp
        switch target.route {
        case .reviewed(let review):
            let command: ControlCommand
            if let host = target.host { command = .attachment(listenerID: listener, hostID: host.wrappedValue, action: verb) }
            else if let title { command = .node(listenerID: listener, action: .rename(title: title)) }
            else { return nil }
            guard let wire = command.wireValue else { return nil }
            fields["command"] = wire
            fields["expected_node_control"] = review.wireValue
            op = .control
        case .local(let binding, let session):
            fields["expected_binding"] = binding.wireValue
            fields["harness"] = peer.harness
            fields["session_id"] = session.wrappedValue
            fields["host_id"] = target.host?.wrappedValue
            if let title { fields["title"] = title; op = .renameSession }
            else if verb == .stop { op = .unlistenSession }
            else { fields["listen_mode"] = verb == .pin ? "manual" : "auto"; op = .setListenMode }
        case .visibility(let generation, let binding, let scope):
            guard let visibility, visibility.rawValue != scope else { return nil }
            fields["scope"] = visibility.rawValue
            fields["expected_scope_generation"] = generation.wrappedValue
            fields["expected_binding"] = binding?.wireValue as Any? ?? NSNull()
            op = .setScope
        }
        // The daemon reviews the submitted Node/binding. Presentation can move
        // off this row while the write is in flight; correlate against its Hub.
        let fence = ControlFence(hub)
        return app.submit(.init(op, fields: fields), fence: { [weak app] in
            app?.hub(name)?.action_authority == target.hub ? fence : nil
        })
    }

    func changeDirectoryVisibility(_ visibility: SessionVisibility, peer: RemotePeer) {
        guard let target = currentControl(.visibility, for: peer) else { return }
        _ = submitControl(target, peer: peer, visibility: visibility)
    }

    func toggleDirectoryListenMode(_ peer: RemotePeer) {
        guard let target = currentControl(.listenMode, for: peer) else { return }
        _ = submitControl(target, peer: peer)
    }

    func requestDirectoryStop(_ peer: RemotePeer, title: String) {
        guard let app, let target = currentControl(.stop, for: peer), let scope = queryScope else { return }
        let current = { [weak self] in
            self?.queryScope?.visit == scope.visit && self?.directorySelection == .peer(.init(wrappedValue: peer.routeID)) &&
                self?.currentControl(.stop, for: peer) == target
        }
        app.enqueue(.init(surface: .directory, title: "Stop this session?",
                          detail: "\(title) will stop listening on \(deviceName(for: peer)).", acceptTitle: "Stop Session",
                          defaultAction: .cancel, destructive: true, isCurrent: current,
                          complete: { [weak self] in if $0 && current() { _ = self?.submitControl(target, peer: peer) } }))
    }

    func beginInspectorRename(_ peer: RemotePeer) {
        synchronizeInspectorRename()
        guard let app, inspectorRename == nil, app.drafts[.rename] == nil,
              let target = currentControl(.rename, for: peer),
              let owner = peer.hub.flatMap(currentDraftAuthority).flatMap(ComposerAttempts.Owner.init),
              directorySelection == .peer(.init(wrappedValue: peer.routeID)) else { return }
        if let parked = parkedRenames[owner] {
            if parked.rename.owns(peer) { restoreInspectorRename(owner) }
            return
        }
        guard app.edit(.rename, text: peer.title ?? "", original: peer.title ?? ""),
              let draft = app.drafts[.rename] else { return }
        inspectorRename = .init(peer: peer, generation: draft.generation, owner: owner, target: target)
    }

    func inspectorRenameText(for peer: RemotePeer) -> AppStore.Draft? {
        guard let rename = inspectorRename, rename.owns(peer), let app,
              currentDraftAuthority(rename.owner.hub).flatMap(ComposerAttempts.Owner.init) == rename.owner,
              let draft = app.drafts[.rename], draft.generation == rename.generation else { return nil }
        return draft
    }

    func editInspectorRename(_ value: String, peer: RemotePeer) {
        guard inspectorRename?.pending == false, inspectorRenameText(for: peer) != nil else { return }
        if app?.edit(.rename, text: value) == true { inspectorRename?.failure = nil }
    }

    private func inspectorRenameTarget(for peer: RemotePeer) -> DirectoryControlTarget? {
        guard let rename = inspectorRename, let target = currentControl(.rename, for: peer),
              target.listener == rename.target.listener, target.route == rename.target.route,
              peer.title.map(OpaqueString.init(wrappedValue:)) == rename.peer.title.map(OpaqueString.init(wrappedValue:)) else { return nil }
        return target
    }

    func canSaveInspectorRename(_ peer: RemotePeer) -> Bool {
        guard inspectorRename?.pending == false, let text = inspectorRenameText(for: peer), text.dirty,
              inspectorRenameTarget(for: peer) != nil else { return false }
        return !text.text.wrappedValue.trimmedWhitespace.isEmpty && text.text.wrappedValue.unicodeScalars.count <= 128
    }

    func saveInspectorRename(_ peer: RemotePeer) {
        guard canSaveInspectorRename(peer), let target = inspectorRenameTarget(for: peer), let draft = inspectorRenameText(for: peer),
              let id = submitControl(target, peer: peer, title: draft.text.wrappedValue) else { return }
        inspectorRename?.failure = nil
        inspectorRename?.submission = (id, draft)
    }

    @discardableResult
    func cancelInspectorRename() -> Bool {
        guard let app, !app.draftEditFenceActive, let rename = inspectorRename, !rename.pending,
              inspectorRenameText(for: rename.peer) != nil else { return false }
        app.discard(.rename)
        inspectorRename = nil
        return true
    }

    private func synchronizeInspectorRename() {
        guard let app, !app.draftEditFenceActive else { return }
        if var rename = inspectorRename, inspectorRenameText(for: rename.peer) == nil {
            if let draft = app.drafts[.rename], draft.generation == rename.generation {
                if let submission = rename.submission {
                    app.retire(submission.id)
                    rename.submission = nil
                    rename.failure = "Rename could not be confirmed. Refresh before trying again."
                }
                if draft.dirty { parkedRenames[rename.owner] = (rename, draft) }
                app.discard(.rename)
            }
            inspectorRename = nil
        }
        let owners = parkedRenames.keys.filter { currentDraftAuthority($0.hub).flatMap(ComposerAttempts.Owner.init) == $0 }
        if owners.count == 1, let owner = owners.first { restoreInspectorRename(owner) }
    }

    private func restoreInspectorRename(_ owner: ComposerAttempts.Owner) {
        guard inspectorRename == nil, let app, app.drafts[.rename] == nil, var parked = parkedRenames[owner],
              app.edit(.rename, text: parked.draft.text.wrappedValue, original: parked.draft.original.wrappedValue),
              let draft = app.drafts[.rename] else { return }
        parked.rename.generation = draft.generation
        inspectorRename = parked.rename
        parkedRenames[owner] = nil
    }

    private func settleInspectorRename(_ result: ReceiptTracker.Settlement) {
        guard let rename = inspectorRename, let submission = rename.submission, submission.id == result.requestID else { return }
        inspectorRename?.submission = nil
        if result.outcome == .committed, let receipt = result.receipt, !receipt.failed, receipt.ok == true,
           receipt.target?.hub == rename.peer.hub,
           receipt.target?.listener_id?.utf8.elementsEqual(rename.target.listener.wrappedValue.utf8) == true {
            app?.commit(.rename, submitted: submission.draft)
            if app?.drafts[.rename]?.generation != rename.generation { inspectorRename = nil }
        } else {
            inspectorRename?.failure = result.receipt?.error ?? "Rename could not be confirmed. Refresh before trying again."
        }
    }

    func canListen(_ candidate: DirectoryCandidate) -> Bool {
        guard let app, directoryActionsAvailable, !app.draftEditFenceActive,
              visibleCandidates.contains(candidate), candidate.canListen, let hub = app.hub(candidate.hub) else { return false }
        return hub.readiness == .connected && hub.action_authority != nil && candidate.blockedRoute(hub.readiness) == nil
    }

    func listen(_ candidate: DirectoryCandidate, compose: Bool = false) {
        let selection = DirectorySelection.candidate(hub: candidate.hub, harness: candidate.harness,
                                                       session: .init(wrappedValue: candidate.session_id))
        guard canListen(candidate), let app, let scope = queryScope,
              !compose || directorySelection == selection, enrollment == nil,
              let hub = app.hub(candidate.hub), let authority = hub.action_authority else { return }
        let fields: [String: Any] = ["hub": candidate.hub, "harness": candidate.harness, "session_id": candidate.session_id,
                                     "expected_authority": authority.wireValue]
        enrollmentFeedback = nil
        guard let id = app.submit(.init(.listenSession, fields: fields), fence: { [weak app] in
            app?.hub(candidate.hub).map { ControlFence($0) }
        }) else { return }
        enrollment = .init(id: id, scope: scope, authority: .init(hub), selection: selection, composeOnCommit: compose)
    }

    func dismissEnrollmentFeedback() { enrollmentFeedback = nil }

    func selectActivity(_ id: ActivityRowID?) {
        guard id != selectedActivity else { return }
        resetSelectedActivityBody()
        selectedActivity = id
    }

    private func resetSelectedActivityBody() {
        if let bodyTransfer { app?.retire(bodyTransfer.request) }
        if let copyTransfer { app?.retire(copyTransfer.transfer.request) }
        selectedMessageBody = nil
        readerFailure = nil
        attemptedEagerBody = nil
        bodyTransfer = nil
        copyTransfer = nil
    }

    private func activityRow(matching target: ActivityBodyTarget) -> ActivityItem? {
        guard isOpen, query.mode == .activity, !queryPending, activityValidity == .current else { return nil }
        return activityRows.first { ActivityBodyTarget($0) == target }
    }

    private func currentActivity(_ row: ActivityItem) -> ActivityItem? {
        guard selectedActivity == ActivityRowID(row) else { return nil }
        return activityRow(matching: .init(row))
    }

    private func primaryActivityCommand(for row: ActivityItem) -> (action: ActivityMenuAction, enabled: Bool)? {
        if row.isIncomingHuman { return (.reply, canReply(row)) }
        guard row.sent_by_me == true else { return nil }
        return (.followUp, row.followUpTarget != nil && canStartActivityDraft(row) && app?.hub(row.hub)?.readiness == .connected)
    }

    func activityPrimaryAction(for item: ActivityItem) -> (action: ActivityMenuAction, enabled: Bool)? {
        guard let command = primaryActivityCommand(for: item) else { return nil }
        let enabled = currentActivity(item).flatMap(primaryActivityCommand)?.enabled == true && app?.confirmation?.surface != .inbox
        return (command.action, enabled)
    }

    func followUpExplanation(for row: ActivityItem) -> String? {
        guard row.sent_by_me == true else { return nil }
        if row.followUpTarget != nil {
            switch app?.hub(row.hub)?.readiness {
            case .connected: return nil
            case .connecting: return "The Hub is connecting. Try again once it connects."
            case .oidcSignIn: return "Sign in to this Hub to follow up."
            case .none: return "The Hub is unavailable. Check the connection in Settings."
            case .some(let readiness): return "\(readiness.availabilityLabel). Check the connection in Settings."
            }
        }
        switch row.follow_up_unavailable_reason {
        case "self_send": return "You can’t follow up to yourself."
        case "auth_required": return "Sign in to this Hub to follow up."
        default: return "The recipient is unavailable for follow-up."
        }
    }

    func activityMenu(for item: ActivityItem) -> ActivityMenu? {
        let target = ActivityBodyTarget(item)
        guard let scope = queryScope, app?.confirmation?.surface != .inbox,
              let row = activityRow(matching: target) else { return nil }
        let primary = primaryActivityCommand(for: row)
        let commands = ActivityMenuAction.allCases.compactMap { action -> (ActivityMenuAction, Bool)? in
            switch action {
            case .reply, .followUp: return primary?.action == action ? primary : nil
            case .markRead: return row.isUnreadHuman ? (action, markReadAction(for: row) != nil) : nil
            case .copy: return (action, canCopyActivity(row))
            case .details: return (action, true)
            case .remove: return (action, canRemoveActivity(row))
            }
        }
        return .init(target: .init(scope: scope, authority: authorityByHub[row.hub], row: target,
                                  snapshot: activity?.activity_snapshot.map(OpaqueString.init(wrappedValue:))), commands: commands)
    }

    /// Revalidate the tracked menu before selecting the clicked row or running its command.
    func performActivityMenu(_ target: ActivityMenu.Target, action: ActivityMenuAction,
                             onCompose: () -> Void = {}, showDetails: (ActivityRowID) -> Void) {
        guard let row = activityRow(matching: target.row), let current = activityMenu(for: row), current.target == target,
              current.commands.contains(where: { $0.action == action && $0.enabled }) else { return }
        selectActivity(target.row.row)
        switch action {
        case .reply, .followUp:
            if composeFromActivity(row, action: action) { onCompose() }
        case .markRead: markRead(row)
        case .copy: copyMessage(row)
        case .details: showDetails(target.row.row)
        case .remove: removeMessage(row)
        }
    }

    func resetActivityMutations() {
        pendingActivityMutations.removeAll()
        deferredReplyReads.removeAll()
    }

    var bulkPending: Bool { pendingActivityMutations.values.contains(where: \.bulk) }

    private func submitActivityMutation(_ request: OutboundRequest, origin: DirectoryQueryAttempt.Scope,
                                        removing: ActivityRowID? = nil, marking: ActivityRowID? = nil, bulk: Bool = false,
                                        acknowledgingReply: Bool = false) {
        guard let app else { return }
        // ReceiptTracker settles timeouts and lost writes through the same path.
        guard pendingActivityMutations.count < Self.activityMutationLimit else {
            app.notice("Action not sent", "Wait for pending Activity actions to finish before trying again.")
            return
        }
        let id = UUID().uuidString
        var action = request
        action.fields["request_id"] = id
        pendingActivityMutations[id] = .init(origin: origin, removing: removing, marking: marking, bulk: bulk,
                                             acknowledgingReply: acknowledgingReply)
        if app.submit(action) == nil { pendingActivityMutations.removeValue(forKey: id) }
    }

    func markReadPending(_ row: ActivityItem) -> Bool {
        pendingActivityMutations.values.contains { $0.marking == ActivityRowID(row) }
    }

    func isRemoving(_ row: ActivityItem) -> Bool {
        pendingActivityMutations.values.contains { $0.removing == ActivityRowID(row) }
    }

    private func activityWritePending(for row: ActivityRowID) -> Bool {
        pendingActivityMutations.values.contains { $0.bulk || $0.marking == row || $0.removing == row }
    }

    private func markReadAction(for row: ActivityItem) -> OutboundRequest? {
        activityWritePending(for: .init(row)) ? nil : row.unreadAcknowledgement
    }

    func canMarkRead(_ item: ActivityItem) -> Bool {
        currentActivity(item).flatMap(markReadAction) != nil
    }

    func markRead(_ item: ActivityItem) {
        guard let origin = queryScope, let action = currentActivity(item).flatMap(markReadAction) else { return }
        submitActivityMutation(action, origin: origin, marking: .init(item))
    }

    private func canRemoveActivity(_ row: ActivityItem) -> Bool {
        !activityWritePending(for: .init(row)) && hasActivitySnapshot
    }

    func canRemove(_ row: ActivityItem) -> Bool {
        canRemoveActivity(row) && currentActivity(row) == row
    }

    func removeMessage(_ row: ActivityItem) {
        guard let app, let origin = queryScope, canRemove(row), let snapshot = activity?.activity_snapshot else { return }
        let request = row.historyAction(.clearActivityHistory, snapshot: snapshot)
        let submit = { [weak self] in self?.submitActivityMutation(request, origin: origin, removing: .init(row)) }
        guard row.isUnreadHuman else { submit(); return }
        let authority = authorityByHub[row.hub]
        app.enqueue(.init(surface: .inbox, title: "Remove unread message?",
                          detail: "This hides the message from local history and marks it read across devices on \(singleLineDisplayText(row.hub)).",
                          acceptTitle: "Remove and Mark Read", defaultAction: .cancel, destructive: true,
                          isCurrent: { [weak self] in
            guard let self else { return false }
            return queryScope == origin && canRemove(row) && authorityByHub[row.hub] == authority &&
                activity?.activity_snapshot?.utf8.elementsEqual(snapshot.utf8) == true
        }, complete: { if $0 { submit() } }))
    }

    static func messageCopyKey(_ row: ActivityRowID) -> CopyFeedbackKey {
        .init(endpoint: .activity(row.signal, outbound: row.outbound), action: .message)
    }

    private func canCopyActivity(_ row: ActivityItem) -> Bool {
        !copyingOriginal && (row.message_truncated != true || hasActivitySnapshot)
    }

    func canCopyMessage(_ item: ActivityItem) -> Bool {
        currentActivity(item).map(canCopyActivity) == true
    }

    func copyMessage(_ item: ActivityItem) {
        guard let row = currentActivity(item), canCopyActivity(row) else { return }
        readerFailure = nil
        if row.message_truncated != true {
            copyFeedback?.perform(Self.messageCopyKey(.init(row)), copy: { copyText(row.message) })
            return
        }
        guard let transfer = transfer(.copyActivityMessage, row: row) else { return }
        copyTransfer = (transfer, clipboardRevision())
    }

    func eagerBodyTarget(for item: ActivityItem) -> ActivityBodyTarget? {
        guard hasActivitySnapshot, currentActivity(item)?.message_truncated == true else { return nil }
        return .init(item)
    }

    func loadVisibleMessageBody(_ target: ActivityBodyTarget?) {
        guard let target, attemptedEagerBody != target, bodyTransfer == nil, selectedMessageBody == nil,
              let row = activityRow(matching: target), eagerBodyTarget(for: row) == target else { return }
        attemptedEagerBody = target
        loadMessageBody(row)
    }

    func loadMessageBody(_ item: ActivityItem) {
        guard bodyTransfer == nil, selectedMessageBody == nil, hasActivitySnapshot,
              let row = currentActivity(item), row.message_truncated == true else { return }
        readerFailure = nil
        bodyTransfer = transfer(.readActivityMessage, row: row)
    }

    private func transfer(_ op: OutboundOp, row: ActivityItem) -> Transfer? {
        guard let scope = queryScope, let snapshot = activity?.activity_snapshot else { return nil }
        var action = row.historyAction(op, snapshot: snapshot)
        if let token = row.body_generation {
            action.fields["activity_snapshot"] = nil
            action.fields["expected_body_generation"] = token
        }
        guard let id = app?.submit(action) else { return nil }
        return .init(request: id, scope: scope, target: .init(row))
    }

    private func isCurrent(_ transfer: Transfer) -> Bool {
        activityValidity == .current && transfer.scope == queryScope && transfer.target.row == selectedActivity &&
            activityRows.contains { ActivityBodyTarget($0) == transfer.target }
    }

    func receiveActivityCopy(_ raw: String, request: String?) {
        guard let copyTransfer, request == copyTransfer.transfer.request, isCurrent(copyTransfer.transfer) else { return }
        self.copyTransfer = nil
        guard clipboardRevision() == copyTransfer.clipboardRevision else {
            readerFailure = .init(action: .copy, message: "The clipboard changed while the original was loading. Copy again when ready.")
            return
        }
        copyFeedback?.perform(Self.messageCopyKey(copyTransfer.transfer.target.row), copy: { copyText(raw) })
    }

    func receiveActivityBody(_ body: ActivityMessageBody, receipt: ReceiptEnvelope) {
        guard let bodyTransfer, bodyTransfer.request == receipt.request_id, isCurrent(bodyTransfer),
              body.identity(in: receipt) == bodyTransfer.target.row.signal else { return }
        selectedMessageBody = body.message
    }

    func bulkReview(_ action: OutboundRequest.ActivityBulkAction) -> BulkReview? {
        guard activityValidity == .current, pendingActivityMutations.isEmpty, !queryPending,
              let scope = queryScope, let activity, let proof = activity.activity_bulk else { return nil }
        let acknowledged = proof.mark_read_count ?? 0
        let skipped = proof.skipped_unread_count ?? 0
        let effect: BulkReview.Effect
        let token: String?
        let accounts: [ProtectedActivityBulk.Account]?
        switch action {
        case .markRead:
            guard query.filter != .sent, acknowledged > 0, skipped >= 0 else { return nil }
            effect = .markRead(acknowledged: acknowledged, skipped: skipped)
            token = proof.markReadToken
            accounts = proof.mark_read_accounts
        case .clearHistory:
            // A Clear token proves there are no retained rows. All unread rows
            // in that membership are acknowledged before their history is hidden.
            guard let hidden = activity.activity_total, hidden > 0, skipped == 0,
                  acknowledged >= 0, acknowledged <= hidden, activity.activity_unread_count == acknowledged,
                  query.filter != .sent || acknowledged == 0 else { return nil }
            effect = .clearHistory(hidden: hidden, acknowledged: acknowledged)
            token = proof.clearHistoryToken
            accounts = proof.clear_history_accounts
        }
        guard let token, let accounts, !accounts.isEmpty else { return nil }
        return .init(effect: effect, scope: query, accounts: accounts, token: .init(wrappedValue: token), context: scope)
    }

    func confirmBulk(_ review: BulkReview) {
        guard bulkReview(review.action) == review, let app, app.confirmation?.surface != .inbox else { return }
        let mark = review.action == .markRead
        let accounts = review.accounts.map { "\(singleLineDisplayText($0.user)) (\($0.hub))" }.joined(separator: ", ")
        let scope = review.scope.hub.isEmpty ? "All Hubs" : review.scope.hub
        let search = singleLineDisplayText(review.scope.text.wrappedValue)
        let detail = [review.consequence, "Scope: \(scope), \(review.scope.filter.title).", search.isEmpty ? "" : "Search: \(search)",
                      "Accounts: \(accounts)."].filter { !$0.isEmpty }.joined(separator: "\n")
        app.enqueue(.init(surface: .inbox, title: review.title,
                          detail: detail, acceptTitle: mark ? "Mark All Read" : "Clear History",
                          defaultAction: mark ? .accept : .cancel, destructive: !mark,
                          isCurrent: { [weak self] in self?.bulkReview(review.action) == review }, complete: { [weak self] accept in
            guard accept, let self, let proof = activity?.activity_bulk,
                  let request = OutboundRequest.activityBulk(review.action, proof: proof,
                    fields: ["hub": review.scope.hub, "filter": review.scope.filter.rawValue, "query": review.scope.text.wrappedValue]) else { return }
            submitActivityMutation(request, origin: review.context, bulk: true)
        }))
    }

    @discardableResult
    func openComposer(hub: String, target: String, display: String) -> Bool {
        pinComposer(hub: hub, target: target, display: display, origin: .directory,
                    recipient: visibleRecipient(hub: hub, target: target))
    }

    private func visibleRecipient(hub: String, target: String) -> ComposerAttempts.Pin.Recipient? {
        guard directoryActionsAvailable,
              let peer = peers.first(where: { $0.hub == hub && $0.routeID.utf8.elementsEqual(target.utf8) }) else { return nil }
        return .init(principalID: peer.principal_id, isSelfPrincipal: peer.is_self_principal)
    }

    private func pinComposer(hub: String, target: String, display: String, origin: ComposerAttempts.Pin.Origin,
                             recipient: ComposerAttempts.Pin.Recipient? = nil,
                             replySource source: ReplySource? = nil) -> Bool {
        guard let app, !app.draftEditFenceActive, !target.isEmpty, app.hub(hub)?.readiness == .connected,
              let authority = currentDraftAuthority(hub), let owner = ComposerAttempts.Owner(authority) else { return false }
        if let activeDraft, draft == nil { parkComposer(activeDraft) }
        if activeDraft == nil, let parked = parkedDrafts[owner] {
            restoreComposer(owner)
            guard activeDraft != nil, parked.draft.pin.target.utf8.elementsEqual(target.utf8),
                  parked.draft.pin.origin == origin else { return false }
        }
        if let draft {
            if draft.pin.authority.hub == hub && draft.pin.target.utf8.elementsEqual(target.utf8) && draft.pin.origin == origin { return true }
            guard draft.text.isEmpty, attempts.pending == nil else { return false }
            app.discard(draft.pin.origin.mode == .directory ? .composer : .reply)
        }
        draft = .init(pin: .init(editor: UUID(), authority: authority, target: target, origin: origin, recipient: recipient))
        replySource = source
        composerDisplayTarget = display
        composerStatus = .ready
        return true
    }

    func canReply(_ row: ActivityItem) -> Bool { row.replyTarget != nil && canStartActivityDraft(row) }

    private func canStartActivityDraft(_ row: ActivityItem) -> Bool {
        activityValidity == .current && authorityByHub[row.hub] != nil && !queryPending && !isRemoving(row) &&
            app?.draftEditFenceActive == false
    }

    func reply(to item: ActivityItem) { _ = composeFromActivity(item, action: .reply) }

    @discardableResult
    func composeFromActivity(_ item: ActivityItem, action: ActivityMenuAction) -> Bool {
        guard let row = currentActivity(item), let command = activityPrimaryAction(for: row),
              command.action == action, command.enabled, let scope = queryScope else { return false }
        let opened: Bool
        switch action {
        case .reply:
            guard let target = row.replyTarget else { return false }
            let origin = ComposerAttempts.Pin.Origin.reply(row.activityIdentity, rowGeneration: row.row_generation.map(OpaqueString.init(wrappedValue:)))
            opened = pinComposer(hub: row.hub, target: target, display: row.from_display_address ?? target,
                                 origin: origin, recipient: .init(isSelfPrincipal: row.from_is_self_principal), replySource: (row, scope))
        case .followUp:
            guard let target = row.followUpTarget else { return false }
            let rowID = ActivityRowID(row)
            let discriminator = recipientDiscriminators[rowID]
            let display = discriminator.map { "\(row.readerDestination) · \($0)" } ?? row.readerDestination
            let recipient = app?.workspace.visibleRecipient(hub: row.hub, target: target)
            opened = pinComposer(hub: row.hub, target: target, display: display, origin: .followUp(rowID), recipient: recipient)
        case .markRead, .copy, .details, .remove: return false
        }
        if !opened { app?.notice("Draft in progress", "Finish or cancel the pinned draft before starting another message.") }
        return opened
    }

    private func parkComposer(_ draft: ComposerAttempts.Draft) {
        if let owner = ComposerAttempts.Owner(draft.pin.authority), !draft.text.isEmpty || draft.protectionDeadline != nil {
            parkedDrafts[owner] = .init(draft: draft, display: composerDisplayTarget)
        }
        app?.discard(draft.pin.origin.mode == .directory ? .composer : .reply)
        activeDraft = nil
        replySource = nil
        composerDisplayTarget = nil
        composerStatus = .ready
    }

    private func restoreAvailableComposer(afterClosing closedHub: String? = nil) {
        guard activeDraft == nil else { return }
        let owners = parkedDrafts.keys.filter { currentDraftAuthority($0.hub).flatMap(ComposerAttempts.Owner.init) == $0 }
        if owners.count == 1, let owner = owners.first {
            restoreComposer(owner)
        } else if let closedHub, let owner = owners.first(where: { $0.hub == closedHub }) ??
            owners.min(by: { $0.hub < $1.hub }) {
            // Closing a draft advances to another available one. Passive Hub
            // updates alone don't choose between several different owners.
            restoreComposer(owner)
        }
    }

    private func restoreComposer(_ owner: ComposerAttempts.Owner) {
        guard let app, activeDraft == nil, var parked = parkedDrafts[owner],
              let authority = currentDraftAuthority(owner.hub), ComposerAttempts.Owner(authority) == owner,
              app.edit(parked.draft.pin.origin.mode == .directory ? .composer : .reply, text: parked.draft.text) else { return }
        parked.draft.restore(for: authority)
        parkedDrafts[owner] = nil
        draft = parked.draft
        // An old parent observation is not a current read/ACK pre-image.
        replySource = nil
        composerDisplayTarget = parked.display
        composerStatus = parked.draft.protectionDeadline == nil ? .ready : .checkSendStatus
    }

    func editComposer(_ text: String) {
        guard let app, var draft, app.edit(draft.pin.origin.mode == .directory ? .composer : .reply, text: text) else { return }
        let payloadChanged = !draft.text.trimmedWhitespace.utf8.elementsEqual(text.trimmedWhitespace.utf8)
        attempts.edit(&draft, text: text)
        self.draft = draft
        if payloadChanged, attempts.pending == nil { composerStatus = .ready }
    }

    func closeComposer() {
        guard let app, !app.draftEditFenceActive, let draft else { return }
        app.discard(draft.pin.origin.mode == .directory ? .composer : .reply)
        self.draft = nil
        replySource = nil
        composerDisplayTarget = nil
        restoreAvailableComposer(afterClosing: draft.pin.authority.hub)
    }

    var sendProtectionDeadline: Date? { draft?.protectionDeadline }

    var sendProtectionExpired: Bool {
        guard let app, let deadline = sendProtectionDeadline else { return false }
        return app.now() >= deadline
    }

    /// A notice, not a request to send again. Both Directory and Inbox use it.
    var composerVerificationNotice: String? {
        guard composerStatus == .checkSendStatus || (composerStatus == .ready && sendProtectionDeadline != nil) else { return nil }
        return sendProtectionExpired ? "Send verification expired. Editing and sending may duplicate the message." : "Delivery is unconfirmed."
    }

    var composerVisibilityNotice: ComposerVisibilityNotice? {
        guard let draft, let app, let hub = app.hub(draft.pin.authority.hub), hub.readiness == .connected,
              hub.auth_mode == "oidc", hub.human_scope == SessionVisibility.onlyMe.rawValue,
              draft.pin.authority.sharesDraftAuthority(with: .init(hub)),
              draft.pin.recipient?.isDifferent(from: hub.authenticatedPrincipal) == true else { return nil }
        // Both companion composers publish as the Human Inbox; an inspected
        // agent session is the recipient, never the sender of this request.
        let target = singleLineDisplayText(composerDisplayTarget ?? draft.pin.target)
        let opening = "Your Inbox is Only Me on \(hub.name) — \(target)"
        let message = hub.supports_scoped_reply_grant == true
            ? "\(opening) can reply to this thread for up to 7 days, but teammates can’t find you or start new chats."
            : "\(opening) cannot reply unless you switch visibility to Everyone."
        return .init(editor: draft.pin.editor, inbox: app.settings.sharedInbox(for: hub.name), message: message)
    }

    func setComposerVisibilityEveryone(_ notice: ComposerVisibilityNotice) {
        guard notice == composerVisibilityNotice, notice.canSetEveryone, let inbox = notice.inbox,
              attempts.pending == nil else { return }
        app?.settings.updateInbox(inbox, scope: SessionVisibility.everyone.rawValue)
    }

    func sendComposer() {
        guard let app, !app.draftEditFenceActive, var draft, let hub = app.hub(draft.pin.authority.hub), hub.readiness == .connected else { return }
        let now = app.now()
        let id = UUID().uuidString
        let isNewPublication = draft.protectionDeadline == nil
        do {
            let prepared = try attempts.prepare(&draft, current: .init(hub), supportsLookup: supportsLookup, requestID: id, now: now)
            self.draft = draft
            replyReviews = replyReviews.filter { $0.value.deadline > now }
            if isNewPublication, case .reply(let reply, let generation?) = draft.pin.origin,
               let source = replySource, source.row.activityIdentity == reply {
                let row = activityRows.first(where: { ActivityRowID($0) == ActivityRowID(source.row) }) ?? source.row
                if row.isUnreadHuman, row.row_generation.map(OpaqueString.init(wrappedValue:)) == generation,
                   row.replyTarget?.utf8.elementsEqual(draft.pin.target.utf8) == true {
                    replyReviews[id] = .init(scope: source.scope, row: .init(row), listener: .init(wrappedValue: row.listener_id), generation: generation,
                                             target: .init(wrappedValue: draft.pin.target), authority: draft.pin.authority, deadline: now.addingTimeInterval(ComposerAttempts.protectionWindow))
                }
            }
            composerStatus = .sending
            if app.publishComposer(prepared) { scheduleComposerExpiry() }
            else { composerTransportLost(id) }
        } catch let error as ComposerAttempts.AdmissionError {
            switch error {
            case .pending: break
            case .protectionExpired: composerStatus = .blocked("Send verification expired. Sending a new message may duplicate it.")
            case .lookupUnavailable: composerStatus = .blocked("This daemon cannot verify the send. Your draft is preserved.")
            case .draftUnavailable: composerStatus = .blocked("The Hub or account changed. Your draft is preserved.")
            case .alreadyAccepted: composerStatus = .accepted
            case .emptyMessage, .tooManyAttempts: composerStatus = .blocked("This draft cannot be sent yet.")
            }
        } catch { composerStatus = .blocked("The message could not be encoded. Check its length and try again.") }
    }

    func reconcileComposerAfterSnapshot() {
        guard let app else { return }
        expireComposer()
        defer { scheduleComposerExpiry() }
        let now = app.now()
        guard let lookup = attempts.reconcile(current: reconciliationAuthority, now: now) else { return }
        let deadline = DispatchTime.now() + lookup.protectedUntil.timeIntervalSince(now)
        if !app.publishComposer(lookup.request, before: deadline), let request = lookup.request.requestID {
            composerTransportLost(request)
        }
    }

    private func reconciliationAuthority(_ name: String) -> ControlFence? {
        guard supportsLookup, let app, !app.draftEditFenceActive,
              let hub = app.hub(name), hub.readiness == .connected else { return nil }
        return ControlFence(hub)
    }

    func stopComposerReconciliation() {
        composerTimer?.invalidate()
        composerTimer = nil
        attempts = .init()
        replyReviews.removeAll()
    }

    private func scheduleComposerExpiry() {
        composerTimer?.invalidate()
        composerTimer = nil
        guard let app else { return }
        let now = app.now()
        // Snapshots trigger a lookup immediately when eligible. The daemon
        // suppresses unchanged snapshots, so keep a wakeup only while a send
        // still needs verification and the last snapshot allows the lookup.
        let lookup = attempts.nextReconciliation(current: reconciliationAuthority, now: now)
            .map { max($0, now.addingTimeInterval(2)) }
        guard let deadline = [attempts.nextDeadline, lookup].compactMap({ $0 }).min() else { return }
        let timer = Timer(timeInterval: max(0, deadline.timeIntervalSince(now)), repeats: false) { [weak self] _ in
            MainActor.assumeIsolated { self?.reconcileComposerAfterSnapshot() }
        }
        composerTimer = timer
        RunLoop.main.add(timer, forMode: .common)
        RunLoop.main.add(timer, forMode: .eventTracking)
    }

    func expireComposer() {
        guard let app else { return }
        let now = app.now()
        while let result = attempts.expire(draft: draft, now: now) { settleComposer(result) }
    }

    func composerTransportLost(_ request: String) {
        if let result = attempts.loseTransport(for: request, draft: draft) { settleComposer(result) }
    }

    func receiveComposer(_ receipt: ReceiptEnvelope) {
        var draft = draft
        let wasVisible = draft != nil
        let hub = receipt.request_id.flatMap(attempts.hub(for:))
        let fence = hub.flatMap { app?.hub($0) }.map { ControlFence($0) }
        guard let result = attempts.receive(receipt, current: fence, draft: &draft) else { return }
        if wasVisible { self.draft = draft }
        if receipt.committed == true, result.outcome == .accepted,
           let review = replyReviews.removeValue(forKey: result.firstRequest) {
            // Repeated committed replies to one parent need at most one queued ACK.
            if deferredReplyReads[review.row] != nil || deferredReplyReads.count < Self.activityMutationLimit {
                deferredReplyReads[review.row] = review
                flushReplyReads()
            } else {
                app?.notice("Reply sent", "Automatic Mark Read could not be queued. Mark the message read from Activity.")
            }
        }
        settleComposer(result)
    }

    private func flushReplyReads() {
        guard !bulkPending else { return }
        for (id, review) in deferredReplyReads {
            guard pendingActivityMutations.count < Self.activityMutationLimit else { break }
            guard !activityWritePending(for: id) else { continue }
            deferredReplyReads.removeValue(forKey: id)
            guard let liveHub = app?.hub(id.signal.hub), review.authority.sharesDraftAuthority(with: .init(liveHub)),
                  liveHub.human_listener_id.map({ $0.utf8.elementsEqual(review.listener.wrappedValue.utf8) }) != false else { continue }
            let readback = activityRows.first { ActivityRowID($0) == id }
            guard readback.map({ row in
                row.isUnreadHuman && row.listener_id.utf8.elementsEqual(review.listener.wrappedValue.utf8) &&
                    row.row_generation.map(OpaqueString.init(wrappedValue:)) == review.generation &&
                    row.replyTarget.map(OpaqueString.init(wrappedValue:)) == review.target
            }) != false else { continue }
            // Browsing away cannot retarget the ACK: the daemon checks the generation.
            submitActivityMutation(id.signal.acknowledgement(expectedRowGeneration: review.generation.wrappedValue),
                                   origin: review.scope, marking: id, acknowledgingReply: true)
        }
    }

    private var visiblePublication: ComposerAttempts.Publication? {
        guard isOpen, let publication, publication.mode == query.mode,
              let authority = authorityByHub[publication.authority.hub],
              authority.sharesDraftAuthority(with: publication.authority) else { return nil }
        let hub = publication.authority.hub
        if query.mode == .directory, let resolver {
            return resolver.scope.constraint == .resolved && resolver.scope.hubs.contains(hub) ? publication : nil
        }
        // A missing resolver cannot prove membership in a new Directory search.
        guard query.hub.isEmpty || query.hub == hub else { return nil }
        if query.mode == .directory { return query.text.wrappedValue.isEmpty ? publication : nil }
        return activitySearchIncludes(hub) ? publication : nil
    }

    private func activitySearchIncludes(_ hub: String) -> Bool {
        // Parse the same normalized facets as Activity without changing the
        // raw selector used to correlate replies.
        // Foundation also trims U+200B, which Rust's whitespace excludes.
        let whitespace = CharacterSet.whitespacesAndNewlines.subtracting(CharacterSet(charactersIn: "\u{200B}"))
        let normalized = query.text.wrappedValue.trimmingCharacters(in: whitespace).lowercased()
        let facets = normalized.unicodeScalars.split { $0.properties.isWhitespace }.lazy.compactMap { term in
            term.starts(with: "hub:".unicodeScalars) ? String(term.dropFirst(4)) : nil
        }
        guard let first = facets.first else { return true }
        return first.utf8.allSatisfy { $0 < 128 } && first.lowercased() == hub.lowercased() &&
            facets.allSatisfy { $0.utf8.elementsEqual(first.utf8) }
    }

    var lastSent: ComposerReference? { visiblePublication?.reference }

    func dismissSendAdvisory(_ reference: ComposerReference) {
        if lastSent == reference { publication?.reference.advisory = nil }
    }

    func reviewLastSent() {
        guard let sent = visiblePublication else { return }
        let reference = sent.reference.scopedID
        app?.enqueue(.init(surface: sent.mode == .directory ? .directory : .inbox, title: "Last Sent Message", detail: reference,
                           acceptTitle: "Copy Reference", defaultAction: .accept,
                           isCurrent: { [weak self] in self?.visiblePublication?.requestID == sent.requestID },
                           complete: { [weak self] accepted in
            guard accepted, let self else { return }
            let key = CopyFeedbackKey(endpoint: .signal(.init(wrappedValue: reference)), action: .reference)
            copyFeedback?.perform(key, copy: { self.copyText(reference) })
        }))
    }

    private func settleComposer(_ result: ComposerAttempts.Settlement) {
        scheduleComposerExpiry()
        if result.outcome == .rejected || result.outcome == .authorityChanged { replyReviews[result.firstRequest] = nil }
        if result.outcome == .accepted { app?.settings.observeSentSignal() }
        if let sent = result.publication { publication = sent }
        if let publication, attempts.awaitingAuthority.contains(publication.authority.hub) { self.publication = nil }
        guard result.ownsDraft else {
            if attempts.pending == nil && composerStatus == .sending { composerStatus = .ready }
            return
        }
        switch result.outcome {
        case .accepted:
            composerStatus = .accepted
            closeComposer()
        case .rejected: composerStatus = .retryable(result.receipt?.error ?? "The message was rejected.")
        case .unknown:
            if composerStatus != .checkSendStatus { composerStatus = .checkSendStatus }
        case .authorityChanged: composerStatus = .blocked("The Hub or account changed. Your draft is preserved.")
        }
    }
}
