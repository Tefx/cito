import AppKit
import Darwin

final class Companion: NSObject, NSSearchFieldDelegate, NSTextFieldDelegate, NSWindowDelegate, NSApplicationDelegate, NSMenuItemValidation {
    enum QuitState { case running, awaitingDaemon, terminating }
    var quitState = QuitState.running
    let outputQueue = DispatchQueue(label: "cito.ui.output")
    var globalShortcut = GlobalHotKeyState()
    var banners = DiagnosticBannerStore()

    #if CITO_HEADLESS_ORACLE
    static let isHeadless = ProcessInfo.processInfo.environment["CITO_UI_HEADLESS"] == "1"
    lazy var receiptTimeout: TimeInterval = {
        if headless, let raw = ProcessInfo.processInfo.environment["CITO_UI_RECEIPT_TIMEOUT"],
           let seconds = TimeInterval(raw), seconds.isFinite, seconds > 0 { return seconds }
        return 120
    }()
    #else
    static let isHeadless = false
    let receiptTimeout: TimeInterval = 120
    #endif
    var headless: Bool { Self.isHeadless }

    var receiptTimers: [String: Timer] = [:]
    var hostHubAddress = "tailscale"
    var settingsScrollOffsets: [String: CGFloat] = [:]
    var pendingOnboardingMarker: String?
    var pendingControls: [String: PendingControl] = [:]
    // Local configuration commits emit a Settings settlement and then an
    // adjacent live-state projection for the same request. Only the first owns
    // settlement; only that particular follow-up may still update the views.
    var nextControlProjection: PendingControl?
    var status: NSStatusItem?
    var headlessStatusButton: NSButton?
    var menuState = MenuState()
    let menuPopover = StatusPopover()
    var inspectingSelectedHubAccount = false
    var dismissedAttentionHubs: Set<String> = []
    var menuHostFilter: String?
    var fleet: [FleetEntry] = []
    var discardMountedMenuScroll = false
    var renderedScrollHub: String = ""
    var menuScrollOffsets: [String: NSPoint] = [:]
    var menuScrollAnchors: [String: (rowId: String, deltaY: CGFloat)] = [:]
    static let statusIcons: [StatusIconState: NSImage] = [
        .idle: makeCitoStatusIcon(.idle), .active: makeCitoStatusIcon(.active), .warning: makeCitoStatusIcon(.warning)
    ]
    var lastStatusPresentation: (icon: StatusIconState, unread: Int, tooltip: String)?
    var statusUpdateCount = 0
    var directoryDirty = true
    var settingsDirty = true
    var settingsRebuildCount = 0
    var directoryReloadCount = 0
    #if CITO_HEADLESS_ORACLE
    // Inspection flushes views without opening surfaces or emitting visibility IPC.
    var renderingForInspection = false
    var testAppearance: NSAppearance?
    var testScrollerStyleOverride: NSScroller.Style?
    var testClipboardWritesEnabled = true
    #else
    var renderingForInspection: Bool { false }
    var testAppearance: NSAppearance? { nil }
    var testScrollerStyleOverride: NSScroller.Style? { nil }
    #endif
    var hubs: [Hub] = [] { didSet { discardOutOfScopeBanners() } }
    var listeners: [Listener] = []
    var available: [Candidate] = []
    var discovery: [DiscoveryState] = []
    var harnesses: [HarnessMeta] = []
    var harnessMap: [String: HarnessMeta] { Dictionary(uniqueKeysWithValues: harnesses.map { ($0.id, $0) }) }
    var selectedTargetHub: String = "" { didSet { discardOutOfScopeBanners() } }
    var sessionRenameDraft: MenuRenameDraft?
    var renamingSessionKey: String? { sessionRenameDraft?.key }
    weak var renameField: NSTextField?
    var availableCollapsed = true
    var collapsedGroups = Set<String>()
    var directoryWarnings: [String] = []
    var directoryWarningKinds: [String: String] = [:]
    var previousFrontmostApp: NSRunningApplication?
    var directoryQueryState = DirectoryQueryState() {
        didSet {
            if let request = oldValue.owner?.requestID, request != directoryQueryState.owner?.requestID {
                receiptTimers.removeValue(forKey: request)?.invalidate()
            }
        }
    }
    var directoryActionOwner: DiagnosticOwner?
    var latestDirectoryActionRequestId: String? { directoryActionOwner?.requestID }
    var pendingActivityMutations: [String: PendingActivityMutation] = [:] {
        didSet {
            if let control = directoryFacetControls["activity_list_actions"] { updateActivityBulkMenu(control) }
        }
    }
    let directoryActionOps = ["clear_activity_history", "ack_signals", "copy_activity_message", "read_activity_message",
                              "mark_activity_read", "clear_activity_history_protected"]
    var directoryWarningLabel: NSTextField?
    var pendingMessageCopy: PendingMessageCopy?
    var activityBody: ActivityBody? {
        didSet {
            if case let .pending(_, request) = oldValue, request == latestDirectoryActionRequestId {
                directoryActionOwner = nil
            }
            refreshMessageReader()
        }
    }
    var activityHasAny = false
    private var lastCopyFeedback: TransientFeedbackStore.Key?
    @discardableResult
    func copyText(_ text: String, control: MenuControl? = nil, feedback: String = "✓ Copied",
                  key: TransientFeedbackStore.Key? = nil) -> Bool {
        if let pending = pendingMessageCopy {
            if latestDirectoryActionRequestId == pending.requestId { directoryActionOwner = nil }
            pendingMessageCopy = nil
            receiptTimers.removeValue(forKey: pending.requestId)?.invalidate()
            refreshMessageReader()
        }
        #if CITO_HEADLESS_ORACLE
        if headless && !testClipboardWritesEnabled {
            if let key { self.feedback.expire(key) }
            return false
        }
        #endif
        let previousChange = appPasteboard.changeCount
        appPasteboard.clearContents()
        guard appPasteboard.setString(text, forType: .string),
              appPasteboard.changeCount != previousChange, readPasteboardString().utf8.elementsEqual(text.utf8) else {
            if let key { self.feedback.expire(key) }
            return false
        }
        if let previous = lastCopyFeedback { self.feedback.expire(previous) }
        lastCopyFeedback = key ?? (control == nil ? nil : .init(.control, UUID().uuidString))
        if let key = lastCopyFeedback {
            self.feedback.set(key, until: Date().addingTimeInterval(1.2))
            control?.showFeedback(feedback, key: key)
        }
        return true
    }
    func readPasteboardString() -> String {
        appPasteboard.string(forType: .string) ?? ""
    }
    var networkOnlineCount = 0
    var scopedDirectoryOnlineCount = 0
    var directoryMatchedCount = 0
    var unreadCount = 0
    // Posted after a received frame settles management state. Observers can
    // update management controls without touching the message reader.
    static let managementDidChange = Notification.Name("CitoCompanionManagementDidChange")
    var approvalProjection = ApprovalProjection()
    var pendingApprovals: [ManagementApproval] { approvalProjection.pending }
    var recentApprovals: [ManagementApproval] { approvalProjection.recent }
    var pendingApprovalCount: Int { pendingApprovals.count }
    var hubManagement: [String: HubManagementState] = [:]
    var workspaceNavigation = WorkspaceNavigation()
    var activityProjection = ActivityProjection()
    var activityFilteredItems: [ActivityItem] = []
    var directoryAllPeers: [RemotePeer] = []
    var directoryFilteredPeers: [RemotePeer] = []
    var directoryRows: [DirectoryRow] = []
    let feedback = TransientFeedbackStore.shared
    var settingsDeferredTabs: Set<SettingsTab> = []
    var settingsRebuildDeferred: Bool { !settingsDeferredTabs.isEmpty }
    #if CITO_HEADLESS_ORACLE
    var testStatusAnchor: NSPanel?
    var testWorkspaceSheet: (alert: NSAlert, finish: (NSApplication.ModalResponse) -> Void)?
    #endif
    var directoryRenameSheet: DirectoryRenameSheet? {
        didSet { if oldValue != nil && directoryRenameSheet == nil { resumeUpdateAfterSheet() } }
    }
    var directoryVisible = false
    #if CITO_HEADLESS_ORACLE
    var directoryMode: String { activeDirectoryMode.rawValue }
    var directoryScopeFilter: String { activeDirectoryScope.rawValue }
    var activityFilter: String { activeActivityFilter.rawValue }
    var settingsActiveTab: String { activeSettingsTab.rawValue }
    #endif
    var localCandidates: [DirectoryCandidate] = []
    var localCandidateTotal: Int?
    struct ListenAndCompose {
        let request: String
        let scopeRevision: Int
        let visit: Int
        let authority: Hub
        let target: DirectoryRow.ID
    }
    var listenAndCompose: ListenAndCompose?
    var directoryVisitGeneration: Int {
        get { workspaceNavigation.visit }
        set {
            workspaceNavigation.visit = newValue
            localCandidates.removeAll()
            localCandidateTotal = nil
        }
    }

    func blockedDirectoryRoute(for candidate: DirectoryCandidate) -> HubReadiness? {
        candidate.blockedRoute(hubs.first { $0.name == candidate.hub }?.readiness)
    }

    func canListenToDirectoryCandidate(_ candidate: DirectoryCandidate) -> Bool {
        directoryActionsAvailable && localCandidates.contains(candidate) &&
            candidate.canListen && blockedDirectoryRoute(for: candidate) == nil &&
            hubs.contains { $0.name == candidate.hub && $0.enabled } &&
            !isPending("listen_session", hub: candidate.hub, target: "\(candidate.harness):\(candidate.session_id)")
    }

    func listenToCandidate(_ candidate: DirectoryCandidate, compose: Bool = false) {
        guard canListenToDirectoryCandidate(candidate),
              let authority = hubs.first(where: { $0.name == candidate.hub && $0.enabled }) else { return }
        let target = DirectoryRow.candidate(candidate).id
        guard !compose || (listenAndCompose == nil && selectedDirectoryResult?.id == target) else { return }
        let request = UUID().uuidString
        if compose {
            listenAndCompose = .init(request: request, scopeRevision: workspaceNavigation.scopeRevision,
                                     visit: directoryVisitGeneration, authority: authority, target: target)
        }
        var action: [String: Any] = ["op":"listen_session", "request_id":request, "hub":candidate.hub,
            "harness":candidate.harness, "session_id":candidate.session_id, "cwd":candidate.cwd]
        action["expected_authority"] = authority.action_authority?.wireValue
        if let pid = candidate.endpoint_pid { action["endpoint_pid"] = pid }
        emit(action, from: .directory)
        updateDirectoryActionAvailability()
    }
    var enabledDirectoryHubs: [String] { hubs.filter { $0.enabled != false }.map(\.name) }
    var showDirectoryRowHub: Bool { enabledDirectoryHubs.count > 1 && directoryHub.isEmpty }
    var mountedDirectoryMode: DirectoryMode?
    var restoringDirectorySelection = false
    var directoryPanel: KeyWindow?
    var directorySearchField: NSSearchField?
    var directoryTableView: NSTableView?
    var directoryScrollView: NSScrollView?
    var directorySummaryLabel: NSTextField?
    var directoryShortcutsLabel: NSTextField?
    var directoryProjectionRevision: Int?
    var serverDirectoryHub = ""
    var matchesDirectoryProjection: Bool { directoryProjectionRevision == workspaceNavigation.scopeRevision }
    var directoryActionsAvailable: Bool { directoryVisible && activeDirectoryMode == .directory && matchesDirectoryProjection }
    var activityClearConfirm: Bool { confirmationSheet != nil && confirmationSheet?.parent === directoryPanel }
    var directoryFacetBar: NSView?
    var lastDirectoryFacetSignature: [(id: String, display_name: String)]?
    var directoryFacetControls: [String: MenuControl] = [:]
    var directoryComposerBar: NSView?
    var composerTargetPill: SurfaceView?
    var composerTargetLabel: NSTextField?
    var composerSendButton: MenuControl?
    var composerState = ComposerState.closed {
        didSet {
            guard let reply = composerState.draft?.replyIdentity, reply != oldValue.draft?.replyIdentity,
                  let displayed = selectedActivity, displayed.activityIdentity == reply else { return }
            composerState.draft?.replyRowGeneration = displayed.row_generation
        }
    }
    var composerInputField: NSTextField?
    #if CITO_HEADLESS_ORACLE
    var composerTarget: String { composerState.draft?.target ?? "" }
    #endif
    var composerReplySignalId: String? { composerState.draft?.replySignalId }
    var composerErrorLabel: NSTextField?
    var composerDraftText: String { composerInputField?.currentEditor()?.string ?? composerInputField?.stringValue ?? "" }

    var composerAttempts = ComposerAttempts()
    var supportsComposerReconciliation = false
    var composerNow: () -> Date = Date.init
    var composerExpiryTimer: Timer?
    var settings: SettingsPayload? { didSet { discardOutOfScopeBanners() } }

    var hostNameEditor = HostNameEditor()
    func recordDirectoryReference(scopedID: String) {
        emit(["op": "record_directory_reference", "scoped_id": scopedID, "request_id": UUID().uuidString],
             userInitiated: false, from: .directory)
    }

    var updateState: UpdateState?
    var failedUpdateStage: UpdateState.Progress?
    var deferredUpdatePresentation: DeferredUpdatePresentation?
    // Keep the decision's identity even after the daemon consumes restart_request.
    var approvedRestart: String? {
        willSet {
            if approvedRestart == nil, newValue != nil { syncLiveDraftEditors() }
        }
        didSet {
            guard oldValue != approvedRestart else { return }
            if draftEditFenceActive {
                recordingGlobalHotKey = false
                renameField?.window?.endEditing(for: nil)
                directoryRenameSheet?.alert.window.endEditing(for: nil)
                if composerInputField?.currentEditor() != nil { directoryPanel?.endEditing(for: nil) }
                if settingsFieldControls.values.contains(where: { $0.isEditable && $0.currentEditor() != nil }) {
                    settingsPanel?.endEditing(for: nil)
                }
            }
            composerInputField?.isEditable = !draftEditFenceActive
            renameField?.isEditable = !draftEditFenceActive
            directoryRenameSheet?.input.isEditable = !draftEditFenceActive
            for field in settingsFieldControls.values where field is EntryField || field is SecureEntryField {
                field.isEditable = !draftEditFenceActive
            }
            refreshDirectoryRenameSheet()
            layoutComposer()
            rebuild(preservingEditor: !draftEditFenceActive)
            rebuildSettingsPanel(preservingEditor: false, tabs: [.apps, .hubs, .channels])
        }
    }
    var draftEditFenceActive: Bool { approvedRestart != nil }

    func decideRestart(_ request: String, confirm: Bool) {
        guard updateState?.progress == .staged, updateState?.restart_request == request else { return }
        syncLiveDraftEditors()
        draftRestartRequest = nil
        if confirm { approvedRestart = request }
        emit(["op":"confirm_staged_restart", "request_id":request, "restart_request":request, "confirm":confirm])
        rebuildSettingsPanel(tabs: [])
    }

    var draftRestartRequest: String?

    func checkForUpdates() { emit(["op":"check_for_updates"], from: .settings) }
    func installUpdate(version: String, confirmMajor: Bool, from surface: ActionSurface) {
        emit(["op":"install_update", "version":version, "confirm_major":confirmMajor], from: surface)
    }

    var settingsVisible = false
    var activeSettingsTab: SettingsTab = .apps { didSet {
        if oldValue != activeSettingsTab {
            settingsBannerError = nil
            recordingGlobalHotKey = false
        }
    } }
    var settingsPanel: KeyWindow?
    var hubForm = HubFormState()

    var channelsAuthorityInvalidated = false

    var projectedHostActionOwner: DiagnosticOwner?
    var hostDiagnosticOwnedByBanner: Bool {
        guard settings?.host_hub.action_error == nil, let owner = projectedHostActionOwner else { return false }
        return visibleSettingsBanner?.owner == owner
    }
    var hostPort = HostHubPortState()
    var confirmationSheet: ConfirmationSheet? {
        didSet {
            guard let oldValue, confirmationSheet == nil else { return }
            // Wait for native dismissal and focus restoration before mounting another surface.
            if oldValue.parent === settingsPanel { DispatchQueue.main.async { [weak self] in self?.flushDeferredSettings() } }
            resumeUpdateAfterSheet()
        }
    }
    var settingsChannels = SettingsChannelsState() { didSet { discardOutOfScopeBanners() } }
    var settingsFieldControls: [String: NSTextField] = [:]
    var settingsKeyMonitor: Any?
    var hasCheckedFirstLaunchOnboarding = false
    var hasRenderedState = false
    var rebuildCount = 0

    func findView<T: NSView>(in view: NSView, id: String, as type: T.Type = T.self) -> T? {
        // An unmounted document can be prepared while its tab is inactive.
        // Its root's eventual visibility must not hide children from layout.
        guard !view.isHidden || (view.superview == nil && view.window == nil) else { return nil }
        if !view.isHidden, view.identifier?.rawValue == id, let match = view as? T { return match }
        if let table = view as? NSTableView {
            for row in 0..<min(table.numberOfRows, 100) {
                if let cell = table.view(atColumn: 0, row: row, makeIfNecessary: true),
                   let match = findView(in: cell, id: id, as: type) { return match }
            }
            return nil
        }
        let children = (view as? NSScrollView)?.documentView.map { [$0] } ?? view.subviews
        return children.lazy.compactMap { self.findView(in: $0, id: id, as: type) }.first
    }
    func resolvedDefaultHub(requireEnabled: Bool = false, requireConnected: Bool = false) -> String? {
        if hubs.contains(where: \.hasDefaultMarker) {
            return hubs.first(where: {
                $0.is_default == true &&
                (!requireEnabled || $0.enabled != false) &&
                (!requireConnected || $0.readiness == .connected)
            })?.name
        }
        return settings?.hubs.first(where: {
            $0.is_default &&
            (!requireEnabled || $0.enabled) &&
            (!requireConnected || $0.readiness == .connected)
        }).flatMap { item in
            (!requireConnected || hubs.contains(where: { $0.name == item.name })) ? item.name : nil
        }
    }
    func refreshChannelSettingsIfNeeded(explicitly: Bool = false) {
        let target = effectiveChannelHub
        guard settingsVisible, activeSettingsTab == .channels, !target.isEmpty else { return }
        if settingsChannels.shouldSubscribe(to: target, explicitly: explicitly) {
            emit(["op": "open_settings", "hub": target], userInitiated: explicitly)
        } else if let request = settingsChannels.subscription?.request, receiptTimers[request] == nil {
            // Adopt the panel's in-flight read when Channels first needs it.
            scheduleReceiptExpiry(request: request, operation: "open_settings")
        }
    }

    func endChannelSettingsSubscription() {
        if let request = settingsChannels.subscription?.request { receiptTimers.removeValue(forKey: request)?.invalidate() }
        settingsChannels.subscription = nil
    }

    func settingsHub(_ value: SettingsPayload, hub: String?) -> String {
        value.settings_hub ?? hub ?? effectiveChannelHub
    }

}
