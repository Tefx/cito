import AppKit
import Darwin

final class Companion: NSObject, NSSearchFieldDelegate, NSTextFieldDelegate, NSWindowDelegate, NSApplicationDelegate, NSMenuItemValidation {
    private enum QuitState { case running, awaitingDaemon, daemonClosedPipe }
    private var quitState = QuitState.running
    private let outputQueue = DispatchQueue(label: "cito.ui.output")
    private func writeFrame(_ line: Data) {
        outputQueue.async {
            do { try FileHandle.standardOutput.write(contentsOf: line) }
            catch { diagnostic("Could not write UI action: \(error.localizedDescription)") }
        }
    }
    let headless = ProcessInfo.processInfo.environment["CITO_UI_HEADLESS"] == "1"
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
    var sessionRenameDraft: (key: String, initialTitle: String, text: String)?
    var renamingSessionKey: String? { sessionRenameDraft?.key }
    weak var renameField: NSTextField?
    var availableCollapsed = true
    var collapsedGroups = Set<String>()
    var directoryWarnings: [String] = []
    var directoryWarningKinds: [String: String] = [:]
    var directorySessionMode: DirectorySessionMode = .standard
    var previousFrontmostApp: NSRunningApplication?
    var directoryQuerySynchronized = false
    var directoryQueryOwner: DiagnosticOwner? {
        didSet {
            if oldValue?.requestID != directoryQueryOwner?.requestID, let request = oldValue?.requestID {
                receiptTimers.removeValue(forKey: request)?.invalidate()
            }
        }
    }
    var directoryQueryAttempt = DirectoryQueryAttempt()
    var directoryCoverage: DirectoryCoverage?
    var directoryQueryNotice: Diagnostic?
    var directoryQueryError: String? { directoryQueryNotice?.message }
    private var directoryScopedNotice: Diagnostic?
    var directoryActionNotice: Diagnostic? {
        get { directoryScopedNotice ?? controlBanner(for: .directory, represents: { _ in false }) }
        set { directoryScopedNotice = newValue }
    }
    var directoryActionOwner: DiagnosticOwner?
    var latestDirectoryActionRequestId: String? { directoryActionOwner?.requestID }
    var pendingBulkActivityRequest: String? { didSet { updateDirectoryFacetStyles() } }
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
    var directoryRenameSheet: DirectoryRenameSheet?
    var directoryVisible = false
    #if CITO_HEADLESS_ORACLE
    var directoryMode: String { activeDirectoryMode.rawValue }
    var directoryScopeFilter: String { activeDirectoryScope.rawValue }
    var activityFilter: String { activeActivityFilter.rawValue }
    var settingsActiveTab: String { activeSettingsTab.rawValue }
    #endif
    private(set) var localCandidates: [DirectoryCandidate] = []
    private(set) var localCandidateTotal: Int?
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
    var composerState = ComposerState.closed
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

    private var globalHotKey: GlobalHotKey?
    #if CITO_HEADLESS_ORACLE
    var testUnavailableGlobalHotKey: GlobalHotKey.Binding?
    #endif
    private let hotKeyDefaultsKey = "CitoDirectoryHotKey"
    private var shortcutRegistration = ShortcutRegistration()
    var globalHotKeyPreference: GlobalHotKey.Preference { shortcutChange?.previous ?? shortcutRegistration.preference ?? .default }
    var activeGlobalHotKeyBinding: GlobalHotKey.Binding? { shortcutRegistration.activeBinding }
    var globalHotKeyRegistrationConflict: String? { shortcutRegistration.conflict }
    var recordingGlobalHotKey = false
    private var recordingError: String?
    var globalHotKeyError: String? { recordingError ?? globalHotKeyRegistrationConflict }
    private struct ShortcutChange {
        let request: String
        let previous: GlobalHotKey.Preference
        let migration: Bool
    }
    private var shortcutChange: ShortcutChange?
    private(set) var updateState: UpdateState?
    // Keep the decision's identity even after the daemon consumes restart_request.
    private var approvedRestart: String? {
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
    var shortcutControlsBlocked: Bool {
        draftEditFenceActive || shortcutChange != nil || isPending("setup_disconnect_all")
    }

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

    private func loadGlobalHotKey() {
        guard !headless else { return }
        globalHotKey = GlobalHotKey { [weak self] in self?.openQuickSelect() }
    }

    private func bindShortcut(_ binding: GlobalHotKey.Binding?) -> Bool {
        #if CITO_HEADLESS_ORACLE
        if headless { return binding.map { $0 != testUnavailableGlobalHotKey } ?? true }
        #else
        if headless { return true }
        #endif
        return globalHotKey?.bind(binding) == true
    }

    private func applyShortcut(_ preference: GlobalHotKey.Preference, explicit: Bool) {
        let first = shortcutRegistration.preference == nil
        let changed = shortcutRegistration.preference != preference || explicit
        shortcutRegistration.apply(preference, force: explicit, bind: bindShortcut)
        refreshMenuDirectoryShortcut()
        if changed { recordingError = nil; rebuildSettingsPanel(preservingEditor: true, tabs: [.apps]) }
        guard first, shortcutRegistration.preference == .default, let data = UserDefaults.standard.data(forKey: hotKeyDefaultsKey),
              let legacy = try? JSONDecoder().decode(GlobalHotKey.Binding.self, from: data),
              let binding = try? GlobalHotKey.Binding(keyCode: legacy.keyCode, modifiers: legacy.modifiers) else { return }
        setShortcut(.custom(binding), migration: true)
    }

    private func setShortcut(_ preference: GlobalHotKey.Preference, migration: Bool = false) {
        guard !shortcutControlsBlocked else { return }
        recordingGlobalHotKey = false; recordingError = nil
        let previous = globalHotKeyPreference
        guard shortcutRegistration.apply(preference, force: true, bind: bindShortcut) else {
            rebuildSettingsPanel(preservingEditor: true, tabs: [.apps])
            return
        }
        let request = UUID().uuidString
        shortcutChange = .init(request: request, previous: previous, migration: migration)
        refreshMenuDirectoryShortcut()
        emit(["op":"set_global_shortcut", "global_shortcut":preference.wireValue,
              "if_default":migration, "request_id":request], from: .settings)
        rebuildSettingsPanel(preservingEditor: true, tabs: [.apps])
    }
    func setGlobalHotKeyDefault() { setShortcut(.default) }
    func clearGlobalHotKey() { setShortcut(.disabled) }
    func setGlobalHotKeyBinding(_ binding: GlobalHotKey.Binding?) { setShortcut(binding.map(GlobalHotKey.Preference.custom) ?? .disabled) }

    func recordGlobalHotKey(_ event: NSEvent, in window: NSWindow?) -> Bool {
        guard recordingGlobalHotKey, !shortcutControlsBlocked, let window, window === settingsPanel, activeSettingsTab == .apps,
              (window.firstResponder as? NSTextInputClient)?.hasMarkedText() != true else { return false }
        if event.isARepeat { return true }
        if event.keyCode == 53 { recordingGlobalHotKey = false; recordingError = nil }
        else {
            do { setGlobalHotKeyBinding(try GlobalHotKey.Binding(event: event)) }
            catch { recordingError = error.rawValue }
        }
        rebuildSettingsPanel(preservingEditor: true, tabs: [.apps])
        return true
    }

    func openQuickSelect() {
        closeStatusPopover()
        if directoryVisible, let panel = directoryPanel {
            presentPanel(panel)
            focusDirectorySearch()
            return
        }
        let app = NSWorkspace.shared.frontmostApplication
        previousFrontmostApp = app?.processIdentifier == ProcessInfo.processInfo.processIdentifier ? nil : app
        openDirectoryPanel(session: .quickSelect)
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

    private(set) var channelsAuthorityInvalidated = false

    private func changedHubAuthorities(from old: [Hub], to new: [Hub], live: Bool = false) -> Set<String> {
        Set(old.compactMap { hub in
            guard let replacement = new.first(where: { $0.name == hub.name }) else { return hub.name }
            if hub.enabled && !replacement.enabled { return hub.name }
            if live && hub.action_authority == nil && replacement.action_authority == nil &&
               hub.authority_epoch == replacement.authority_epoch && (hub.url.isEmpty || replacement.url.isEmpty) {
                // Legacy live summaries don't identify the endpoint. Configured
                // Settings rows still fence edits; readiness alone cannot do so.
                return nil
            }
            return hub.sharesChannelAuthority(with: replacement) ? nil : hub.name
        })
    }

    private func invalidateHubAuthority(_ hub: String, replacement: Hub?) {
        let obsolete = pendingControls.filter { _, pending in
            pending.hub == hub && !permitsSignInTransition(pending, to: replacement)
        }
        for (request, pending) in obsolete {
            pendingControls.removeValue(forKey: request)
            receiptTimers.removeValue(forKey: request)?.invalidate()
            if listenAndCompose?.request == request { listenAndCompose = nil }
            if hubForm.pendingSave?.requestId == request { hubForm.pendingSave = nil }
            if pending.op == "listen_session" { updateDirectoryActionAvailability() }
        }
        controlDiagnostics.removeAll { $0.owner?.control?.hub == hub }
        if let initial = hubForm.initialHub, initial.name == hub, hubForm.pendingSave == nil {
            // Never let AppKit commit an old account's secure field on teardown.
            let token = settingsFieldControls["settings_hub_token"]
            if let editor = token?.currentEditor() as? NSTextView {
                editor.unmarkText()
                editor.string = ""
                editor.undoManager?.removeAllActions()
                settingsPanel?.makeFirstResponder(nil)
            }
            token?.stringValue = ""
            hubForm.token = ""
            if let replacement, !initial.matches(url: replacement.url, endpoint: replacement.endpoint) {
                hubForm.error = .init("Hub URL changed while editing. Cancel and reopen the Hub to review its new address.")
            } else {
                hubForm.error = nil
            }
        }
        if let join = hubForm.join, join.config.review?.rejoin == true,
           join.config.name == hub {
            hubForm.invalidateJoinReview()
            if !hubForm.isInviteDraft { hubForm.parseRequest = "" }
            hubForm.error = .init("Hub account changed. Review the invite again before joining.")
        }
        if let request = composerAttempts.invalidate(hub: hub) {
            receiptTimers.removeValue(forKey: request)?.invalidate()
            updateComposerPendingPresentation()
        }
        invalidateMenuAuthority(hub)
        localCandidates.removeAll { $0.hub == hub }
        if serverDirectoryHub.isEmpty || serverDirectoryHub == hub { localCandidateTotal = nil }
        invalidateDirectoryAuthority(hub)
        fleet.removeAll { $0.hub == hub }
        for target in feedback.deadlines(for: .menuCopy).keys {
            feedback.expire(.init(.menuCopy, target, authority: hub))
        }
        if menuBanner?.owner?.hub == hub || menuBanner?.owner?.scope.hub == hub { menuBanner = nil }
        if case .settings(.channels, _) = settingsBanner?.owner?.scope,
           settingsBanner?.owner?.hub == hub || settingsBanner?.owner?.scope.hub == hub { settingsBanner = nil }
        if settingsChannels.subscribedHub == hub { endChannelSettingsSubscription() }
        if settingsChannels.failedSubscriptionHub == hub { settingsChannels.failedSubscriptionHub = nil }
        for channel in settingsChannels.inventory.removeValue(forKey: hub) ?? [] {
            feedback.expire(channelSaveFeedbackKey(channelEditorKey(hub: hub, channel: channel.id), scope: "hub"))
        }
        if let mounted = mountedChannelsSettings, mounted.hub == hub, let scroll = mounted.enclosingScrollView {
            channelsAuthorityInvalidated = true
            if activeSettingsTab == .channels {
                let editor = settingsPanel?.firstResponder as? NSTextView
                if let editor, let field = editor.delegate as? NSTextField, field.isDescendant(of: mounted) {
                    editor.unmarkText()
                    editor.string = ""
                    editor.undoManager?.removeAllActions()
                }
                settingsPanel?.makeFirstResponder(nil)
            }
            let top = max(0, mounted.frame.height - scroll.contentSize.height)
            scroll.contentView.scroll(to: NSPoint(x: 0, y: top))
            scroll.reflectScrolledClipView(scroll.contentView)
        }
        for key in settingsChannels.editors.keys.filter({ $0.hasPrefix(hub + "|") }) {
            settingsChannels.editors.removeValue(forKey: key)
            feedback.expire(.init(.channelPair, key))
            feedback.expire(channelSaveFeedbackKey(key, scope: "user"))
        }
        settingsChannels.errors.removeValue(forKey: hub)
        settingsChannels.inventoryStatus.removeValue(forKey: hub)
        settingsScrollOffsets.removeValue(forKey: "\(SettingsTab.channels.scrollId):\(hub)")
    }

    var projectedHostActionOwner: DiagnosticOwner?
    var hostDiagnosticOwnedByBanner: Bool {
        guard settings?.host_hub.action_error == nil, let owner = projectedHostActionOwner else { return false }
        return visibleSettingsBanner?.owner == owner
    }
    var hostPort = HostHubPortState()
    var confirmationSheet: ConfirmationSheet? {
        didSet {
            guard let oldValue, confirmationSheet == nil, oldValue.parent === settingsPanel else { return }
            // UIPrimitives restores the invoker synchronously now; replace any
            // deferred tab only after AppKit has finished dismissing the sheet.
            DispatchQueue.main.async { [weak self] in self?.flushDeferredSettings() }
        }
    }
    var settingsChannels = SettingsChannelsState() { didSet { discardOutOfScopeBanners() } }
    var settingsBannerError: String? {
        get { visibleSettingsBanner?.message }
        set { settingsBanner = newValue.map { Diagnostic($0, owner: bannerOwner(surface: .settings)) } }
    }
    var menuBannerError: String? {
        get { visibleMenuBanner?.message }
        set {
            if newValue == nil, let visible = visibleMenuBanner, visible.owner?.control != nil {
                controlDiagnostics.removeAll { $0.owner == visible.owner && $0.advisory == visible.advisory }
            } else {
                if newValue == nil, menuBanner == nil, menuUpdateFailure != nil { updateFailure = nil }
                menuBanner = newValue.map { Diagnostic($0, owner: bannerOwner(surface: .menu)) }
            }
        }
    }
    private var settingsBanner: Diagnostic?
    private var controlDiagnostics: [Diagnostic] = []
    private var menuBanner: Diagnostic?
    private var updateFailure: Diagnostic?
    var updateOperationError: String? { updateFailure?.message }
    var updateInstallFailed: Bool { updateFailure?.owner?.op == "install_update" }

    func dismissSettingsBanner() {
        if let visible = visibleSettingsBanner, visible.owner?.control != nil {
            controlDiagnostics.removeAll { $0.owner == visible.owner && $0.advisory == visible.advisory }
        } else { settingsBanner = nil }
    }

    private func controlBanner(for surface: ActionSurface, represents: (Diagnostic) -> Bool) -> Diagnostic? {
        let scope = bannerScope(surface)
        return controlDiagnostics.last { diagnostic in
            guard let owner = diagnostic.owner, let target = owner.control else { return false }
            let eligible: Bool
            switch (scope, owner.scope) {
            case let (.settings(tab, hub), .settings(origin, _)):
                eligible = tab == (SettingsTab.affected(by: owner.op) ?? origin) && (hub.isEmpty || target.hub == hub)
            case let (.menu(hub), .menu(originHub)):
                eligible = hub == (target.hub.isEmpty ? originHub : target.hub)
            case (.menu, .settings):
                eligible = diagnostic.advisory && !settingsVisible && (target.hub.isEmpty || target.hub == scope.hub)
            case let (.directory(mode, hub, _), .directory(originMode, originHub, _)):
                eligible = mode == originMode && (hub == (target.hub.isEmpty ? originHub : target.hub) ||
                    (hub.isEmpty && originHub.isEmpty))
            default: eligible = false
            }
            return eligible && !represents(diagnostic)
        }
    }

    var visibleSettingsBanner: Diagnostic? {
        controlBanner(for: .settings, represents: settingsProjectionRepresents) ??
            settingsBanner.flatMap { settingsProjectionRepresents($0) ? nil : $0 }
    }
    private var menuUpdateFailure: Diagnostic? {
        guard mountedUpdates == nil, let failure = updateFailure,
              case .menu = failure.owner?.scope else { return nil }
        return failure
    }

    var visibleMenuBanner: Diagnostic? {
        controlBanner(for: .menu, represents: { _ in false }) ?? menuBanner ?? menuUpdateFailure
    }

    private func bannerScope(_ surface: ActionSurface) -> BannerScope {
        switch surface {
        case .menu: return .menu(hub: effectiveTargetHub)
        case .settings: return .settings(activeSettingsTab, hub: activeSettingsTab == .channels ? effectiveChannelHub : "")
        case .directory: return .directory(activeDirectoryMode, hub: directoryHub, visit: directoryVisitGeneration)
        }
    }

    func bannerOwner(surface: ActionSurface, op: String = "", hub: String = "", target: String = "",
                     requestID: String? = nil, inlineTarget: InlineTarget = .banner) -> DiagnosticOwner {
        .init(requestID: requestID, scope: bannerScope(surface), op: op, hub: hub, target: target, inlineTarget: inlineTarget)
    }

    private func discardOutOfScopeBanners() {
        if let owner = settingsBanner?.owner, owner.scope != bannerScope(.settings) { settingsBanner = nil }
        if let owner = menuBanner?.owner, owner.scope != bannerScope(.menu) { menuBanner = nil }
    }

    private var activeBannerSurface: ActionSurface {
        settingsVisible && settingsPanel?.isMiniaturized != true ? .settings : .menu
    }

    private func actionSurface(for operation: String) -> ActionSurface {
        if SettingsTab.affected(by: operation) != nil ||
            ["open_settings", "setup_save_hub", "paste_hub_invite", "set_launch_at_login"].contains(operation) { return .settings }
        return .menu
    }

    private func showStandaloneBanner(_ message: String, surface: ActionSurface, op: String, hub: String?, advisory: Bool = false) {
        let owner = bannerOwner(surface: surface, op: op, hub: hub ?? "")
        if op == "open_settings", case .settings(.channels, let scopedHub) = owner.scope, let hub, hub != scopedHub { return }
        updateActionBanner(message, owner: owner, advisory: advisory)
    }

    func updateActionBanner(_ message: String?, owner: DiagnosticOwner, advisory: Bool = false) {
        let origin = owner.scope.surface
        if owner.control != nil, owner.inlineTarget == .banner {
            recordControlDiagnostic(message, owner: owner, advisory: advisory)
            if origin == .directory { updateDirectoryWarnings() }
            return
        }
        guard owner.scope == bannerScope(origin) else { return }
        // Warnings from a committed action still have an owner. Preserve the
        // status-menu notification when Settings was not presented at settlement.
        let surface: ActionSurface = advisory && origin == .settings && !settingsVisible ? .menu : origin
        if surface != origin, !owner.hub.isEmpty, owner.hub != effectiveTargetHub { return }
        let notice = message.map { Diagnostic($0, owner: owner, advisory: advisory) }
        switch owner.inlineTarget {
        case .hostPort: hostPort.error = notice
        case .hubForm where !advisory: hubForm.error = notice
        case .directoryQuery: directoryQueryNotice = notice; updateDirectoryWarnings()
        case .directoryAction: directoryActionNotice = notice; updateDirectoryWarnings()
        default:
            switch surface {
            case .settings: if notice != nil || settingsBanner?.owner == owner { settingsBanner = notice }
            case .menu: if notice != nil || menuBanner?.owner == owner { menuBanner = notice }
            case .directory:
                if notice != nil || directoryActionNotice?.owner == owner {
                    directoryActionNotice = notice; updateDirectoryWarnings()
                }
            }
        }
    }

    private func recordControlDiagnostic(_ message: String?, owner: DiagnosticOwner, advisory: Bool = false) {
        if let target = owner.control {
            controlDiagnostics.removeAll { $0.owner?.control == target && $0.advisory == advisory }
        }
        if let message { controlDiagnostics.append(.init(message, owner: owner, advisory: advisory)) }
    }

    func clearBannerForRetry(_ owner: DiagnosticOwner) {
        func matches(_ diagnostic: Diagnostic?) -> Bool {
            guard let prior = diagnostic?.owner else { return false }
            return prior.scope == owner.scope && prior.hub == owner.hub && prior.op == owner.op && prior.target == owner.target
        }
        if let target = owner.control {
            controlDiagnostics.removeAll { $0.owner?.control == target }
            if owner.scope.surface == .directory { updateDirectoryWarnings() }
        }
        if matches(settingsBanner) { settingsBanner = nil }
        if matches(menuBanner) { menuBanner = nil }
        if matches(directoryActionNotice) { clearDirectoryActionError() }
    }
    var settingsFieldControls: [String: NSTextField] = [:]
    static let channelResetOps = ["channel_cancel_pair", "channel_unpair", "disconnect_human_channel"]
    static let channelSaveOps = ["channel_save", "save_hub_service"]
    static let channelControlOps = channelResetOps + channelSaveOps + ["channel_pair", "channel_test", "channel_toggle"]
    private static let hubBoundOps: Set<String> = ["unlisten_session", "unlisten_all", "set_auto_listen", "set_listen_mode", "set_human_device", "human_inbox_update", "set_scope"]
    static let hubOrderOps = ["setup_reorder_hub", "setup_set_default_hub"]
    private static let hubSignInActions = ["login", "sign_in", "switch_account"]
    private static let sessionControlOps = ["listen_session", "unlisten_session", "rename_session", "set_scope", "set_listen_mode"]
    static let updateOps = ["check_for_updates", "install_update"]
    private static let trackedOps = channelControlOps + hubOrderOps + updateOps + ["set_host_hub", "set_human_device", "human_inbox_update", "unlisten_all", "setup_apply", "setup_remove_app", "setup_remove_hub", "set_scope", "set_auto_listen", "unlisten_session", "set_listen_mode", "rename_session", "hub_action", "setup_toggle_hub", "set_launch_at_login", "setup_disconnect_all", "listen_session", "setup_save_hub", "paste_hub_invite", "set_global_shortcut"]

    private lazy var receiptTimeout: TimeInterval = {
        if headless, let raw = ProcessInfo.processInfo.environment["CITO_UI_RECEIPT_TIMEOUT"],
           let seconds = TimeInterval(raw), seconds.isFinite, seconds > 0 { return seconds }
        return 120
    }()

    private var receiptTimers: [String: Timer] = [:]

    private func awaitsReceipt(_ request: String) -> Bool {
        if case .pending(let owner, _) = hostNameEditor.settlement, owner.requestID == request { return true }
        if case .pending(_, let pendingRequest) = activityBody, pendingRequest == request { return true }
        return directoryQueryAttempt.isPending(request) || pendingControls[request] != nil || pendingComposer?.requestId == request ||
            latestDirectoryActionRequestId == request || pendingBulkActivityRequest == request || pendingMessageCopy?.requestId == request ||
            hubForm.pendingSave?.requestId == request || hostPort.submission?.requestId == request ||
            hubForm.parseRequest == request || settingsChannels.subscription?.request == request
    }

    private func scheduleReceiptExpiry(request: String, operation: String) {
        receiptTimers.removeValue(forKey: request)?.invalidate()
        let deadline = Date().addingTimeInterval(receiptTimeout)
        let timer = Timer(fire: deadline, interval: 0, repeats: false) { [weak self] _ in
            guard let self else { return }
            self.receiptTimers.removeValue(forKey: request)
            guard self.awaitsReceipt(request) else { return }
            if operation == "send_signal", self.advanceComposer(.timeout(request: request, deadline: deadline)) { return }
            let frame = ReceiptEnvelope(op: "error", request_id: request, source_op: operation,
                error: "No confirmation was received. Refresh before retrying.")
            self.receive(frame) { nil }
        }
        receiptTimers[request] = timer
        RunLoop.main.add(timer, forMode: .common)
        RunLoop.main.add(timer, forMode: .eventTracking)
    }
    var pendingControls: [String: PendingControl] = [:]
    // Local configuration commits emit a Settings settlement and then an
    // adjacent live-state projection for the same request. Only the first owns
    // settlement; only that particular follow-up may still update the views.
    private var nextControlProjection: PendingControl?
    func isPending(_ op: String, hub: String = "", target: String = "") -> Bool {
        pendingControls.values.contains { $0.op == op && $0.hub == hub && $0.target == target }
    }
    func hubSignInPending(_ hub: String) -> Bool {
        pendingControls.values.contains { $0.hub == hub && $0.bannerOwner.control?.object == .signIn }
    }

    private func controlHub(_ name: String) -> Hub? {
        settings?.hubs.first { $0.name == name } ?? hubs.first { $0.name == name }
    }

    private func permitsSignInTransition(_ pending: PendingControl, to replacement: Hub?) -> Bool {
        guard pending.bannerOwner.control?.object == .signIn, let replacement, replacement.enabled,
              let from = pending.bannerOwner.control?.authority else { return false }
        let to = ControlAuthority(replacement)
        guard to.endpoint == from.endpoint || to.endpoint.isEmpty || from.endpoint.isEmpty,
              to.authMode == from.authMode else { return false }
        if to.principal == nil { return from.principal == nil }
        return from.principal == nil || to.principal == from.principal || pending.submitted.action == "switch_account"
    }

    private func controlTarget(_ op: String, hub: String, target: String, submitted: ReceiptTarget) -> ControlTarget {
        let object: ControlTarget.Object
        if let channel = submitted.channel_id { object = .channel(channel) }
        else if op == "hub_action", let action = submitted.action {
            object = Self.hubSignInActions.contains(action) ? .signIn : (action == "reconnect" ? .reconnect : .action(action))
        } else if let harness = submitted.harness, let session = submitted.session_id {
            object = .session(harness: harness, id: Data(session.utf8))
        } else if let listener = submitted.listener_id { object = .listener(listener) }
        else { object = target.isEmpty ? .hub : .action(target) }
        return .init(hub: hub, authority: controlHub(hub).map(ControlAuthority.init), op: op, object: object)
    }
    var hostHubAddress = "tailscale"
    var settingsScrollOffsets: [String: CGFloat] = [:]
    var pendingOnboardingMarker: String?
    var settingsKeyMonitor: Any?
    var hasCheckedFirstLaunchOnboarding = false
    var hasRenderedState = false
    var rebuildCount = 0

    func ensureEditMainMenu() {
        let main = NSApp.mainMenu ?? NSMenu()
        if main.items.isEmpty {
            let appItem = NSMenuItem()
            let appMenu = NSMenu(title: "Cito")
            appMenu.addItem(withTitle: "Settings…", action: #selector(openSettingsShortcut), keyEquivalent: ",").target = self
            appMenu.addItem(withTitle: "Directory & Activity…", action: #selector(openDirectoryShortcut), keyEquivalent: "k").target = self
            appMenu.addItem(.separator())
            appMenu.addItem(withTitle: "Hide Cito", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h").target = NSApp
            let hideOthers = appMenu.addItem(withTitle: "Hide Others", action: #selector(NSApplication.hideOtherApplications(_:)), keyEquivalent: "h")
            hideOthers.target = NSApp
            hideOthers.keyEquivalentModifierMask = [.command, .option]
            appMenu.addItem(withTitle: "Show All", action: #selector(NSApplication.unhideAllApplications(_:)), keyEquivalent: "").target = NSApp
            appMenu.addItem(.separator())
            appMenu.addItem(withTitle: "Quit Cito", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q").target = NSApp
            appItem.submenu = appMenu; main.addItem(appItem)
        }
        if !main.items.contains(where: { $0.submenu?.title == "Edit" }) {
            let item = NSMenuItem(title: "Edit", action: nil, keyEquivalent: "")
            let edit = NSMenu(title: "Edit")
            for (title, action, key) in [("Undo", "undo:", "z"), ("Redo", "redo:", "Z"),
                ("Cut", "cut:", "x"), ("Copy", "copy:", "c"), ("Paste", "paste:", "v"), ("Select All", "selectAll:", "a")] {
                let command = NSMenuItem(title: title, action: NSSelectorFromString(action), keyEquivalent: key)
                command.keyEquivalentModifierMask = title == "Redo" ? [.command, .shift] : [.command]
                edit.addItem(command)
            }
            item.submenu = edit; main.addItem(item)
        }
        if NSApp.windowsMenu == nil {
            let item = NSMenuItem(title: "Window", action: nil, keyEquivalent: "")
            let windows = NSMenu(title: "Window")
            windows.addItem(withTitle: "Close Window", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
            windows.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
            windows.addItem(withTitle: "Zoom", action: #selector(NSWindow.performZoom(_:)), keyEquivalent: "")
            windows.addItem(.separator())
            windows.addItem(withTitle: "Bring All to Front", action: #selector(NSApplication.arrangeInFront(_:)), keyEquivalent: "").target = NSApp
            windows.addItem(.separator())
            windows.addItem(withTitle: "Last Sent Message…", action: #selector(showLastSentMessage(_:)), keyEquivalent: "").target = self
            item.submenu = windows; main.addItem(item)
            NSApp.windowsMenu = windows
        }
        if NSApp.mainMenu == nil { NSApp.mainMenu = main }
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        switch quitState {
        case .daemonClosedPipe: return .terminateNow
        case .awaitingDaemon: return .terminateLater
        case .running:
            quitState = .awaitingDaemon
            closeStatusPopover()
            // Quit follows queued actions; the fallback stays live even behind a blocked pipe.
            writeFrame(Data("{\"op\":\"quit\"}\n".utf8))
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { [weak self] in
                guard self?.quitState == .awaitingDaemon else { return }
                sender.reply(toApplicationShouldTerminate: true)
            }
            return .terminateLater
        }
    }

    private func finishAfterDaemonEOF() {
        let wasWaiting = quitState == .awaitingDaemon
        quitState = .daemonClosedPipe
        if wasWaiting { NSApp.reply(toApplicationShouldTerminate: true) }
        else { NSApp.terminate(nil) }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        let openWindows = [settingsVisible ? settingsPanel : nil, directoryVisible ? directoryPanel : nil].compactMap { $0 }
        let ordered = [sender.keyWindow, sender.mainWindow].compactMap { $0 } + sender.orderedWindows
        if let window = ordered.compactMap({ $0 as? KeyWindow }).first(where: { openWindows.contains($0) }) ?? openWindows.first {
            presentPanel(window)
        } else {
            openSettingsPanel()
        }
        return false
    }

    func restoreAccessoryPolicyIfNoWindows() {
        if !headless && !settingsVisible && !directoryVisible { NSApp.setActivationPolicy(.accessory) }
    }

    func presentPanel(_ window: KeyWindow, focus: (() -> NSView?)? = nil) {
        if !headless && window.isMiniaturized { window.deminiaturize(nil) }
        func orderFront() {
            // Headless panels use the same focus passes without taking over the desktop.
            if !headless {
                NSApp.setActivationPolicy(.regular)
                NSApp.activate(ignoringOtherApps: true)
                window.makeKeyAndOrderFront(nil)
                window.layoutWindowButtons()
            }
            if !(window.firstResponder is NSTextView),
               let view = focus?() ?? (window === self.settingsPanel ? self.hubFormFocusTarget() : nil) {
                window.makeFirstResponder(view)
            }
        }
        orderFront()
        // A popover can restore its previous key window as it closes.
        DispatchQueue.main.async { [weak self] in
            guard let self,
                  (window === self.settingsPanel && self.settingsVisible) ||
                  (window === self.directoryPanel && self.directoryVisible) else { return }
            orderFront()
        }
    }

    func windowDidResize(_ notification: Notification) {
        guard let window = notification.object as? KeyWindow else { return }
        window.layoutWindowButtons()
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        guard sender === settingsPanel || sender === directoryPanel else { return true }
        guard allowPanelKey("command-w", in: sender), sender.makeFirstResponder(nil) else { return false }
        if sender === settingsPanel { closeSettingsPanel() }
        else { closeDirectoryPanel() }
        return false
    }

    func allowPanelKey(_: String, in window: NSWindow?) -> Bool {
        (window?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true
    }

    func handleTextEditShortcut(_ key: String, in window: NSWindow?) -> Bool {
        guard let editor = window?.firstResponder as? NSTextView else { return false }
        let field = editor.delegate as? NSTextField
        guard headless || (menuState.isOpen && field != nil && field === renameField && window === menuPopover.rows.window) else { return false }
        let key = key.lowercased()
        guard !editor.hasMarkedText(), editor.isEditable || (editor.isSelectable && ["command-a", "command-c"].contains(key)) else { return false }
        if draftEditFenceActive && ["command-v", "command-x", "command-z", "shift-command-z"].contains(key) { return true }
        func changeText(_ change: () -> Void) {
            editor.allowsUndo = true
            editor.breakUndoCoalescing()
            let undo = editor.undoManager
            let groupsByEvent = undo?.groupsByEvent ?? true
            // Own only this gesture's group; never close AppKit's event group directly.
            undo?.groupsByEvent = false
            undo?.beginUndoGrouping()
            defer {
                editor.breakUndoCoalescing()
                undo?.endUndoGrouping()
                undo?.groupsByEvent = groupsByEvent
            }
            change()
        }
        switch key {
        case "command-v":
            let text = readPasteboardString()
            changeText { editor.insertText(text, replacementRange: editor.selectedRange()) }
        case "command-a": editor.selectAll(nil); return true
        case "command-c", "command-x":
            guard !(field is NSSecureTextField) else { return true }
            let range = editor.selectedRange()
            guard range.length > 0 else { return true }
            copyText((editor.string as NSString).substring(with: range))
            if key == "command-c" { return true }
            changeText {
                if editor.shouldChangeText(in: range, replacementString: "") {
                    editor.replaceCharacters(in: range, with: "")
                    editor.didChangeText()
                }
            }
        case "command-z": editor.breakUndoCoalescing(); editor.undoManager?.undo()
        case "shift-command-z": editor.breakUndoCoalescing(); editor.undoManager?.redo()
        default: return false
        }
        if let field = field, field.stringValue != editor.string {
            field.validateEditing()
            field.delegate?.controlTextDidChange?(Notification(name: NSControl.textDidChangeNotification, object: field))
        }
        return true
    }

    @objc func displayAccessibilityDidChange(_ notification: Notification) {
        for panel in [directoryPanel, settingsPanel].compactMap({ $0 }) { panel.updateAccessibilityBackdrop() }
    }

    @objc func preferredScrollerStyleDidChange(_ notification: Notification) {
        DispatchQueue.main.async { [weak self] in
            self?.rebuildSettingsPanel(preservingEditor: true, scrollerStyle: self?.testScrollerStyleOverride ?? NSScroller.preferredScrollerStyle)
            self?.rebuild(preservingEditor: true)
        }
    }

    func start() {
        ensureEditMainMenu()
        loadGlobalHotKey()
        if !headless {
            NotificationCenter.default.addObserver(self, selector: #selector(preferredScrollerStyleDidChange(_:)),
                name: NSScroller.preferredScrollerStyleDidChangeNotification, object: nil)
            NSWorkspace.shared.notificationCenter.addObserver(self, selector: #selector(displayAccessibilityDidChange(_:)),
                name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
        }
        signal(SIGPIPE, SIG_IGN)
        menuPopover.delegate = self
        settingsKeyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self else { return event }
            if handleConfirmationKey(event, in: event.window ?? NSApp.keyWindow) { return nil }
            if self.menuPopover.isShown, let window = self.menuPopover.rows.window,
               (event.window ?? NSApp.keyWindow) === window {
                let flags = event.modifierFlags.intersection([.command, .shift, .control, .option])
                if event.isRepeatedKeyDown, [36, 76].contains(event.keyCode),
                   let editor = renameField?.currentEditor() as? NSTextView, editor === window.firstResponder,
                   !editor.hasMarkedText() { return nil }
                if event.keyCode == 48, (flags.isEmpty || flags == [.shift]), !(window.firstResponder is NSTextView) {
                    if flags == [.shift] { window.selectPreviousKeyView(nil) }
                    else { window.selectNextKeyView(nil) }
                    if let view = window.firstResponder as? NSView, view.isDescendant(of: self.menuPopover.rows) {
                        self.menuPopover.reveal(view)
                    }
                    return nil
                }
                let character = event.charactersIgnoringModifiers?.lowercased()
                let key = panelShortcutKey(event, includingNative: true)
                    ?? (flags == [.command] && ["[", "]", "q"].contains(character ?? "") ? character.map { "command-" + $0 } : nil)
                    ?? (flags.isEmpty && event.keyCode == 53 ? "escape" : nil)
                if let key, self.handlePopoverKey(key, in: window) || self.handleTextEditShortcut(key, in: window) { return nil }
                if flags.contains(.command), let character = panelShortcutCharacter(event) ?? character,
                   [",", "k", "[", "]", "1", "2", "q"].contains(character) { return nil }
                return event
            }
            return self.routePanelKeyEvent(event)
        }
        if headless { MenuControl.headlessReduceMotion = true }
        feedback.didExpire = { [weak self] actions in
            var tabs: Set<SettingsTab> = []
            if actions.contains(.appCheck) { tabs.insert(.apps) }
            if actions.contains(.hostPort) { tabs.insert(.hubs) }
            if !actions.isDisjoint(with: [.channelPair, .channelSave]) { tabs.insert(.channels) }
            if !tabs.isEmpty { self?.rebuildSettingsPanel(preservingEditor: true, tabs: tabs) }
        }
        if headless { headlessStatusButton = NSButton(frame: NSRect(x: 0, y: 0, width: 60, height: 24)) }
        else { status = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength) }
        if let button = status?.button ?? headlessStatusButton {
            button.target = self
            button.action = #selector(toggleStatusPopover(_:))
        }
        updateStatusItem()
        startNDJSONReader(
            fd: STDIN_FILENO,
            onLine: { companion, line in companion.receive(line) },
            onEOF: { companion in companion.finishAfterDaemonEOF() }
        )
        #if CITO_HEADLESS_ORACLE
        if headless,
           let rawFd = ProcessInfo.processInfo.environment["CITO_UI_TEST_COMMANDS_FD"],
           let testFd = Int32(rawFd), testFd > 2 {
            startNDJSONReader(
                fd: testFd,
                onLine: { companion, line in
                    _ = companion.handleHeadlessTestCommand(line) || companion.testPanelFocus(line)
                }
            )
        }
        #endif
    }
    private func startNDJSONReader(
        fd: Int32,
        onLine: @escaping (Companion, Data) -> Void,
        onEOF: ((Companion) -> Void)? = nil
    ) {
        DispatchQueue.global().async { [weak self] in
            var buffer = Data()
            var bytes = [UInt8](repeating: 0, count: 8192)
            let delivered = DispatchSemaphore(value: 0)
            var lines: [Data] = []
            // Keep one bounded batch in flight. The pipe provides backpressure,
            // and tracking-mode delivery preserves IPC order without flooding AppKit.
            func deliver() {
                guard !lines.isEmpty else { return }
                let batch = lines
                lines.removeAll(keepingCapacity: true)
                RunLoop.main.perform(inModes: [.common, .eventTracking]) { [weak self] in
                    defer { delivered.signal() }
                    guard let self else { return }
                    for line in batch { onLine(self, line) }
                }
                CFRunLoopWakeUp(CFRunLoopGetMain())
                delivered.wait()
            }
            while true {
                let n = Darwin.read(fd, &bytes, bytes.count)
                if n < 0 && errno == EINTR { continue }
                if n <= 0 {
                    if let onEOF {
                        RunLoop.main.perform(inModes: [.common, .eventTracking]) { [weak self] in
                            guard let self else { return }
                            onEOF(self)
                        }
                        CFRunLoopWakeUp(CFRunLoopGetMain())
                    }
                    return
                }
                var start = 0
                for end in 0..<n where bytes[end] == 10 {
                    buffer.append(contentsOf: bytes[start..<end])
                    lines.append(buffer)
                    buffer = Data()
                    start = end + 1
                    if lines.count == 16 { deliver() }
                }
                buffer.append(contentsOf: bytes[start..<n])
                deliver()
            }
        }
    }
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

    func observeChannelSettings(_ value: SettingsPayload, hub: String, failed: Bool) {
        let initialLegacyFailure = settingsChannels.failedSubscriptionHub == hub
        settingsChannels.failedSubscriptionHub = nil
        guard let subscription = settingsChannels.subscription, subscription.hub == hub else { return }
        if failed || initialLegacyFailure || value.channel_inventory_status == .error {
            // acceptSettings owns the projected failure, including its test request ID.
            settingsChannels.failSubscription(hub: hub)
        } else if value.channel_inventory_status == .current || (value.channel_inventory_status == nil && value.channels != nil) {
            settingsChannels.subscription?.phase = .observing
        } else { return }
        if let request = subscription.request { receiptTimers.removeValue(forKey: request)?.invalidate() }
    }

    private func settleChannelSubscription(_ receipt: ReceiptEnvelope, projection: Frame?) -> Bool {
        guard let subscription = settingsChannels.subscription,
              let request = subscription.request,
              receipt.operation == "open_settings" || (receipt.operation == nil && receipt.request_id == request),
              receipt.request_id == request || (receipt.request_id == nil && receipt.hub == subscription.hub),
              (receipt.target?.hub ?? receipt.hub ?? subscription.hub) == subscription.hub,
              receipt.failed || projection?.settings == nil else { return false }
        receiptTimers.removeValue(forKey: request)?.invalidate()
        settingsChannels.failSubscription(hub: subscription.hub)
        if projection?.settings?.inventoryFailure == nil {
            let message = receipt.error ?? "Could not load external channels. Refresh Settings to retry."
            settingsChannels.errors[subscription.hub] = .init(message: message, testRequestID: nil)
        }
        return true
    }
    func settingsHub(_ value: SettingsPayload, hub: String?) -> String {
        value.settings_hub ?? hub ?? effectiveChannelHub
    }

    private func settingsFrameHub(_ frame: Frame, pending: PendingControl?) -> String? {
        frame.hub ?? pending.map(\.hub) ?? (frame.op == "state" ? frame.settings?.hubs.first(where: { $0.is_default })?.name ?? frame.hubs?.first(where: { $0.is_default == true })?.name ?? frame.hubs?.first?.name : nil)
    }

    private func channelSaveProjection(_ frame: Frame, for pending: PendingControl) -> PendingControl? {
        guard frame.op == "settings" || (frame.op == "state" && frame.hubs != nil && frame.listeners != nil),
              frame.ok != false, let value = frame.settings,
              settingsHub(value, hub: settingsFrameHub(frame, pending: pending)) == pending.hub,
              channelEditorKey(hub: pending.hub, principal: channelPrincipal(for: pending.hub, in: value), channel: pending.target) == pending.channelEditor,
              value.channels?.contains(where: { $0.id == pending.target }) == true else { return nil }
        return pending
    }

    private func channelInventoryChanged(_ value: SettingsPayload, hub: String?) -> Bool {
        let target = settingsHub(value, hub: hub)
        return (value.channel_inventory_status.map { settingsChannels.inventoryStatus[target] != $0 } ?? false) ||
            settingsChannels.errors[target] != value.inventoryFailure ||
            (value.channels.map { settingsChannels.inventory[target] != $0 } ?? false)
    }

    private func takeControlReceipt(_ frame: ReceiptEnvelope, projection: Frame?) -> PendingControl? {
        // A usable pair code supplies instructions; settings carries the final receipt.
        guard frame.op != "pair_code" || frame.authority_changed == true || projection == nil,
              let request = frame.request_id, let pending = pendingControls[request] else { return nil }
        let operation = frame.operation ?? ""
        // Local profile removal cannot return a live receipt authority. Only a
        // committed state for the exact target that proves its absence settles it.
        let removedProfile = pending.op == "setup_remove_hub" && operation == pending.op &&
            frame.op == "state" && frame.ok == true && frame.committed == true &&
            frame.authority_changed != true && frame.receipt_authority == nil && frame.target?.hub == pending.hub &&
            projection?.settings.map { !$0.hubs.contains { $0.name == pending.hub } } == true
        guard removedProfile || controlReceiptMatches(frame, pending) else { return nil }
        let isChannel = Self.channelControlOps.contains(pending.op)
        if pending.op == "hub_action" {
            // A full state receipt's Hub is the default, not the action target.
            // Only the correlated terminal receipt (or its timeout) retires the action.
            guard frame.failed || frame.ok == true || frame.committed == true else { return nil }
        }
        if isChannel {
            let impliedOp = frame.op == "pair_code" ? "channel_pair" : frame.op == "channel_test_result" ? "channel_test" : ""
            let observedOp = operation.isEmpty ? impliedOp : operation
            guard frame.target?.hub != nil || frame.hub == nil || frame.hub == pending.hub,
                  frame.channel_id == nil || frame.channel_id == pending.target,
                  frame.channel == nil || frame.channel == pending.target,
                  observedOp == pending.op || (observedOp.isEmpty && (frame.op == "settings" || frame.failed)) else { return nil }
        } else {
            guard frame.op != "channel_test_result", frame.op != "pair_code",
                  operation == pending.op || (operation.isEmpty && frame.failed) ||
                  (frame.op == "settings" && operation.isEmpty && request == hostPort.submission?.requestId) else { return nil }
        }
        return pendingControls.removeValue(forKey: request)
    }

    private func controlReceiptMatches(_ frame: ReceiptEnvelope, _ pending: PendingControl) -> Bool {
        if let operation = frame.operation, operation != pending.op { return false }
        var submitted = pending.submitted
        // Hub saves can resolve a new canonical profile name at commit.
        if pending.op == "setup_save_hub" { submitted.hub = nil }
        if frame.target?.agrees(with: submitted) == false { return false }
        guard let target = pending.bannerOwner.control else { return true }
        let authority = frame.authority_changed == true ? frame.origin_authority : frame.receipt_authority
        if pending.op == "set_human_device", !frame.failed, frame.target?.attach != submitted.attach { return false }
        if let expected = pending.expectedAuthority, let authority {
            return authority.hub == (expected.hub ?? target.hub) && authority.endpoint == expected.endpoint &&
                authority.epoch == expected.epoch && authority.auth_mode == expected.auth_mode &&
                authority.principal_id == expected.principal_id && (expected.instance == nil || authority.instance == expected.instance)
        }
        guard let authority else {
            return pending.expectedAuthority?.instance == nil || (frame.failed && frame.authority_changed != true)
        }
        guard authority.hub == nil || target.hub.isEmpty || authority.hub == target.hub else { return false }
        guard let captured = target.authority else { return true }
        if let endpoint = authority.endpoint, !captured.endpoint.isEmpty, endpoint != captured.endpoint,
           captured.endpointIsResolved { return false }
        let signInCommit = target.object == .signIn && frame.committed == true && !frame.failed
        if signInCommit { return true }
        return authority.principal_id == captured.principal &&
            (authority.epoch == nil || captured.epoch == nil || authority.epoch == captured.epoch) &&
            (authority.instance == nil || captured.wire?.instance == nil || authority.instance == captured.wire?.instance)
    }

    private func applyControlReceipt(_ frame: ReceiptEnvelope, pending: PendingControl, hasSaveProjection: Bool) {
        guard let request = frame.request_id else { return }
        guard let key = pending.channelEditor else { return }
        let hub = pending.hub
        if pending.op == "channel_pair", var pairing = settingsChannels.editors[key]?.pairing,
           pairing.origin == .requested(request) {
            pairing.origin = .inventory
            settingsChannels.editors[key]?.pairing = pairing.instruction.isEmpty ? nil : pairing
        }
        if (frame.ok == false || frame.op == "error"), let save = pending.channelSave,
           let mounted = mountedChannelsSettings, mounted.hub == hub {
            mounted.refreshSaveControl(channel: pending.target, scope: save.scope)
        }
        guard frame.authority_changed != true, !frame.failed, frame.ok == true || frame.committed == true else { return }
        let fields = settingsChannels.inventory[hub]?.first { $0.id == pending.target }?.fields ?? []
        if let reset = pending.channelReset, var ui = settingsChannels.editors[key] {
            let sent = reset.submitted
            let samePair = sent.pairing?.origin.id.map { ui.pairing?.origin.id == $0 } ?? (ui.pairing == sent.pairing)
            let unchanged = ui == sent
            if samePair {
                if let id = ui.pairing?.origin.id { pendingControls.removeValue(forKey: id) }
                ui.pairing = nil
                feedback.expire(.init(.channelPair, key))
            }
            for field in fields where (reset.hub && field.scope == "hub") || (reset.user && field.scope == "user") {
                let draftKey = channelDraftKey(scope: field.scope, key: field.key)
                if ui.drafts[draftKey] == sent.drafts[draftKey] { ui.drafts.removeValue(forKey: draftKey) }
            }
            if reset.hub, ui.deliveryMode == sent.deliveryMode { ui.deliveryMode = nil }
            if unchanged {
                if reset.hub { ui.resetGateway() }
                if reset.user {
                    ui.resetPersonal()
                    feedback.expire(channelSaveFeedbackKey(key, scope: "user"))
                }
            }
            settingsChannels.editors[key] = ui
        }
        if let save = pending.channelSave, !hasSaveProjection {
            // Settings never echo submitted secrets. Keep non-secret drafts
            // until a fresh projection reconciles their values.
            for field in fields where field.type == "secret" && field.scope == save.scope {
                let draftKey = channelDraftKey(scope: field.scope, key: field.key)
                if let sent = save.values[field.key], settingsChannels.editors[key]?.drafts[draftKey] == sent {
                    settingsChannels.editors[key]?.drafts.removeValue(forKey: draftKey)
                }
            }
        }
    }

    // A projection may be missing, stale, or malformed. Only the correlated
    // receipt owns settlement; projected settings still reconcile saved fields.
    @discardableResult
    private func settleReceipt(_ receipt: ReceiptEnvelope, pending: PendingControl?, frame: Frame? = nil,
                               projectionUnavailable: Bool = false) -> Bool {
        let operation = receipt.operation ?? pending?.op ?? receipt.op
        let failed = receipt.failed
        let succeeded = !failed && (receipt.ok == true || receipt.committed == true)
        let warning = receipt.advisoryText
        let hostActionError = operation == "set_host_hub" && failed ? frame?.settings?.host_hub.action_error : nil
        let message = (receipt.error ?? hostActionError ?? warning ?? (projectionUnavailable ? "The reply could not be displayed. Refresh before retrying." : nil))
            .flatMap { $0.isEmpty ? nil : $0 }
        let request = receipt.request_id
        if settleHostName(receipt) { return true }
        if let request {
            if failed, ["query_directory", "open_directory", "directory", "error"].contains(operation),
               settleDirectoryQueryFailure(message, request: request) { return true }
            if let copy = pendingMessageCopy, copy.requestId == request,
               receipt.operation == nil || operation == "copy_activity_message",
               failed || receipt.op == "activity_message" || projectionUnavailable {
                guard directoryVisible, matchesActivityProjection, !activityClearConfirm,
                      appPasteboard.changeCount == copy.changeCount, let item = selectedActivity,
                      item.activityIdentity == copy.identity else {
                    pendingMessageCopy = nil
                    if request == latestDirectoryActionRequestId { directoryActionOwner = nil }
                    refreshMessageReader()
                    return true
                }
                guard let text = frame?.message, receipt.op == "activity_message", !failed, receipt.error == nil else {
                    showMessageCopyError(message ?? "Message retrieval failed.")
                    return true
                }
                pendingMessageCopy = nil
                if request == latestDirectoryActionRequestId { settleDirectoryAction(nil) }
                copyReaderText(text, for: item)
                return true
            }
            if case let .pending(identity, bodyRequest) = activityBody, request == bodyRequest,
               receipt.operation == nil || operation == "read_activity_message",
               failed || receipt.op == "activity_message_body" || projectionUnavailable {
                guard directoryVisible, matchesActivityProjection, selectedActivity?.activityIdentity == identity else {
                    activityBody = nil
                    return true
                }
                if !failed, receipt.error == nil, let frame, frame.op == "activity_message_body",
                   let hub = frame.hub, let signal = frame.signal_id,
                   identity == ActivityIdentity(hub: hub, signalID: signal), let text = frame.message {
                    activityBody = .expanded(identity: identity, fullBody: text)
                } else {
                    activityBody = nil
                    workspaceView?.reader.setTransferNotice(message ?? "Message retrieval failed.", for: identity)
                    refreshMessageReader()
                }
                return true
            }
            // A receipt can carry an authority change before either live or Settings
            // presentation has reconciled it. Never power side effects with that old authority.
            if receipt.op == "composer_result" || operation == "send_signal" || (failed && receipt.operation == nil) {
                let composerAuthorities = [(frame?.hubs, true), (frame?.settings?.hubs, false)].reduce(hubs) { current, source in
                    guard let projection = source.0 else { return current }
                    let changed = changedHubAuthorities(from: current, to: projection, live: source.1)
                    return current.filter { !changed.contains($0.name) }
                }
                let activeRequest = pendingComposer?.requestId
                if advanceComposer(.receipt(receipt, hubs: composerAuthorities)) {
                    // A verified older receipt can settle the currently pending lookup.
                    if let activeRequest, activeRequest != request {
                        receiptTimers.removeValue(forKey: activeRequest)?.invalidate()
                    }
                    return true
                }
            }
            if request == pendingBulkActivityRequest,
               (operation == ActivityBulkIntent.markRead.operation || operation == ActivityBulkIntent.clearHistory.operation || receipt.operation == nil),
               failed || succeeded || ["state", "directory"].contains(receipt.op) {
                pendingBulkActivityRequest = nil
                if request == latestDirectoryActionRequestId { settleDirectoryAction(message, advisory: !failed) }
                else if directoryVisible && activeDirectoryMode == .activity { queryDirectory() }
                return true
            }
            if let owner = directoryActionOwner, request == owner.requestID,
               (operation == owner.op || receipt.operation == nil),
               failed || succeeded || ["state", "directory"].contains(receipt.op) {
                settleDirectoryAction(message, advisory: !failed)
                return true
            }
            if request == hubForm.parseRequest, operation == "paste_hub_invite" || receipt.operation == nil,
               failed || frame == nil {
                hubForm.parseRequest = ""
                if hubForm.isInviteDraft || hubForm.clipboardSource != nil || hubForm.join != nil {
                    hubForm.error = .init(message ?? "Hub invite could not be parsed.")
                }
                return true
            }
            if let save = hubForm.pendingSave, request == save.requestId,
               operation == "setup_save_hub" || receipt.operation == nil {
                if failed {
                    let name = hubForm.name.trimmedWhitespace
                    let sameTarget = hubForm.effectiveURL.utf8.elementsEqual(save.profile.url.utf8) &&
                        (name.isEmpty ? !save.nameExplicit : normalizeHubName(name) == save.profile.name)
                    if !save.nameExplicit, let proposed = frame?.config?.resolved_name, receipt.committed == false {
                        hubForm.pendingSave = nil
                        if sameTarget && hubForm.generation == save.generation {
                            hubForm.proposedName = proposed
                            hubForm.error = .init(message ?? "Review the updated Hub name.", owner: pending?.bannerOwner, advisory: true)
                        }
                    } else if sameTarget {
                        hubForm.failSave(message ?? "Hub save failed.", owner: pending?.bannerOwner)
                    } else {
                        hubForm.pendingSave = nil
                        if let owner = pending?.bannerOwner { recordControlDiagnostic(message ?? "Hub save failed.", owner: owner) }
                    }
                    return true
                }
                if frame == nil || frame?.settings == nil {
                    if succeeded, receipt.authority_changed != true { finishHubSave(save, savedName: receipt.target?.hub ?? receipt.hub) }
                    else { hubForm.pendingSave = nil }
                }
            } else if let pending, pending.op == "setup_save_hub", failed {
                recordControlDiagnostic(message ?? "Hub save failed.", owner: pending.bannerOwner)
                return true
            }
            if request == hostPort.submission?.requestId, operation == "set_host_hub" || receipt.operation == nil,
               failed || frame?.settings == nil {
                hostPort.submission = nil
                hostPort.error = (message ?? (failed ? "Port update failed." : nil)).map {
                    .init($0, owner: pending?.bannerOwner, advisory: !failed)
                }
                return true
            }
        }
        if let pending {
            if pending.bannerOwner.control?.object == .signIn, succeeded, receipt.authority_changed != true {
                // The committed sign-in advisory belongs to the resulting account.
                // Present it after the accompanying authority projection is applied.
                return true
            }
            if Self.updateOps.contains(pending.op), failed || succeeded || projectionUnavailable {
                updateFailure = (failed ? message : nil).map { .init($0, owner: pending.bannerOwner) }
                if !failed, let warning { updateActionBanner(warning, owner: pending.bannerOwner, advisory: true) }
            } else if pending.bannerOwner.inlineTarget != .hostPort,
                      pending.op != "channel_test" || projectionUnavailable || (!failed && frame?.settings == nil && receipt.op != "channel_test_result") {
                if let message, failed || succeeded || projectionUnavailable {
                    updateActionBanner(message, owner: pending.bannerOwner, advisory: !failed)
                } else if succeeded { updateActionBanner(nil, owner: pending.bannerOwner) }
            }
            return true
        }
        if failed {
            // Only the still-expanded row can own a body retrieval failure.
            if operation == "read_activity_message" { return false }
            if request == nil {
                if operation == "setup_save_hub", hubForm.isOpen, hubForm.pendingSave == nil {
                    hubForm.failSave(message ?? "Hub save failed.")
                    return true
                }
                if ["query_directory", "open_directory", "directory"].contains(operation) {
                    return settleDirectoryQueryFailure(message, request: nil)
                }
                if directoryActionOps.contains(operation), activeDirectoryMode == .activity, let message {
                    directoryActionNotice = .init(message)
                    updateDirectoryWarnings()
                    return true
                }
            }
            let correlated = Self.trackedOps.contains(operation) || directoryActionOps.contains(operation) ||
                ["open_settings", "query_directory", "open_directory", "directory", "send_signal", "set_host_name", "record_directory_reference"].contains(operation)
            if let message, (request == nil || !correlated && receipt.operation != nil),
               !["channel_test", "set_host_name", "record_directory_reference"].contains(operation) {
                let surface: ActionSurface = operation == "paste_hub_invite" ? .settings : activeBannerSurface
                showStandaloneBanner(message, surface: surface, op: receipt.operation ?? "", hub: receipt.hub)
                return true
            }
        }
        return false
    }

    #if CITO_HEADLESS_ORACLE
    private func testPanelFocus(_ data: Data) -> Bool {
        guard headless, let command = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              command["op"] as? String == "test_present_panel_focus" else { return false }
        guard settingsVisible, let panel = settingsPanel,
              let target = settingsFieldControls["settings_hub_url"],
              let alternate = settingsFieldControls["settings_hub_name"] else {
            diagnostic("present-panel-focus missing settings form")
            return true
        }
        panel.recalculateKeyViewLoop()
        panel.makeFirstResponder(nil)
        _ = applicationShouldHandleReopen(NSApp, hasVisibleWindows: false)
        let initialFocus = target.currentEditor() != nil && panel.firstResponder === target.currentEditor()

        // Change the responder in the same turn, before the deferred presentation pass.
        let preserveEditor = command["preserve_editor"] as? Bool == true
        panel.makeFirstResponder(preserveEditor ? alternate : nil)
        let editor = alternate.currentEditor() as? NSTextView
        let selection = NSRange(location: 0, length: 1)
        editor?.setSelectedRange(selection)
        let prepared = preserveEditor ? editor != nil && panel.firstResponder === editor : panel.firstResponder === panel
        DispatchQueue.main.async {
            let deferredFocus = preserveEditor
                ? editor != nil && panel.firstResponder === editor && alternate.currentEditor() === editor && editor?.selectedRange() == selection
                : target.currentEditor() != nil && panel.firstResponder === target.currentEditor()
            diagnostic("present-panel-focus \(preserveEditor) \(initialFocus) \(prepared) \(deferredFocus)")
        }
        return true
    }

    #endif

    func receive(_ data: Data) {
        #if CITO_HEADLESS_ORACLE
        if handleHeadlessTestCommand(data) || testPanelFocus(data) { return }
        #endif
        do { try Frame.read(data, receive: receive) }
        catch { diagnostic("invalid frame envelope") }
    }

    private func receive(_ envelope: ReceiptEnvelope, decodeProjection: () -> Frame?) {
        let previousSettings = settingsPanel == nil ? nil : settingsPresentation()
        let previousMenuBanner = visibleMenuBanner
        let expectedProjection = nextControlProjection
        nextControlProjection = nil
        let pendingReceipt = envelope.request_id.flatMap { pendingControls[$0] }
        let projection = decodeProjection()
        let matched = takeControlReceipt(envelope, projection: projection)
        if let request = envelope.request_id {
            if let pendingReceipt, matched == nil,
               envelope.op != "pair_code" || !controlReceiptMatches(envelope, pendingReceipt) { return }
            if pendingReceipt == nil, let operation = envelope.operation, Self.trackedOps.contains(operation),
               !(operation == "paste_hub_invite" && request == hubForm.parseRequest) {
                guard let expectedProjection, request == expectedProjection.bannerOwner.requestID,
                      envelope.op == "state", envelope.committed == true, !envelope.failed,
                      envelope.authority_changed != true, controlReceiptMatches(envelope, expectedProjection),
                      !pendingControls.values.contains(where: { $0.bannerOwner.control == expectedProjection.bannerOwner.control }) else { return }
            }
            if request == directoryQueryOwner?.requestID, directoryQueryAttempt.isPending(request),
               envelope.op == "directory" || Self.directoryQueryOps.contains(envelope.operation ?? "") ||
                   (envelope.operation == nil && envelope.failed) {
                let incomplete = !envelope.failed && (projection?.peers == nil || projection?.op != "directory")
                if incomplete || envelope.failed {
                    let retry = directoryQueryAttempt.fail(request, retryable: incomplete || projection == nil)
                    receiptTimers.removeValue(forKey: request)?.invalidate()
                    _ = settleDirectoryQueryFailure(envelope.error ?? "The reply could not be displayed. Retry to refresh the results.", request: request)
                    if retry {
                        DispatchQueue.main.async { [weak self] in
                            guard let self, directoryVisible, directoryQueryOwner?.requestID == request else { return }
                            queryDirectory()
                        }
                    }
                    return
                }
            }
        }
        if let matched, matched.appCheck, matched.op == "setup_apply", envelope.ok == true,
           envelope.authority_changed != true, envelope.warning == nil,
           projection?.settings?.apps.contains(where: { $0.id == matched.target && $0.hasCleanInspection }) == true {
            feedback.set(.init(.appCheck, matched.target), until: Date().addingTimeInterval(1.5))
        }
        let projectedSave = matched.flatMap { pending in
            projection.flatMap { pending.channelSave == nil ? nil : channelSaveProjection($0, for: pending) }
        }
        let committed = envelope.committed == true && envelope.authority_changed != true
        if envelope.op == "settings", committed, !envelope.failed, let matched,
           ["set_host_hub", "setup_save_hub"].contains(matched.op) {
            nextControlProjection = matched
        }
        let purged = matched?.purgesData == true && committed
        if let matched {
            if envelope.authority_changed == true, envelope.target?.hub == matched.hub, !matched.hub.isEmpty {
                invalidateHubAuthority(matched.hub, replacement: nil)
            } else {
                applyControlReceipt(envelope, pending: matched, hasSaveProjection: projectedSave != nil)
            }
            if purged {
                shortcutChange = nil
                UserDefaults.standard.removeObject(forKey: hotKeyDefaultsKey)
                shortcutRegistration.purge(bind: bindShortcut)
                refreshMenuDirectoryShortcut()
                recordingError = nil; recordingGlobalHotKey = false
            }
            if matched.op == "set_global_shortcut", let change = shortcutChange, envelope.request_id == change.request {
                shortcutChange = nil
                if committed {
                    if change.migration { UserDefaults.standard.removeObject(forKey: hotKeyDefaultsKey) }
                } else {
                    shortcutRegistration.apply(change.previous, force: true, bind: bindShortcut)
                }
                refreshMenuDirectoryShortcut()
                rebuildSettingsPanel(preservingEditor: true, tabs: [.apps])
            }
        }
        let updateReceipt = matched.map { Self.updateOps.contains($0.op) } ?? false
        let nextUpdate = projection?.update ?? projection?.settings?.update
        let previousUpdate = updateState
        if let nextUpdate {
            if nextUpdate != previousUpdate, nextUpdate.error == nil, nextUpdate.progress == .idle { updateFailure = nil }
            updateState = nextUpdate
        }
        if purged || nextUpdate?.progress == .failed || nextUpdate?.progress == .idle ||
            (approvedRestart != nil && (matched?.op == "confirm_staged_restart" || envelope.operation == "confirm_staged_restart") &&
             envelope.request_id == approvedRestart && envelope.failed) {
            approvedRestart = nil
            draftRestartRequest = nil
        } else if let nextUpdate, nextUpdate.restart_request != previousUpdate?.restart_request {
            if let request = nextUpdate.restart_request, request != approvedRestart { approvedRestart = nil }
            draftRestartRequest = nil
            if let request = nextUpdate.restart_request {
                if hasUnsavedDrafts { draftRestartRequest = request; showUpdates(openSettings: true) }
                else { decideRestart(request, confirm: true) }
            }
        }
        let updateChanged = updateState != previousUpdate
        if !purged, shortcutChange == nil,
           let preference = projection?.global_shortcut ?? projection?.settings?.global_shortcut, envelope.authority_changed != true {
            applyShortcut(preference, explicit: matched?.op == "set_global_shortcut" && committed)
        }
        let failedSubscription = settleChannelSubscription(envelope, projection: projection)
        // A retired subscription receipt is not a passive Settings projection.
        if envelope.operation == "open_settings", envelope.request_id != nil,
           !failedSubscription, envelope.request_id != settingsChannels.subscription?.request { return }
        var revealHubError = false
        var revealPairingChannel: String?
        let portAdvisory = matched.flatMap { pending -> Diagnostic? in
            guard pending.bannerOwner.inlineTarget == .hostPort,
                  !envelope.failed, envelope.committed == true || envelope.ok == true,
                  let warning = envelope.advisoryText else { return nil }
            return .init(warning, owner: pending.bannerOwner, advisory: true)
        }
        defer {
            // Reconcile authority projections before an asynchronous Listen can open an editor.
            if matched?.op == "listen_session", let attempt = listenAndCompose, envelope.request_id == attempt.request {
                listenAndCompose = nil
                if committed, !envelope.failed, directoryVisible, activeDirectoryMode == .directory,
                   attempt.scopeRevision == workspaceNavigation.scopeRevision, attempt.visit == directoryVisitGeneration,
                   selectedDirectoryResult?.id == attempt.target,
                   attempt.authority.sharesChannelAuthority(with: hubs.first { $0.name == attempt.authority.name && $0.enabled }),
                   envelope.hub == attempt.authority.name,
                   let target = envelope.scoped_id, !target.isEmpty,
                   let address = envelope.display_address, !address.isEmpty {
                    openComposer(target: target, hub: attempt.authority.name, displayTarget: address)
                }
            }
            if matched?.op == "listen_session" { updateDirectoryActionAvailability() }
            if let portAdvisory, let owner = portAdvisory.owner {
                updateActionBanner(portAdvisory.message, owner: owner, advisory: true)
            }
            if let matched, matched.bannerOwner.control?.object == .signIn,
               committed, !envelope.failed, let warning = envelope.advisoryText {
                var owner = matched.bannerOwner
                owner.control = controlTarget(owner.op, hub: owner.hub, target: owner.target, submitted: matched.submitted)
                updateActionBanner(warning, owner: owner, advisory: true)
                if visibleMenuBanner != previousMenuBanner { rebuild(preservingEditor: true) }
            }
            if let request = envelope.request_id, receiptTimers[request] != nil, !awaitsReceipt(request) {
                receiptTimers.removeValue(forKey: request)?.invalidate()
            }
            revalidateConfirmationSheet(for: settingsPanel)
            revalidateConfirmationSheet(for: directoryPanel)
            if !failedSubscription && envelope.authority_changed != true { refreshChannelSettingsIfNeeded() }
            if directoryVisible, directoryQueryOwner == nil {
                refreshDirectoryViews()
                queryDirectory()
            } else if directoryVisible, activeDirectoryMode == .directory, let matched, matched.op == "hub_action",
                      Self.hubSignInActions.contains(matched.bannerOwner.target) {
                updateDirectoryEmptyState()
            }
            defer { channelsAuthorityInvalidated = false }
            if let previousSettings {
                let current = settingsPresentation()
                var tabs = current.changedTabs(from: previousSettings)
                if channelsAuthorityInvalidated { tabs.insert(.channels) }
                if !tabs.isEmpty || current.banner != previousSettings.banner || current.launchAtLogin != previousSettings.launchAtLogin ||
                    updateChanged || updateReceipt {
                    let closedForm = previousSettings.hubForm.isOpen && !current.hubForm.isOpen && activeSettingsTab == .hubs
                    // Legacy form errors without a submission still reveal the full layout.
                    let editor = settingsPanel?.firstResponder as? NSTextView
                    let field = editor?.delegate as? NSTextField
                    let revealLegacyHubError = revealHubError && previousSettings.hubForm.pendingSave == nil &&
                        activeSettingsTab == .hubs && field?.identifier?.rawValue.hasPrefix("settings_hub_") == true &&
                        editor?.hasMarkedText() != true
                    if previousSettings.hostPort.pending && !current.hostPort.pending && (current.host?.error != nil || current.hostPort.error != nil) {
                        refreshMountedHostPortFeedback()
                    }
                    rebuildSettingsPanel(preservingEditor: !closedForm && !revealLegacyHubError,
                        revealAddHub: revealHubError, revealChannel: revealPairingChannel, revealPairing: revealPairingChannel != nil,
                        syncFields: false, tabs: tabs)
                    // A compact form can show the submit row while the default is above the viewport.
                    if activeSettingsTab == .hubs, hubForm.name.trimmedWhitespace.isEmpty,
                       let name = hubForm.proposedName, name != previousSettings.hubForm.proposedName,
                       let root = settingsRoot, let notice: NSTextField = findView(in: root, id: "hub_default_name") {
                        notice.scrollToVisible(notice.bounds)
                    }
                }
            }
        }
        guard let frame = projection else {
            if !failedSubscription, settleReceipt(envelope, pending: matched, projectionUnavailable: true) {
                rebuild(preservingEditor: true)
                refreshDirectoryViews()
            }
            return
        }
        if frame.op == "reopen_ui" {
            _ = applicationShouldHandleReopen(NSApp, hasVisibleWindows: false)
            if let id = frame.reopen_id {
                emit(["op": "reopen_ack", "reopen_id": id], userInitiated: false)
            }
            return
        }
        if frame.op == "hub_invite" {
            guard !hubForm.parseRequest.isEmpty, frame.request_id == hubForm.parseRequest,
                  frame.source_op == nil || frame.source_op == "paste_hub_invite" else { return }
            hubForm.parseRequest = ""
            guard let cfg = frame.config, !frame.failed else {
                hubForm.error = .init(frame.error ?? "Hub invite could not be parsed.")
                return
            }
            let source = hubForm.clipboardSource ?? (hubForm.isInviteDraft ? hubForm.effectiveURL : nil)
            let replacingDraft = source != nil || (cfg.review != nil && hubForm.join != nil)
            if replacingDraft {
                if let source {
                    hubForm.mode = .join(.init(source: source, config: cfg))
                    hubForm.trustSelection = .inheritOrDefault
                    hubForm.token = ""
                    if cfg.review != nil { settingsRoot?.joinReview = .implicit }
                    hubForm.error = nil
                } else if var join = hubForm.join {
                    join.changes = join.edits(in: hubForm)
                    join.config = cfg
                    hubForm.mode = .join(join)
                    hubForm.error = .init("Review the updated Hub before joining.")
                }
                hubForm.url=cfg.url ?? ""; hubForm.urlEdited = true; hubForm.name=cfg.name ?? ""
                hubForm.authMode = (cfg.authMode ?? cfg.auth_mode).flatMap(HubFormAuthMode.init(rawValue:)) ?? (hubForm.isEditing ? .none : .auto)
                hubForm.user=cfg.user ?? ""
                hubForm.issuer=cfg.issuer ?? cfg.oidcIssuer ?? ""
                hubForm.clientId=cfg.clientId ?? cfg.client_id ?? cfg.oidcClientId ?? ""
                hubForm.redirectPort=(cfg.redirect_port ?? cfg.redirectPort ?? cfg.oidcRedirectPort)?.text ?? ""
                if hubForm.hasOIDCDraft { hubForm.oidcManualExpanded = true }
            }
            hubForm.proposedName = cfg.resolved_name
            settingsFieldControls["settings_hub_name"]?.setEntryPlaceholder(hubNamePlaceholder)
            let endpoint = cfg.endpoint.flatMap { $0.isEmpty ? nil : $0 }
            hubForm.resolvedDraft = cfg.endpoint.map { _ in .init(url: hubForm.effectiveURL, endpoint: endpoint) }
            let urlEditing = settingsFieldControls["settings_hub_url"]?.currentEditor() != nil
            hubForm.resolveToken(endpoint: endpoint, commit: !urlEditing && endpoint != nil)
            hubForm.resolveTrust(endpoint: endpoint, commit: !urlEditing)
            if replacingDraft { rebuildSettingsPanel(revealAddHub: true, syncFields: false) }
            else if !urlEditing { refreshMountedHubTrust() }
            return
        }
        // Receipt-only settlements never project settings or results from an
        // obsolete authority. They still own the matching request's pending UI.
        if (frame.op == "settings" && frame.settings == nil) ||
           (frame.authority_changed == true && ["settings", "pair_code", "channel_test_result"].contains(frame.op)) {
            let hubSaveRequest = hubForm.pendingSave?.requestId
            let settled = !failedSubscription && settleReceipt(envelope, pending: matched)
            if settled {
                rebuild(preservingEditor: true)
                refreshDirectoryViews()
                revealHubError = frame.ok == false && hubSaveRequest != nil && hubForm.pendingSave == nil
            }
            return
        }
        if frame.op == "settings" && frame.request_id == nil {
            let unread = frame.unread_count ?? unreadCount
            let hasAny = frame.activity_has_any ?? activityHasAny
            if (unread, hasAny) != (unreadCount, activityHasAny) {
                (unreadCount, activityHasAny) = (unread, hasAny)
                refreshMenuActivity()
                refreshDirectoryViews()
            }
        }
        let receiptHub = frame.hub ?? matched?.hub
        let settledControl = matched != nil
        let receiptOwner = settledControl ? pendingReceipt?.bannerOwner : nil
        let showStateBanner = {
            if frame.request_id == nil, frame.ok != false, let message = frame.error ?? frame.warning, !message.isEmpty {
                self.updateActionBanner(message, owner: self.bannerOwner(surface: self.activeBannerSurface, op: "state"), advisory: frame.error == nil)
            }
        }
        let settingsHubHint = settingsFrameHub(frame, pending: settledControl && pendingReceipt.map({ Self.channelControlOps.contains($0.op) }) == true ? pendingReceipt : nil)
        var nextSettings = frame.settings
        if frame.op == "state", let defaultHub = frame.hub, !defaultHub.isEmpty,
           var value = nextSettings, value.hubs.contains(where: { $0.name == defaultHub }) {
            for index in value.hubs.indices {
                value.hubs[index].is_default = (value.hubs[index].name == defaultHub)
            }
            nextSettings = value
        }
        let activityPresenceChanged = frame.activity_has_any.map { $0 != activityHasAny } ?? false
        let settingsChanges = nextSettings.map {
            changedHubAuthorities(from: settings?.hubs ?? hubs, to: $0.hubs, live: settings == nil)
        } ?? []
        if frame.op == "settings" {
            for hub in settingsChanges { invalidateHubAuthority(hub, replacement: nextSettings?.hubs.first { $0.name == hub }) }
        }
        if frame.op == "settings", let value = nextSettings, frame.ok == false {
            // Only the dedicated action field can be correlated to this receipt.
            let owner = receiptOwner.flatMap { owner in
                owner.op == "set_host_hub" && value.host_hub.action_error != nil ? owner : nil
            }
            acceptSettings(value, hub: settingsHubHint, savedRequest: frame.request_id, sourceOp: frame.source_op,
                           receiptFailed: true, projectedHostAction: owner)
        }
        let hubErrorBefore = hubForm.error
        let settled = !failedSubscription && settleReceipt(envelope, pending: matched, frame: frame)
        revealHubError = hubForm.error != hubErrorBefore && hubForm.isOpen
        if envelope.failed && frame.op != "channel_test_result" ||
           ["activity_message", "activity_message_body", "composer_result"].contains(frame.op) {
            if settled { rebuild(preservingEditor: true) }
            return
        }
        // A committed action can omit the state projection.
        if frame.op == "state", frame.ok == true, frame.committed == true,
           frame.request_id != nil, frame.hubs == nil || frame.listeners == nil {
            rebuild(preservingEditor: true)
            refreshDirectoryViews()
            return
        }
        if frame.op == "settings", let value = nextSettings {
            let hubSaveSucceeded = frame.ok == true && ["setup_save_hub", "paste_hub_invite"].contains(frame.source_op ?? "")
            acceptSettings(value, hub: settingsHubHint, channelSave: settledControl ? projectedSave : nil, savedRequest: frame.request_id, sourceOp: frame.source_op, confirmHubSave: hubSaveSucceeded, savedHub: frame.hub)
            if receiptOwner == nil, let warning = frame.warning, !warning.isEmpty, frame.source_op != "channel_test",
               frame.request_id == nil || !Self.trackedOps.contains(frame.source_op ?? "") {
                showStandaloneBanner(warning, surface: .settings, op: frame.source_op ?? "settings", hub: frame.hub, advisory: true)
            }
            if !settingsChanges.isEmpty || matched?.op == "hub_action" || updateChanged || updateReceipt || visibleMenuBanner != previousMenuBanner {
                rebuild(preservingEditor: true)
            }
            return
        }
        if frame.op == "pair_code", frame.authority_changed != true, let id = frame.channel_id {
            let hub = frame.hub ?? pendingReceipt?.hub ?? effectiveChannelHub
            let key = channelEditorKey(hub: hub, channel: id)
            guard let request = frame.request_id, let pending = pendingReceipt,
                  pending.op == "channel_pair", pending.hub == hub, pending.target == id,
                  pending.channelEditor == key, var ui = settingsChannels.editors[key], ui.pairing?.origin == .requested(request) else { return }
            ui.pairing = .init(origin: .displayed(request), instruction: frame.instruction ?? frame.code ?? "",
                               command: frame.pairing_command ?? frame.instruction, url: frame.pairing_url)
            if hub == effectiveChannelHub, let command = frame.pairing_command {
                copyText(command, key: .init(.channelPair, key))
            }
            settingsChannels.editors[key] = ui
            revealPairingChannel = hub == effectiveChannelHub ? id : nil
            return
        }
        if frame.op == "channel_test_result", frame.authority_changed != true, let id = frame.channel_id {
            guard frame.request_id == nil || settledControl else { return }
            let key = channelEditorKey(hub: receiptHub ?? effectiveChannelHub, channel: id)
            guard frame.request_id == nil || pendingReceipt?.channelEditor == key else { return }
            let ok = frame.ok == true
            let warning = ok ? envelope.channelTestWarning?.trimmedWhitespace : nil
            var detail = frame.detail ?? frame.error ?? (ok ? "Test sent" : "Test failed")
            // The correlated producer's display detail already incorporates its
            // maintenance warning. Legacy replies carried only the standalone field.
            if let warning, frame.target == nil || frame.detail == nil { detail += "; \(warning)" }
            settingsChannels.editors[key, default: ChannelUiState()].testResult = .init(
                tone: ok ? (warning == nil ? .success : .advisory) : .failure, detail: detail, requestID: frame.request_id)
            settingsChannels.editors[key, default: ChannelUiState()].testResultIsLatest = true
            return
        }
        if frame.op == "state", var h = frame.hubs, let l = frame.listeners {
            if let defaultHub = frame.hub, !defaultHub.isEmpty, h.contains(where: { $0.name == defaultHub }) {
                for index in h.indices {
                    h[index].is_default = (h[index].name == defaultHub)
                }
            }
            if let hasAny = frame.activity_has_any { activityHasAny = hasAny }
            let a = frame.available ?? []
            let nextDiscovery = frame.discovery ?? discovery
            let discoveryChanged = discovery != nextDiscovery
            discovery = nextDiscovery
            // Only state carries the unfiltered network count; Directory replies are query-scoped.
            let onlineCount = frame.directory_online_count ?? networkOnlineCount
            let networkCountChanged = onlineCount != networkOnlineCount
            let nextUnread = frame.unread_count ?? unreadCount
            let previouslyShowHub = showDirectoryRowHub
            let previousDirectoryHubs = enabledDirectoryHubs
            let previousDirectoryHub = directoryHub
            let liveChanges = changedHubAuthorities(from: hubs, to: h, live: true)
            for hub in liveChanges.union(settingsChanges) {
                let replacement = settingsChanges.contains(hub) ? nextSettings?.hubs.first { $0.name == hub } : h.first { $0.name == hub }
                invalidateHubAuthority(hub, replacement: replacement)
            }
            let hubRowsChanged = h != hubs
            let listenerRowsChanged = l != listeners
            let previousMenuHub = effectiveTargetHub
            let previousAppsConfigured = settings?.apps.contains(where: \.isConfigured)
            let previousListeners = listeners
            let hasDirectoryRevision = workspaceNavigation.directoryRevision != nil || frame.directory_revision != nil
            let directoryRevisionChanged = frame.directory_revision.map { workspaceNavigation.observeDirectoryRevision($0) } ?? false
            if h != hubs, localCandidates.contains(where: { candidate in
                blockedDirectoryRoute(for: candidate) != candidate.blockedRoute(h.first { $0.name == candidate.hub }?.readiness)
            }) { directoryDirty = true }
            hubs = h
            let supportsReconciliation = frame.composer_reconcile_only == true
            let capabilityChanged = supportsComposerReconciliation != supportsReconciliation
            supportsComposerReconciliation = supportsReconciliation
            if frame.authority_changed != true, capabilityChanged || !composerAttempts.awaitingAuthority.isEmpty {
                composerAttempts.didReceiveLiveState()
                layoutComposer()
                updateDirectoryWarnings()
            }
            showStateBanner()
            if !directoryHub.isEmpty && !enabledDirectoryHubs.contains(directoryHub) { directoryHub = "" }
            if previouslyShowHub != showDirectoryRowHub { directoryDirty = true }
            let directoryHubsChanged = previousDirectoryHubs != enabledDirectoryHubs
            if (previousDirectoryHubs.count > 1) != (enabledDirectoryHubs.count > 1) {
                lastDirectoryFacetSignature = nil
                updateComposerTargetPresentation()
            }
            // Uncorrelated state cannot authorize actions in a new A → B → A visit.
            let activityNeedsRefresh = activeDirectoryMode == .activity && directoryQuerySynchronized &&
                activityProjection.applying(frame, in: workspaceNavigation).1
            let activityChanged = activityPresenceChanged || nextUnread != unreadCount
            unreadCount = nextUnread
            let nextHarnesses = frame.harnesses ?? harnesses
            let harnessesChanged = nextHarnesses != harnesses
            if harnessesChanged { harnesses = nextHarnesses; directoryDirty = true }
            // An unchanged save acknowledgement still needs to refresh the settings feedback.
            let settingsChanged = nextSettings.map { $0 != settings } ?? false
            let inventoryChanged = nextSettings.map { channelInventoryChanged($0, hub: settingsHubHint) } ?? false
            let settingsReceipt = (hostPort.pending && frame.request_id == hostPort.submission?.requestId) || (settledControl && projectedSave != nil)
            let availableChanged = a != available
            listeners = l; available = a; networkOnlineCount = onlineCount
            if (settingsChanged || inventoryChanged || settingsReceipt), let value = nextSettings ?? settings {
                acceptSettings(value, hub: settingsHubHint, channelSave: settledControl ? projectedSave : nil, savedRequest: frame.request_id, sourceOp: frame.source_op)
            }
            let menuHub = effectiveTargetHub
            let menuListenersChanged = listenerRowsChanged &&
                previousListeners.filter { $0.hub == menuHub } != l.filter { $0.hub == menuHub }
            let fleetChanged = frame.fleet.map { entries in
                let old = fleet.filter { $0.hub == menuHub }
                let next = entries.filter { $0.hub == menuHub }
                guard menuState.isOpen else { return next != old }
                // menuWillOpen freezes rank, but all other Fleet changes remain live.
                return !next.elementsEqual(old) { $0.withoutRecency == $1.withoutRecency }
            } ?? false
            if let entries = frame.fleet { fleet = entries }
            // Settings can pause the Inbox. If the paused rows arrived first,
            // settlement alone must release the menu's pending Resume control.
            let menuReceipt = matched.map {
                $0.bannerOwner.scope.surface == .menu || $0.op == "hub_action" ||
                    $0.op == "human_inbox_update" || Self.sessionControlOps.contains($0.op)
            } ?? false
            if !hasRenderedState || updateChanged || menuReceipt || discoveryChanged || harnessesChanged ||
                previousAppsConfigured != settings?.apps.contains(where: \.isConfigured) || previousMenuHub != menuHub ||
                visibleMenuBanner != previousMenuBanner || hubRowsChanged || menuListenersChanged ||
                availableChanged || fleetChanged {
                hasRenderedState = true
                rebuild(preservingEditor: true)
            } else if activityChanged { refreshMenuActivity() }
            else if listenerRowsChanged || networkCountChanged { updateStatusItem() }
            if directoryDirty || directoryHubsChanged || activityChanged { refreshDirectoryViews() }
            let legacyDirectoryChange = !hasDirectoryRevision && (hubRowsChanged || listenerRowsChanged || networkCountChanged || frame.activity_hub != nil)
            let directoryNeedsRefresh = activeDirectoryMode == .directory && (directoryRevisionChanged || legacyDirectoryChange)
            let authorityChanges = liveChanges.union(settingsChanges)
            let scopedAuthorityChanged = previousDirectoryHub.isEmpty ? !authorityChanges.isEmpty : authorityChanges.contains(previousDirectoryHub)
            if directoryVisible && (scopedAuthorityChanged || activityNeedsRefresh || directoryNeedsRefresh) {
                queryDirectory()
            }
            if headless { diagnostic("state hubs=\(h.count) listeners=\(l.count)" + (a.isEmpty ? "" : " available=\(a.count)")) }
        } else if frame.op == "directory", let peers = frame.peers {
            let hub = frame.hub ?? ""
            guard let request = frame.request_id, directoryQueryAttempt.canProject(request),
                  request == directoryQueryOwner?.requestID, directoryQueryOwner?.scope == bannerScope(.directory), hub == directoryHub,
                  let query = frame.query, query.utf8.elementsEqual(directoryQuery.utf8), frame.scope == activeDirectoryScope.rawValue,
                  frame.harness == directoryHarnessFilter.wireHarness else { return }
            // Older receipts have no mode. Their reserved strings cannot identify a plugin.
            let mode = frame.harness_mode ?? (frame.harness == "all" || frame.harness == "human" ? frame.harness : "plugin")
            guard mode == directoryHarnessFilter.wireMode else { return }
            directoryQueryAttempt.succeed(request)
            directoryQuerySynchronized = true
            if let revision = frame.directory_revision { _ = workspaceNavigation.observeDirectoryRevision(revision) }
            let coverage = frame.effective_scope.flatMap { scope in
                frame.query_outcome.map { DirectoryCoverage(scope: scope, outcome: $0, hubs: frame.hub_outcomes ?? []) }
            }
            var warningsChanged = directoryQueryNotice != nil || directoryCoverage != coverage
            directoryCoverage = coverage
            directoryQueryNotice = nil
            if let hasAny = frame.activity_has_any { activityHasAny = hasAny }
            let online = frame.online_count ?? peers.count
            let menuChanged = activityPresenceChanged || (frame.unread_count ?? unreadCount) != unreadCount
            let activityProjectionChanged = frame.authority_changed != true && updateActivity(frame)
            let selectorChanged = activeDirectoryMode == .directory && !matchesDirectoryProjection
            let candidates = frame.local_candidates ?? []
            let matched = frame.matched_count ?? peers.count
            let rowsChanged = menuChanged || activityProjectionChanged || (activeDirectoryMode == .directory && (
                selectorChanged || localCandidates != candidates || localCandidateTotal != frame.local_candidate_total ||
                directoryAllPeers != peers || directoryMatchedCount != matched || scopedDirectoryOnlineCount != online))
            if activeDirectoryMode == .directory {
                let warnings = frame.warnings ?? []
                let kinds = coverage.map { coverage in
                    Dictionary(coverage.hubs.map { ($0.hub, $0.status.rawValue) }, uniquingKeysWith: { _, last in last })
                } ?? frame.warning_kinds ?? [:]
                warningsChanged = warningsChanged || warnings != directoryWarnings || kinds != directoryWarningKinds
                directoryWarnings = warnings
                directoryWarningKinds = kinds
                localCandidates = candidates
                localCandidateTotal = frame.local_candidate_total
                directoryAllPeers = peers
                directoryProjectionRevision = workspaceNavigation.scopeRevision
                serverDirectoryHub = hub
                directoryMatchedCount = matched
                scopedDirectoryOnlineCount = online
            }
            if let u = frame.unread_count { unreadCount = u }
            if directoryDirty || rowsChanged || warningsChanged { refreshDirectoryViews(resetDirectoryViewport: selectorChanged) }
            if hasRenderedState && settledControl { rebuild(preservingEditor: true) }
            else if menuChanged { refreshMenuActivity() }
            if headless { diagnostic("directory peers=\(peers.count) matched=\(directoryMatchedCount) online=\(scopedDirectoryOnlineCount)") }
        } else if frame.op == "state" {
            showStateBanner()
            if updateChanged || updateReceipt || visibleMenuBanner != previousMenuBanner { rebuild(preservingEditor: true) }
        }
    }

    private static let directoryQueryOps = ["query_directory", "open_directory"]

    // Bind the current row at action ingress, before the output queue can wait.
    // An explicit stamp captured by a confirmation is never replaced here.
    private func bindControlAction(_ action: inout [String: Any], operation: String, surface: ActionSurface) -> Bool {
        let channel = Self.channelControlOps.contains(operation)
        guard channel || Self.hubBoundOps.contains(operation) else { return true }
        guard let hub = action["hub"] as? String ?? (channel ? effectiveChannelHub : nil), !hub.isEmpty else { return true }
        let live = hubs.first { $0.name == hub }
        let displayed = controlHub(hub)
        func set(_ key: String, _ value: Any?) {
            if action[key] == nil { action[key] = value }
        }
        if channel, let id = action["channel_id"] as? String,
           let row = settingsChannels.inventory[hub]?.first(where: { $0.id == id }) {
            set("expected_authority", row.channel_authority?.wireValue)
            set("expected_channel_binding", row.channel_binding_revision)
            if operation == "channel_save", action["scope"] as? String == "user",
               let label = action["display_label"] as? String, let service = action["expected_service_identity"] as? String,
               (row.channel_binding_revision != nil || action["expected_reuse_source"] != nil) {
                guard let reuse = row.reusable_binding, let source = reuse.source_authority,
                      label == reuse.display_label, service == row.service_identity,
                      action["values"] as? [String: String] == reuse.values,
                      channelHubReadiness(reuse.source_hub) == .connected,
                      hubs.first(where: { $0.name == reuse.source_hub })?.action_authority.map({ $0 == source }) != false else {
                    showStandaloneBanner("The suggested channel binding changed. Review the current channel before linking.", surface: surface, op: operation, hub: hub)
                    rebuildSettingsPanel(tabs: [.channels])
                    return false
                }
                set("expected_reuse_source", source.wireValue)
            }
        } else if operation == "set_human_device" {
            // Attach and detach require an explicit displayed binding, including
            // a JSON null when no record exists. Do not infer it from Inbox state.
            return action["expected_authority"] != nil && action["expected_binding"] != nil
        } else if Self.hubBoundOps.contains(operation) {
            set("expected_authority", (live?.action_authority ?? displayed?.action_authority)?.wireValue)
            if operation == "human_inbox_update" {
                set("expected_node_id", displayed?.human_listener_id)
            } else if ["unlisten_session", "set_listen_mode", "set_scope"].contains(operation),
                      let listener = listeners.first(where: { row in
                          guard row.hub == hub else { return false }
                          if let id = action["listener_id"] as? String { return row.listener_id == id }
                          return row.harness == action["harness"] as? String &&
                              (action["session_id"] as? String).map { row.session_id.utf8.elementsEqual($0.utf8) } == true
                      }) {
                set("expected_binding", listener.local_binding?.wireValue)
                if operation == "unlisten_session", listener.local_binding != nil { set("listener_id", listener.listener_id) }
            }
        }
        return true
    }

    func emit(_ action: [String: Any], userInitiated: Bool = true, appCheck: Bool = false, from origin: ActionSurface? = nil) {
        guard quitState == .running else { return }
        let operation = action["op"] as? String ?? ""
        if operation == "quit" { NSApp.terminate(nil); return }
        if operation == "hub_action", let hub = action["hub"] as? String,
           let intent = action["action"] as? String, Self.hubSignInActions.contains(intent), hubSignInPending(hub) { return }
        let surface = origin ?? actionSurface(for: operation)
        if userInitiated && surface == .menu && menuBanner?.owner?.op == "" &&
            !["query_directory", "refresh_available", "close_settings", "close_directory"].contains(operation) {
            menuBanner = nil; rebuild(preservingEditor: true)
        }
        var outgoing = action
        guard bindControlAction(&outgoing, operation: operation, surface: surface) else { return }
        // Titles are display projections. Only rename_session authors a title.
        if operation == "listen_session" { outgoing.removeValue(forKey: "title") }
        let isParsePreview = operation == "paste_hub_invite" && (action["parse_only"] as? Bool == true)
        let tracked = Self.trackedOps
        if tracked.contains(operation) || directoryActionOps.contains(operation) || operation == "open_settings" {
            outgoing["request_id"] = (action["request_id"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? UUID().uuidString
        }
        guard let data = try? JSONSerialization.data(withJSONObject: outgoing, options: [.sortedKeys]), data.count <= 1_048_576 else {
            let message = "This action is too large to send. Shorten the input and try again."
            if operation == "setup_save_hub" { hubForm.failSave(message) }
            else if operation == "set_host_hub", hostPort.pending, action["request_id"] as? String == hostPort.submission?.requestId {
                hostPort.submission = nil; hostPort.error = .init(message)
            }
            else if operation == "set_host_name", let request = action["request_id"] as? String {
                settleHostName(.init(op: "error", request_id: request, source_op: operation, error: message))
            }
            else if operation == "paste_hub_invite" {
                if isParsePreview {
                    hubForm.parseRequest = ""
                    hubForm.error = .init(message)
                } else {
                    let owner = bannerOwner(surface: surface, op: operation)
                    updateActionBanner(message, owner: owner)
                }
            }
            else if operation == "send_signal" { pendingComposer = nil; setComposerStatus(message) }
            else if surface == .settings { settingsBannerError = message }
            else { menuBannerError = message }
            rebuild(preservingEditor: true); if settingsPanel != nil { rebuildSettingsPanel(preservingEditor: true) }
            return
        }
        if tracked.contains(operation) && !isParsePreview, let request = outgoing["request_id"] as? String {
            let channel = outgoing["channel_id"] as? String
            let formHub = operation == "setup_save_hub" ? (outgoing["original_name"] ?? outgoing["name"]) as? String : nil
            let hub = outgoing["hub"] as? String ?? formHub ?? (channel == nil ? "" : effectiveChannelHub)
            let session = (outgoing["session_id"] as? String).map { "\(outgoing["harness"] as? String ?? ""):\($0)" }
            let hostTarget = action["trust"] != nil ? "trust" : action["auth_mode"] != nil ? "access"
                : request == hostPort.submission?.requestId ? "port" : "sharing"
            let inboxTarget = action["paused"] != nil ? "paused" : (action["ack_on_delivery"] != nil ? "ack_on_delivery" : "scope")
            let localTarget = operation == "set_host_hub" ? hostTarget : (operation == "human_inbox_update" ? inboxTarget : "")
            let target = channel ?? session ?? outgoing["harness"] as? String ?? localTarget
            let bannerTarget = outgoing["listener_id"] as? String ?? outgoing["action"] as? String ?? target
            let inlineTarget: InlineTarget = operation == "set_host_hub" && hostTarget == "port" ? .hostPort
                : operation == "setup_save_hub" ? .hubForm : .banner
            var submitted = ReceiptTarget(action: outgoing)
            if !hub.isEmpty { submitted.hub = hub }
            let objectSpelling = operation == "setup_save_hub" && hub.isEmpty ? hubForm.effectiveURL : bannerTarget
            let targetIdentity = controlTarget(operation, hub: hub, target: objectSpelling, submitted: submitted)
            guard !pendingControls.values.contains(where: { $0.bannerOwner.control == targetIdentity ||
                (targetIdentity.object == .signIn && $0.hub == hub && $0.bannerOwner.control?.object == .signIn) }) else {
                if hubForm.pendingSave?.requestId == request {
                    hubForm.pendingSave = nil
                    hubForm.error = .init("A save for this Hub is already pending.")
                    refreshMountedHubFormFeedback()
                }
                return
            }
            var owner = bannerOwner(surface: surface, op: operation, hub: hub, target: bannerTarget,
                                    requestID: request, inlineTarget: inlineTarget)
            owner.control = targetIdentity
            if Self.updateOps.contains(operation) { updateFailure = nil }
            else { clearBannerForRetry(owner) }
            let editor = channel.map { channelEditorKey(hub: hub, channel: $0) }
            var pending = PendingControl(op: operation, hub: hub, target: target, appCheck: appCheck, bannerOwner: owner,
                                         channelEditor: editor, submitted: submitted)
            if let authority = outgoing["expected_authority"],
               let data = try? JSONSerialization.data(withJSONObject: authority) {
                pending.expectedAuthority = try? JSONDecoder().decode(ChannelAuthority.self, from: data)
            }
            pending.purgesData = operation == "setup_disconnect_all" && action["purge_data"] as? Bool == true
            if let key = editor {
                if operation == "channel_pair" {
                    var pairing = settingsChannels.editors[key]?.pairing ?? .init(origin: .requested(request))
                    pairing.origin = .requested(request)
                    settingsChannels.editors[key, default: ChannelUiState()].pairing = pairing
                }
                if operation == "channel_test" { settingsChannels.editors[key, default: ChannelUiState()].testResultIsLatest = false }
                if Self.channelSaveOps.contains(operation), let values = outgoing["values"] as? [String: Any] {
                    let scope = outgoing["scope"] as? String ?? (operation == "save_hub_service" ? "hub" : "user")
                    let submitted = values.compactMapValues { value in
                        (value as? String) ?? (value as? Bool).map(String.init)
                    }
                    let mode = (outgoing["inbound_mode"] as? String).flatMap(ChannelDeliveryMode.init(rawValue:))
                    pending.channelSave = .init(scope: scope, values: submitted, deliveryMode: mode)
                }
                if Self.channelResetOps.contains(operation) {
                    let resetHub = outgoing["reset_hub"] as? Bool == true
                    let resetUser = outgoing["reset_user"] as? Bool == true
                    var submitted = settingsChannels.editors[key] ?? ChannelUiState()
                    submitted.testResult = nil
                    pending.channelReset = (hub: resetHub, user: resetUser, submitted: submitted)
                }
            }
            pendingControls[request] = pending
            if directoryVisible, activeDirectoryMode == .directory, operation == "hub_action",
               Self.hubSignInActions.contains(bannerTarget) {
                updateDirectoryEmptyState()
            }
        }
        if directoryActionOps.contains(operation), let request = outgoing["request_id"] as? String {
            directoryActionOwner = bannerOwner(surface: .directory, op: operation, hub: action["hub"] as? String ?? directoryHub,
                                               requestID: request, inlineTarget: .directoryAction)
            clearDirectoryActionError()
        }
        if Self.channelControlOps.contains(operation), let id = outgoing["channel_id"] as? String {
            let key = channelEditorKey(hub: outgoing["hub"] as? String ?? effectiveChannelHub, channel: id)
            var removedTestResult = false
            if operation != "channel_test" {
                removedTestResult = settingsChannels.editors[key]?.testResult != nil
                settingsChannels.editors[key, default: ChannelUiState()].testResult = nil
            }
            let saveControl = operation == "channel_save" ? "save_channel" : "save_hub_service"
            if !removedTestResult && Self.channelSaveOps.contains(operation),
               outgoing["inbound_mode"] == nil, outgoing["display_label"] == nil,
               let root = mountedChannelsSettings, root.hub == (outgoing["hub"] as? String ?? effectiveChannelHub),
               let save: MenuControl = findView(in:root,id:"\(saveControl):\(id)") {
                // Pending feedback changes no fields; retain the editor's undo stack.
                save.setPending("Saving…")
            } else if settingsPanel != nil, hubMatchesMountedChannels(outgoing) { rebuildSettingsPanel(tabs: [.channels]) }
        }
        if (Self.hubOrderOps + ["set_host_hub", "hub_action", "setup_toggle_hub", "setup_remove_hub", "set_human_device", "human_inbox_update", "unlisten_all", "setup_apply", "setup_remove_app", "setup_disconnect_all"] + Self.sessionControlOps).contains(operation) {
            rebuild(preservingEditor: true)
            if settingsPanel != nil, let tab = SettingsTab.affected(by: operation),
               tab != .channels || hubMatchesMountedChannels(outgoing) {
                let tabs: Set<SettingsTab> = operation == "hub_action" && activeSettingsTab == .channels ? [tab, .channels] : [tab]
                rebuildSettingsPanel(preservingEditor: true, tabs: tabs)
            }
        }
        if Self.updateOps.contains(operation) {
            rebuild(preservingEditor: true)
            mountedUpdates?.refresh()
        }
        if operation == "open_settings", let hub = outgoing["hub"] as? String, let request = outgoing["request_id"] as? String {
            endChannelSettingsSubscription()
            settingsChannels.subscription = .init(hub: hub, phase: .waiting(request))
            if activeSettingsTab == .channels { scheduleReceiptExpiry(request: request, operation: operation) }
        }
        if let request = outgoing["request_id"] as? String, Self.directoryQueryOps.contains(operation) {
            directoryQueryAttempt.start(request, in: workspaceNavigation)
            scheduleReceiptExpiry(request: request, operation: operation)
        }
        if let request = outgoing["request_id"] as? String,
           (tracked.contains(operation) && !isParsePreview) || directoryActionOps.contains(operation) || ["send_signal", "set_host_name", "paste_hub_invite"].contains(operation) {
            scheduleReceiptExpiry(request: request, operation: operation)
        }
        writeFrame(data + Data([10]))
    }
    func control(_ control: NSControl, textView: NSTextView, doCommandBy commandSelector: Selector) -> Bool {
        if textView.hasMarkedText() { return false }
        if control.identifier?.rawValue.hasPrefix("rename_field:") == true {
            guard !draftEditFenceActive else { return true }
            if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
                cancelSessionRename(); rebuild(); return true
            }
            if commandSelector == #selector(NSResponder.insertNewline(_:)), NSApp.currentEvent?.isRepeatedKeyDown == true { return true }
            if commandSelector == #selector(NSResponder.insertNewline(_:)), let key = renamingSessionKey,
               let listener = listeners.first(where: { $0.scoped_id == key && $0.hub == effectiveTargetHub && $0.can_rename == true }) {
                let newTitle = textView.string
                guard !newTitle.trimmedWhitespace.isEmpty, newTitle.unicodeScalars.count <= 128 else {
                    menuBannerError = "Title must contain 1 to 128 characters."
                    renameField?.textColor = CitoPalette.dangerText
                    renameField?.toolTip = menuBannerError
                    renameField?.setAccessibilityHelp(menuBannerError)
                    rebuild(preservingEditor: true); return true
                }
                emit(["op":"rename_session", "hub":listener.hub, "harness":listener.harness, "session_id":listener.session_id, "title":newTitle])
                cancelSessionRename(); rebuild(); return true
            }
            return false
        }
        // Let AppKit handle the rename sheet's keys, not the Directory behind it.
        if control === directoryRenameSheet?.input { return false }
        if control.window === settingsPanel {
            guard settingsPanel?.firstResponder === textView, textView.delegate === control else { return false }
            if commandSelector == #selector(NSResponder.insertNewline(_:)) { handleSettingsKey("return"); return true }
            if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
                handleSettingsKey("escape")
                return true
            }
            return false
        }
        if commandSelector == #selector(NSResponder.moveDown(_:)) || commandSelector == #selector(NSResponder.moveUp(_:)) {
            guard control !== composerInputField else { return false }
            handleDirectoryKey(commandSelector == #selector(NSResponder.moveDown(_:)) ? "down" : "up")
            return true
        }
        if commandSelector == #selector(NSResponder.insertNewline(_:)) {
            if control === directorySearchField {
                let event = NSApp.currentEvent.flatMap { $0.type == .keyDown ? $0 : nil }
                if let event {
                    if let key = directoryReturnKey(event) { handleDirectoryKey(key) }
                } else { handleDirectoryKey("return") }
                return true
            }
            // DirectoryComposerField owns its native multiline editor commands.
            return false
        }
        if commandSelector == #selector(NSResponder.cancelOperation(_:)) { handleDirectoryKey("escape"); return true }
        return false
    }
}
