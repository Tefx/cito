import AppKit
import Combine
import Foundation

struct UpdateCandidate: Equatable {
    let version: String
    let homebrew: Bool
    let major: Bool

    init?(_ state: UpdateState?) {
        guard let state, let version = state.latest_version, !version.isEmpty else { return nil }
        switch (state.install_ownership, state.state) {
        case (.homebrewManaged, .homebrewAvailable): homebrew = true
        case (.standaloneManaged, .available), (.standaloneManaged, .confirmationRequired): homebrew = false
        default: return nil
        }
        self.version = version
        major = state.major_jump || state.state == .confirmationRequired
    }

    var versionLabel: String { "v\(version)" }
    var installsFromMenu: Bool { !homebrew && !major }
}

struct AppAlert: Identifiable {
    let id = UUID()
    let title: String
    let detail: String
}

@MainActor
struct ConfirmationRequest: Identifiable {
    enum Surface { case directory, inbox, settings }
    enum DefaultAction { case cancel, accept }
    enum Choice { case cancel, accept, alternative }
    struct Alternative {
        let title: String
        let perform: () -> Void
    }
    let id = UUID()
    let surface: Surface
    let title: String
    let detail: String
    let acceptTitle: String
    let defaultAction: DefaultAction
    var destructive = false
    var destructiveAlternative: Alternative? = nil
    let isCurrent: () -> Bool
    let complete: (Bool) -> Void
}

@MainActor
final class AppStore: ObservableObject {
    enum Editor: Hashable {
        case composer, reply, rename, deviceRename
        case settingsHostName, settingsHostPort
        case settingsHubField(SettingsStore.HubField), settingsChannelField(SettingsStore.ChannelField)
    }

    struct ApprovalCard: Identifiable {
        let approval: ManagementApproval
        let urgent: Bool
        var id: ManagementApproval.ID { approval.id }
        var consequence: String { describeConsequence(approval) }
        var requester: String? { approval.requester_title.map(singleLineDisplayText) }
        // Keep requester-authored notes separate from the reviewed consequence.
        var untrustedNote: String? { approval.reason.map(singleLineDisplayText) }
    }

    struct Draft: Equatable {
        let generation: UUID
        let original: OpaqueString
        let text: OpaqueString
        var dirty: Bool { original != text }
    }

    private struct Restart {
        enum Phase { case offered, submitted(fenced: Bool), handingOver(fenced: Bool) }
        let token: OpaqueString
        let deadline: DispatchTime
        let fixtureDeadline: Date?
        var phase: Phase
    }

    private enum Lifecycle {
        struct Quit {
            enum Phase { case awaitingAcceptance, accepted }
            let id: String
            let admissionDeadline: DispatchTime
            let wasStarted: Bool
            var phase: Phase = .awaitingAcceptance
        }
        case unstarted, running, quitting(Quit), finished
    }
    typealias Writer = @MainActor (OutboundRequest.Prepared, DispatchTime?, (@MainActor @Sendable (String?) -> Void)?) -> Void
    private let transport: Transport
    typealias BrowserOpener = @MainActor (URL, @escaping @MainActor @Sendable (Bool) -> Void) -> Void
    private let write: Writer
    let openBrowser: BrowserOpener
    private let makeRequestID: () -> String
    let now: () -> Date
    private let fixtureClock: (() -> Date)?
    private var lifecycle = Lifecycle.unstarted
    private var canOperate: Bool {
        switch lifecycle { case .unstarted, .running: true; case .quitting, .finished: false }
    }
    private var firstRunPending = true
    private(set) var localPreferences: UserDefaults?
    private static let firstRunKey = "agentAppsFirstRunHandled"
    @Published private var restart: Restart?
    private var expiredRestart: OpaqueString?
    private var restartTimer: Timer?
    private var quitTimer: Timer?
    private var queue: [ConfirmationRequest] = []
    private var completionInProgress = false
    private var fences: [OpaqueString: () -> ControlFence?] = [:]
    private var approvalRequests: [OpaqueString: ManagementApproval] = [:]
    @Published private var approvalFailures: [ManagementApproval.ID: (review: ManagementApproval, message: String)] = [:]
    private lazy var receipts = ReceiptTracker(now: fixtureClock) { [weak self] settlements in
        for settlement in settlements { self?.settle(settlement, frame: nil) }
    }

    let menu = MenuStore()
    let workspace = WorkspaceStore()
    let inbox = WorkspaceStore()
    private weak var queryOwner: WorkspaceStore?
    private var queryRequestID: OpaqueString?
    let settings = SettingsStore()
    let copyFeedback = CopyFeedback()
    @Published private(set) var statusItemPresentation = StatusItemPresentation()
    @Published private(set) var unreadCount: Int?
    @Published private(set) var hubs: [Hub] = []
    @Published private(set) var deviceInventory: [DeviceKey: DeviceInventoryRow] = [:]
    enum UpdateFailure { case check, install, unspecified }
    @Published private(set) var update: UpdateState?
    @Published private(set) var updateFailure: UpdateFailure?
    @Published private(set) var alert: AppAlert?
    @Published private(set) var confirmation: ConfirmationRequest?
    @Published private(set) var drafts: [Editor: Draft] = [:]
    var draftEditFenceActive: Bool {
        switch restart?.phase {
        case .submitted(true), .handingOver(true): true
        default: false
        }
    }
    @Published private(set) var approvals = ApprovalProjection()
    @Published private(set) var approvalClock = Date()
    @Published private(set) var shortcut: GlobalHotKey.Preference?

    var captureEditors: () -> Bool = { true }
    var onReopen: (DispatchTime) -> Void = { _ in }
    var onQuitCancelled: () -> Void = {}
    var onReviewApproval: () -> Void = {}
    var onShowSettings: () -> Void = {}
    var onFirstRunSettings: (() -> Void)?
    var onExit: (_ nativeQuit: Bool) -> Void = { _ in }
    var candidate: UpdateCandidate? { UpdateCandidate(update) }
    var defaultHub: Hub? { hubs.first { $0.enabled && $0.is_default } ?? hubs.first(where: \.enabled) }
    var approvalAttentionCount: Int { approvals.offers.filter { $0.settlement.expiresAt > approvalClock }.count }
    func approvalFailure(_ id: ManagementApproval.ID) -> String? {
        guard let name = id.authority.hub, hub(name)?.action_authority == id.authority else { return nil }
        return approvalFailures[id]?.message
    }
    func approvalFailure(_ approval: ManagementApproval) -> String? {
        guard let failure = approvalFailures[approval.id], failure.review.sameReview(as: approval) else { return nil }
        return failure.message
    }
    var pendingApprovals: [ManagementApproval] { approvals.pending(at: approvalClock) }
    var approvalCards: [ApprovalCard] {
        pendingApprovals.map { .init(approval: $0, urgent: CitoTokens.isUrgent(expiresAt: $0.settlement.expiresAt, now: approvalClock)) }
    }
    var restartIsOffered: Bool {
        guard let restart, case .offered = restart.phase else { return false }
        return !restartExpired(restart)
    }
    var restartHandoverInProgress: Bool {
        if case .handingOver = restart?.phase { return true }
        return false
    }

    init(transport: Transport = Transport(), now: (() -> Date)? = nil,
         makeRequestID: @escaping () -> String = { UUID().uuidString }, writer: Writer? = nil,
         browserOpener: BrowserOpener? = nil) {
        self.transport = transport
        openBrowser = browserOpener ?? Self.openForegroundBrowser
        self.makeRequestID = makeRequestID
        fixtureClock = now
        self.now = now ?? Date.init
        write = writer ?? { transport.write($0, before: $1, onFailure: $2) }
        menu.app = self
        workspace.app = self
        inbox.app = self
        settings.app = self
    }

    private static func openForegroundBrowser(_ url: URL, completion: @escaping @MainActor @Sendable (Bool) -> Void) {
        let workspace = NSWorkspace.shared
        guard workspace.urlForApplication(toOpen: url) != nil else { completion(false); return }
        let configuration = NSWorkspace.OpenConfiguration()
        configuration.activates = true
        workspace.open(url, configuration: configuration) { application, error in
            let opened = application != nil && error == nil
            Task { @MainActor in completion(opened) }
        }
    }

    func loadLocalPreferences(_ preferences: UserDefaults) {
        localPreferences = preferences
        if preferences.bool(forKey: Self.firstRunKey) { firstRunPending = false }
        settings.loadLocalPreferences(preferences)
        menu.loadLocalPreferences(preferences)
    }

    func noteExplicitNavigation() {
        guard firstRunPending else { return }
        firstRunPending = false
        localPreferences?.set(true, forKey: Self.firstRunKey)
    }

    func considerFirstRunSettings() {
        guard firstRunPending, canOperate, let onFirstRunSettings,
              let count = settings.inspectedConfiguredAppCount else { return }
        noteExplicitNavigation()
        if count == 0 { onFirstRunSettings() }
    }

    func start(fd: Int32 = STDIN_FILENO) {
        guard case .unstarted = lifecycle else { return }
        lifecycle = .running
        transport.start(fd: fd, receive: { [weak self] in self?.receive($0, receivedAt: $1) },
                        onControl: { [weak self] in self?.receive($0) }, onEOF: { [weak self] in self?.finish() })
    }

    func quit() {
        guard canOperate else { return }
        let wasStarted: Bool
        if case .running = lifecycle { wasStarted = true } else { wasStarted = false }
        let quit = Lifecycle.Quit(id: UUID().uuidString, admissionDeadline: .now() + .seconds(4), wasStarted: wasStarted)
        lifecycle = .quitting(quit)
        guard let request = try? OutboundRequest(.quit, fields: ["request_id": quit.id,
            "deadline_uptime_ns": quit.admissionDeadline.uptimeNanoseconds]).prepare() else {
            recoverQuit("The quit request could not be sent.")
            return
        }
        armQuitTimeout(quit.admissionDeadline)
        write(request, quit.admissionDeadline) { [weak self] id in
            guard let self, case .quitting(let current) = lifecycle, id == current.id,
                  current.phase == .awaitingAcceptance else { return }
            recoverQuit("Cito could not confirm that the quit request reached the background service.")
        }
    }

    private func armQuitTimeout(_ deadline: DispatchTime) {
        quitTimer?.invalidate()
        let timer = Timer(timeInterval: Self.remaining(until: deadline), repeats: false) { [weak self] fired in
            MainActor.assumeIsolated {
                guard let self, self.quitTimer === fired, case .quitting(let quit) = self.lifecycle else { return }
                if DispatchTime.now() < deadline { self.armQuitTimeout(deadline); return }
                let detail = quit.phase == .accepted
                    ? "The background service accepted Quit but has not disconnected."
                    : "The background service did not confirm Quit. The outcome is unknown."
                self.recoverQuit(detail)
            }
        }
        quitTimer = timer
        RunLoop.main.add(timer, forMode: .common)
        RunLoop.main.add(timer, forMode: .eventTracking)
    }

    private func recoverQuit(_ detail: String) {
        guard case .quitting(let quit) = lifecycle else { return }
        quitTimer?.invalidate()
        quitTimer = nil
        lifecycle = quit.wasStarted ? .running : .unstarted
        onQuitCancelled()
        notice("Cito did not finish quitting", detail + " If Cito stays open, wait for the service to respond before trying again.")
        resumeQueries()
    }

    private func receive(_ control: Transport.LifecycleFrame) {
        switch control {
        case .reopen(let id, let generation, let deadline):
            guard canOperate, DispatchTime.now() < deadline,
                  let ack = try? OutboundRequest(.reopenAck, fields: ["reopen_id": id, "ui_generation": generation]).prepare() else { return }
            transport.write(ack, before: deadline, onWritten: { [weak self] in
                guard let self, canOperate, DispatchTime.now() < deadline else { return }
                onReopen(deadline)
            })
        case .quitAccepted(let id, let deadline):
            guard case .quitting(var quit) = lifecycle, quit.id == id, quit.phase == .awaitingAcceptance,
                  quit.admissionDeadline == deadline, DispatchTime.now() < deadline else { return }
            quit.phase = .accepted
            lifecycle = .quitting(quit)
            // This proves acceptance, not EOF. Allow teardown its own bounded interval.
            armQuitTimeout(.now() + .seconds(4))
        case .quitRejected(let id, let detail):
            guard case .quitting(let quit) = lifecycle, quit.id == id, quit.phase == .awaitingAcceptance else { return }
            recoverQuit(detail ?? "The background service rejected the quit request.")
        }
    }

    private func finish() {
        if case .finished = lifecycle { return }
        let nativeQuit: Bool
        if case .quitting = lifecycle { nativeQuit = true } else { nativeQuit = false }
        lifecycle = .finished
        quitTimer?.invalidate()
        quitTimer = nil
        retireRestart()
        settings.resetHubAuth()
        workspace.resetActivityMutations()
        inbox.resetActivityMutations()
        workspace.stopComposerReconciliation()
        inbox.stopComposerReconciliation()
        onExit(nativeQuit)
    }

    func hub(_ name: String) -> Hub? { hubs.first { $0.name == name && $0.enabled } }
    func isPending(_ request: String) -> Bool { receipts.isPending(request) }

    func notice(_ title: String, _ detail: String) { alert = .init(title: title, detail: detail) }
    func dismissAlert() { alert = nil }

    @discardableResult
    func edit(_ editor: Editor, text: String, original: String = "") -> Bool {
        guard !draftEditFenceActive else { return false }
        let previous = drafts[editor]
        let next = Draft(generation: previous?.generation ?? UUID(), original: previous?.original ?? .init(wrappedValue: original),
                         text: .init(wrappedValue: text))
        if previous != next { drafts[editor] = next }
        return true
    }

    func discard(_ editor: Editor) {
        guard !draftEditFenceActive else { return }
        if drafts[editor] != nil { drafts.removeValue(forKey: editor) }
    }

    func commit(_ editor: Editor, submitted: Draft, committedText: String? = nil) {
        // A receipt reconciles an admitted edit; it does not edit the frozen restart capture.
        guard let current = drafts[editor], current.generation == submitted.generation,
              current.original == submitted.original else { return }
        let committed = committedText.map(OpaqueString.init(wrappedValue:)) ?? submitted.text
        drafts[editor] = current.text == submitted.text || current.text == committed ? nil :
            .init(generation: current.generation, original: committed, text: current.text)
    }

    func enqueue(_ request: ConfirmationRequest) {
        queue.append(request)
        advanceConfirmation()
    }

    private func advanceConfirmation() {
        guard !completionInProgress, confirmation == nil else { return }
        while !queue.isEmpty {
            let next = queue.removeFirst()
            if next.isCurrent() { confirmation = next; return }
        }
    }

    func resolveConfirmation(_ id: UUID, accepted: Bool) {
        resolveConfirmation(id, choice: accepted ? .accept : .cancel)
    }

    func resolveConfirmation(_ id: UUID, choice: ConfirmationRequest.Choice) {
        guard let current = confirmation, current.id == id else { return }
        completionInProgress = true
        confirmation = nil
        if current.isCurrent() {
            switch choice {
            case .cancel: current.complete(false)
            case .accept: current.complete(true)
            case .alternative: current.destructiveAlternative?.perform()
            }
        } else if choice != .cancel {
            notice("Review expired", "The target changed. Review it again before continuing.")
        }
        completionInProgress = false
        advanceConfirmation()
    }

    @discardableResult
    func emit(_ request: OutboundRequest, deadline: DispatchTime? = nil) -> Bool {
        guard canOperate, let prepared = try? request.prepare() else { return false }
        write(prepared, deadline, nil)
        return true
    }

    @discardableResult
    func submit(_ request: OutboundRequest, fence: (() -> ControlFence?)? = nil,
                directory: DirectoryQueryAttempt.Scope? = nil, deadline: DispatchTime? = nil) -> String? {
        guard canOperate else { return nil }
        let current = fence?()
        guard fence == nil || current != nil else { return nil }
        var action = request
        if action.requestID == nil { action.fields["request_id"] = makeRequestID() }
        do {
            let prepared = try receipts.prepare(action, fence: current, directory: directory)
            guard let id = prepared.requestID else { return nil }
            fences[.init(wrappedValue: id)] = fence
            write(prepared, deadline) { [weak self] id in
                guard let self, let id, let settlement = receipts.loseTransport(for: id) else { return }
                settle(settlement, frame: nil)
            }
            return id
        } catch {
            if action.op != .setDeviceHostName { notice("Action not sent", "Review the input and try again.") }
            return nil
        }
    }

    // The daemon has one superseding query slot. A local Activity query must
    // not cancel a Find still owned by the other window.
    func canDispatchQuery(from surface: WorkspaceStore) -> Bool { queryOwner == nil || queryOwner === surface }

    func querySurface(for store: WorkspaceStore) -> DirectoryQueryAttempt.Scope.Surface { store === inbox ? .inbox : .directory }

    func ownQuery(_ request: String, for surface: WorkspaceStore) {
        queryOwner = surface
        queryRequestID = .init(wrappedValue: request)
    }

    private func resumeQueries() {
        guard canOperate, queryOwner == nil else { return }
        inbox.resumeQuery()
        if queryOwner == nil { workspace.resumeQuery() }
    }

    func closeWorkspaceSubscriptionIfIdle() {
        if !workspace.isOpen && !inbox.isOpen { emit(.init(.closeDirectory)) }
        else { resumeQueries() }
    }

    private func releaseQuery(_ request: String) {
        if queryRequestID == OpaqueString(wrappedValue: request) { queryOwner = nil; queryRequestID = nil }
    }

    func retire(_ request: String) {
        releaseQuery(request)
        fences[.init(wrappedValue: request)] = nil
        receipts.loseTransport(for: request)
    }

    func publishComposer(_ prepared: OutboundRequest.Prepared, before deadline: DispatchTime? = nil) -> Bool {
        guard canOperate, !draftEditFenceActive else { return false }
        write(prepared, deadline) { [weak self] id in
            if let id {
                self?.workspace.composerTransportLost(id)
                self?.inbox.composerTransportLost(id)
            }
        }
        return true
    }

    func receive(_ envelope: IncomingFrame.Envelope, receivedAt: DispatchTime = .now()) {
        if case .finished = lifecycle { return }
        let receipt = envelope.receipt
        let frame = envelope.frame
        if receipt.op == "reopen_ui" || receipt.operation == OutboundOp.quit.rawValue { return }
        let passive = receipt.requestIdentity == nil
        let settlement = receipts.receive(envelope, currentFence: receipt.request_id.flatMap { fences[.init(wrappedValue: $0)]?() },
                                          currentDirectory: queryOwner?.queryScope ?? workspace.queryScope)
        let matched = settlement?.receipt != nil
        let accepted = matched && !receipt.failed && (settlement?.outcome == .committed ||
            (settlement?.outcome == .accepted && settlement?.op != .setDeviceHostName))
        let unreadBefore = unreadCount
        switch frame {
        case .state(let state):
            // An identified state receipt is not a passive refresh; don't apply
            // a stale action's readback to the current authority or editor.
            if passive || accepted {
                observeUnread(state.activity.unread_count)
                settings.observeOutboundActivity(state.activity)
                if let snapshot = state.snapshot { apply(snapshot, activity: state.activity) }
                if let payload = state.settings { settings.apply(payload, receipt: receipt) }
                if let hostName = state.host_name { settings.applyHostName(hostName) }
                if let preference = state.global_shortcut ?? state.settings?.global_shortcut, shortcut != preference { shortcut = preference }
                if let update = state.update ?? state.settings?.update { applyUpdate(update, receivedAt: receivedAt) }
                // Exact removal refreshes only its originating visit in settle().
                if settlement?.op != .clearActivityHistory {
                    workspace.applyPassiveActivity(state.activity)
                    inbox.applyPassiveActivity(state.activity)
                }
                if state.snapshot != nil {
                    workspace.reconcileComposerAfterSnapshot()
                    inbox.reconcileComposerAfterSnapshot()
                }
            }
        case .directory(let page):
            if accepted, let id = receipt.request_id {
                queryOwner?.applyDirectory(page, request: id)
                observeUnread(page.activity.unread_count)
                settings.observeOutboundActivity(page.activity)
            }
        case .settings(let frame):
            if accepted || passive {
                if let payload = frame.settings { settings.apply(payload, receipt: receipt) }
                if let preference = frame.global_shortcut ?? frame.settings?.global_shortcut, shortcut != preference { shortcut = preference }
                if let update = frame.update ?? frame.settings?.update { applyUpdate(update, receivedAt: receivedAt) }
            } else if matched, settlement?.op == .setHostHub, let payload = frame.settings {
                settings.applyFailedPortReadback(payload)
            }
        case .hubInvite(let invite):
            if accepted { settings.applyInvite(invite, request: receipt.request_id) }
        case .exportHubInvite(let invite):
            if accepted { settings.applyInviteExport(invite, request: receipt.request_id) }
        case .pairCode(let pair):
            if let id = receipt.request_id, isPending(id) { settings.applyPairCode(pair, receipt: receipt) }
        case .loginBrowser(let login):
            if receipt.source_op == OutboundOp.hubAction.rawValue, let id = receipt.request_id, isPending(id) {
                settings.applyLoginBrowser(login, requestID: id)
            }
        case .channelTestResult(let result):
            if let id = receipt.request_id, isPending(id) { settings.applyTestResult(result, receipt: receipt) }
        case .composerResult:
            workspace.receiveComposer(receipt)
            inbox.receiveComposer(receipt)
        case .activityMessage(let raw):
            if accepted {
                workspace.receiveActivityCopy(raw, request: receipt.request_id)
                inbox.receiveActivityCopy(raw, request: receipt.request_id)
            }
        case .activityMessageBody(let body):
            if accepted {
                workspace.receiveActivityBody(body, receipt: receipt)
                inbox.receiveActivityBody(body, receipt: receipt)
            }
        case .error(let failure):
            if matched, let update = failure.update, let operation = settlement?.op {
                if operation == .checkForUpdates { applyUpdate(update, failedOperation: .check) }
                if operation == .installUpdate { applyUpdate(update, failedOperation: .install) }
            }
            workspace.receiveComposer(receipt)
            inbox.receiveComposer(receipt)
            if passive, let error = receipt.error { notice("Daemon error", error) }
        case nil:
            workspace.receiveComposer(receipt)
            inbox.receiveComposer(receipt)
            if passive, let error = receipt.error { notice("Daemon error", error) }
        case .reopenUI: break
        }
        if let settlement { settle(settlement, frame: frame) }
        considerFirstRunSettings()
        if unreadCount != unreadBefore {
            refreshStatusItem()
        }
    }

    private func settle(_ settlement: ReceiptTracker.Settlement, frame: IncomingFrame?) {
        let id = OpaqueString(wrappedValue: settlement.requestID)
        releaseQuery(settlement.requestID)
        defer { resumeQueries() }
        fences[id] = nil
        if let review = approvalRequests.removeValue(forKey: id) {
            if let status = settlement.receipt?.settlement, status.isTerminalDecision, settlement.outcome == .committed {
                approvals.settle(status, authority: review.id.authority)
            } else {
                approvals.clearSubmit(id: review.id)
                if hub(review.hub)?.action_authority == review.hub_authority {
                    let message = settlement.receipt?.error ?? "The Hub did not confirm the decision."
                    approvalFailures[review.id] = (review, message)
                }
            }
            refreshApprovals()
        }
        if case .error(let failure) = frame {
            workspace.settle(settlement, failure: failure)
            inbox.settle(settlement, failure: failure)
        } else {
            workspace.settle(settlement)
            inbox.settle(settlement)
        }
        let resolvedHubName: String?
        if case .settings(let payload) = frame { resolvedHubName = payload.config?.resolved_name }
        else { resolvedHubName = nil }
        settings.settle(settlement, resolvedHubName: resolvedHubName)
        if settlement.op == .setDeviceHostName, settlement.outcome == .committed,
           let receipt = settlement.receipt, let name = receipt.device_name, let hubName = receipt.target?.hub,
           let stamp = receipt.receipt_authority, let hub = hub(hubName), ControlFence(hub).matches(stamp) {
            let snapshotHasDevices: Bool
            if case .state(let state) = frame { snapshotHasDevices = state.snapshot?.devices != nil }
            else { snapshotHasDevices = false }
            // A receipt can arrive without an inventory snapshot. Update only the
            // device already admitted under this authority; never discover one here.
            let key = DeviceKey(hub: hubName, host: .init(wrappedValue: name.host_id))
            if !snapshotHasDevices, let row = deviceInventory[key], row.name != name {
                deviceInventory[key]?.name = name
                workspace.refreshDeviceTitles()
                inbox.refreshDeviceTitles()
                menu.project()
            }
        }
        menu.settle(settlement)
        if settlement.op == .confirmStagedRestart, restart?.token == id {
            switch settlement.outcome {
            case .committed: observeHandover()
            case .accepted: break // A declined offer is not a definitive end to helper teardown.
            case .failed, .authorityChanged:
                retireRestart()
                notice("Could not restart", settlement.receipt?.error ?? "The restart request is no longer valid.")
            case .unknown:
                notice("Restart outcome unknown", "Cito did not receive a restart confirmation. Wait for the update status to settle before trying again.")
            }
        }
        if settlement.op == .control, settlement.outcome != .committed, let error = settlement.receipt?.error {
            notice("Control action failed", error)
        }
    }

    private func apply(_ snapshot: StateFrame.Snapshot, activity: ActivityPage) {
        let previousHubs = hubs
        if hubs != snapshot.hubs { hubs = snapshot.hubs }
        let nextDevices: [DeviceKey: DeviceInventoryRow]
        if let devices = snapshot.devices {
            let enabled = Set(hubs.lazy.filter(\.enabled).map(\.name))
            nextDevices = Dictionary(devices.lazy.filter { enabled.contains($0.hub) && !$0.name.host_id.isEmpty }
                .map { ($0.key, $0) }, uniquingKeysWith: { _, last in last })
        } else {
            let unchanged = Set(previousHubs.compactMap { before -> String? in
                guard before.enabled, let after = hub(before.name), ControlFence(before) == ControlFence(after) else { return nil }
                return before.name
            })
            nextDevices = deviceInventory.filter { unchanged.contains($0.key.hub) }
        }
        if deviceInventory != nextDevices {
            deviceInventory = nextDevices
            workspace.refreshDeviceTitles()
            inbox.refreshDeviceTitles()
        }
        workspace.applySnapshot(snapshot, activity: activity)
        inbox.applySnapshot(snapshot, activity: activity)
        menu.apply(snapshot, previousHubs: previousHubs)
        settings.applySnapshot(snapshot)
        var nextApprovals = approvals
        nextApprovals.apply(pending: snapshot.pending_approvals, recent: snapshot.recent_approvals,
                            observedAuthorities: snapshot.approvals_observed_authorities, hubs: hubs, now: now())
        if approvals != nextApprovals { approvals = nextApprovals }
        refreshApprovals()
    }

    func refreshApprovals() {
        if !approvals.offers.isEmpty {
            let instant = now()
            let displayChanged = approvals.offers.contains { offer in
                let end = offer.settlement.expiresAt
                let before = max(0, end.timeIntervalSince(approvalClock))
                let after = max(0, end.timeIntervalSince(instant))
                return ceil(before) != ceil(after) ||
                    (before < CitoTokens.approvalUrgencyInterval) != (after < CitoTokens.approvalUrgencyInterval)
            }
            if displayChanged { approvalClock = instant }
        }
        let current = Set(approvals.offers.map(\.id))
        let retained = approvalFailures.filter { current.contains($0.key) || inbox.approvalReview?.approval == $0.key }
        if retained.count != approvalFailures.count { approvalFailures = retained }
        menu.refreshAlerts()
        refreshStatusItem()
    }

    private func observeUnread(_ count: Int?) {
        // A partial projection does not turn an unknown count into a measured zero.
        if let count, unreadCount != count { unreadCount = count }
    }

    private func refreshStatusItem() {
        let next = menu.statusItemPresentation(unreadCount: unreadCount)
        if statusItemPresentation != next { statusItemPresentation = next }
    }

    func reviewApproval(_ approval: ManagementApproval) {
        guard approvals.pending(at: now()).contains(where: { $0.sameReview(as: approval) }) else { return }
        inbox.reviewApproval(approval)
        onReviewApproval()
    }

    func decideApproval(_ approval: ManagementApproval, decision: ApprovalDecision, review: WorkspaceStore.ApprovalReview? = nil) {
        guard !draftEditFenceActive, let current = hub(approval.hub), current.action_authority == approval.hub_authority,
              current.can_manage_trust == true else { return }
        if let review {
            guard review == inbox.approvalReview, review.approval == approval.id else { return }
        } else if decision != .deny, !menu.approvalHeadline(for: approval).canApproveDirectly { return }
        guard approvals.beginSubmit(approval, now: now()) else { return }
        approvalFailures[approval.id] = nil
        let fields: [String: Any] = ["hub": approval.hub, "expected_authority": approval.hub_authority.wireValue,
                                    "approval_id": approval.settlement.approval_id, "decision": decision.rawValue]
        if let request = submit(.init(.approvalDecide, fields: fields), fence: { [weak self] in
            self?.hub(approval.hub).flatMap { $0.action_authority == approval.hub_authority ? ControlFence($0) : nil }
        }) { approvalRequests[.init(wrappedValue: request)] = approval }
        else { approvals.clearSubmit(id: approval.id) }
        refreshApprovals()
    }

    func stopDevice(_ reviewed: DeviceStopSnapshot) {
        let current: () -> DeviceStopSnapshot? = { [weak self] in self?.menu.stopSnapshot(host: reviewed.hostID) }
        guard !draftEditFenceActive, current() == reviewed, let action = reviewed.remoteAction else { return }
        enqueue(.init(surface: .directory, title: "Stop all sessions on this device?",
                      detail: "Turn off Auto Listen and stop \(reviewed.affected.count) reviewed enrollments.",
                      acceptTitle: "Stop All Sessions", defaultAction: .cancel, destructive: true,
                      isCurrent: { [weak self] in self?.draftEditFenceActive == false && current() == reviewed },
                      complete: { [weak self] accepted in
            guard accepted, let self, let hubName = reviewed.authority.hub else { return }
            submit(action, fence: { [weak self] in
                self?.hub(hubName).map { ControlFence($0, target: .init(device: .init(wrappedValue: reviewed.hostID), stop: reviewed)) }
            })
        }))
    }

    func applyUpdate(_ state: UpdateState, receivedAt: DispatchTime = .now(), failedOperation: UpdateFailure? = nil) {
        let failure: UpdateFailure?
        if state.progress == .failed {
            let observed: UpdateFailure = switch update?.progress {
            case .checking: .check
            case .installing, .verifying, .staged: .install
            case .failed where update == state: updateFailure ?? .unspecified
            default: .unspecified
            }
            failure = failedOperation ?? observed
        } else { failure = nil }
        if updateFailure != failure { updateFailure = failure }
        if update != state { update = state }
        switch state.restart_status {
        case .confirmed, .recovering: observeHandover(); return
        case .cancelling: return // Not a definitive teardown result.
        case .cancelled, .completed, .recovered, .failed: retireRestart(); return
        case nil where restartHandoverInProgress: return // An ordinary refresh is not a handover result.
        case .awaitingConfirmation, nil: break
        }
        guard state.progress == .staged, state.install_ownership == .standaloneManaged else { retireRestart(); return }
        // A staged frame without a token cannot replace/clear an admitted offer.
        guard let id = state.restart_request, !id.isEmpty else { return }
        let token = OpaqueString(wrappedValue: id)
        guard token != restart?.token, token != expiredRestart else { return }
        retireRestart()
        let deadline = receivedAt + .seconds(600)
        restart = .init(token: token, deadline: deadline,
                        fixtureDeadline: fixtureClock?().addingTimeInterval(Self.remaining(until: deadline)), phase: .offered)
        guard restartIsOffered else { retireRestart(); return }
        armRestartExpiry(deadline)
        if captureEditors(), !drafts.values.contains(where: \.dirty), !workspace.hasParkedDrafts, !inbox.hasParkedDrafts {
            decideRestart(token, confirm: true)
            return
        }
        enqueue(.init(surface: .settings, title: "Restart Cito to finish updating?",
                      detail: "Unsaved drafts will be lost when Cito restarts.", acceptTitle: "Restart",
                      defaultAction: .cancel, destructive: true,
                      isCurrent: { [weak self] in self?.restart?.token == token && self?.restartIsOffered == true },
                      complete: { [weak self] in self?.decideRestart(token, confirm: $0) }))
    }

    private static func remaining(until deadline: DispatchTime) -> TimeInterval {
        let current = DispatchTime.now().uptimeNanoseconds
        let end = deadline.uptimeNanoseconds
        return end > current ? Double(end - current) / 1e9 : 0
    }

    private func restartExpired(_ offer: Restart) -> Bool {
        if let deadline = offer.fixtureDeadline { return now() >= deadline }
        return DispatchTime.now() >= offer.deadline
    }

    private func armRestartExpiry(_ deadline: DispatchTime) {
        restartTimer?.invalidate()
        let timer = Timer(timeInterval: Self.remaining(until: deadline), repeats: false) { [weak self] fired in
            MainActor.assumeIsolated {
                guard let self, self.restartTimer === fired else { return }
                if DispatchTime.now() < deadline { self.armRestartExpiry(deadline); return }
                self.expireRestart()
            }
        }
        restartTimer = timer
        RunLoop.main.add(timer, forMode: .common)
        RunLoop.main.add(timer, forMode: .eventTracking)
    }

    func expireRestart() {
        guard let restart, restartExpired(restart), !restartHandoverInProgress else { return }
        if draftEditFenceActive {
            notice("Restart outcome unknown", "Restart was not confirmed before the request expired. Review the update status before trying again.")
        }
        retireRestart()
    }

    private func observeHandover() {
        guard let restart, case .submitted(let fenced) = restart.phase else { return }
        self.restart?.phase = .handingOver(fenced: fenced)
        restartTimer?.invalidate()
        restartTimer = nil
    }

    private func retireRestart() {
        guard let restart else { return }
        expiredRestart = restart.token
        retire(restart.token.wrappedValue)
        restartTimer?.invalidate()
        restartTimer = nil
        self.restart = nil
    }

    private func decideRestart(_ token: OpaqueString, confirm: Bool) {
        expireRestart()
        guard canOperate, let current = restart, current.token == token, case .offered = current.phase else { return }
        if confirm && !captureEditors() {
            notice("Finish editing first", "Commit the current text composition before restarting.")
            decideRestart(token, confirm: false)
            return
        }
        let id = token.wrappedValue
        restart?.phase = .submitted(fenced: confirm)
        if submit(.init(.confirmStagedRestart, fields: ["restart_request": id, "request_id": id, "confirm": confirm]),
                  deadline: current.deadline) == nil { retireRestart() }
    }
}
