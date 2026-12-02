import AppKit
import Darwin

final class Companion: NSObject, NSSearchFieldDelegate, NSTextFieldDelegate, NSWindowDelegate, NSApplicationDelegate {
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
    weak var menuHubStrip: SegmentedPillStrip?
    let cardMenu: NSMenu = ProcessInfo.processInfo.environment["CITO_UI_HEADLESS"] == "1" ? HeadlessMenu() : NSMenu()
    var hubDrawerVisibility: [String: Bool] = [:]
    var renderedScrollHub: String = ""
    var menuScrollOffsets: [String: NSPoint] = [:]
    var menuScrollAnchors: [String: (rowId: String, deltaY: CGFloat)] = [:]
    static let statusIcons: [StatusIconState: NSImage] = [
        .idle: makeCitoStatusIcon(.idle), .active: makeCitoStatusIcon(.active), .warning: makeCitoStatusIcon(.warning)
    ]
    var lastStatusPresentation: (icon: StatusIconState, unread: Int, tooltip: String)?
    var statusUpdateCount = 0
    var menuOpen = false
    var menuDirty = true
    var directoryDirty = true
    var settingsDirty = true
    var settingsRebuildCount = 0
    var directoryReloadCount = 0
    // Inspection flushes views without opening surfaces or emitting visibility IPC.
    var renderingForInspection = false
    var testAppearance: NSAppearance?
    var testScrollerStyleOverride: NSScroller.Style?
    var hubs: [Hub] = [] { didSet { discardOutOfScopeBanners() } }
    var listeners: [Listener] = []
    var available: [Candidate] = []
    var discovery: [DiscoveryState] = []
    var myRemote: [RemotePeer] = []
    var harnesses: [HarnessMeta] = []
    var harnessMap: [String: HarnessMeta] { Dictionary(uniqueKeysWithValues: harnesses.map { ($0.id, $0) }) }
    var selectedTargetHub: String = "" { didSet { discardOutOfScopeBanners() } }
    var expandedSessionActions = Set<String>()
    var renamingSessionKey: String?
    weak var renameField: NSTextField?
    var myRemoteCollapsed = true
    var availableCollapsed = true
    var collapsedGroups = Set<String>()
    var directoryWarnings: [String] = []
    var directoryQueryError: String?
    var directoryActionError: String?
    var directoryActionErrorSourceOp: String?
    var directoryActionWarning: String?
    var latestDirectoryActionRequestId: String?
    var pendingBulkActivityRequest: String? { didSet { updateDirectoryFacetStyles() } }
    let directoryActionOps = ["clear_activity_history", "ack_signals", "copy_activity_message"]
    var directoryWarningLabel: NSTextField?
    var directoryRequestId = ""
    var composerDraftIdempotencyKey = UUID().uuidString
    struct PendingMessageCopy {
        let requestId: String
        let hub: String
        let signalId: String
    }
    var pendingMessageCopy: PendingMessageCopy?
    var activityTotal: Int?
    var activityHasAny = false
    var activityUnreadCount = 0
    var serverActivityHub = ""
    var serverActivityFilter: String?
    var serverActivityQuery = ""
    var activitySnapshot: String?
    func copyText(_ text: String, control: MenuControl? = nil, feedback: String = "✓ Copied",
                  key: TransientFeedbackStore.Key? = nil) {
        if let pending = pendingMessageCopy, latestDirectoryActionRequestId == pending.requestId { latestDirectoryActionRequestId = nil }
        pendingMessageCopy = nil
        appPasteboard.clearContents()
        appPasteboard.setString(text, forType: .string)
        if let key {
            self.feedback.set(key, until: Date().addingTimeInterval(1.2))
            control?.showFeedback(feedback, key: key)
        } else { control?.copied(feedback) }
    }
    func readPasteboardString() -> String {
        appPasteboard.string(forType: .string) ?? ""
    }
    var networkOnlineCount = 0
    var scopedDirectoryOnlineCount = 0
    var directoryMatchedCount = 0
    var unreadCount = 0
    var directoryMode = "directory"
    var activityFilter = "me" { didSet { if oldValue != activityFilter { resetDirectoryActionContext() } } }
    var activityAllItems: [ActivityItem] = []
    var activityFilteredItems: [ActivityItem] = []
    var directoryAllPeers: [RemotePeer] = []
    var directoryFilteredPeers: [RemotePeer] = []
    let feedback = TransientFeedbackStore.shared
    var settingsDeferredTabs: Set<SettingsTab> = []
    var settingsRebuildDeferred: Bool { !settingsDeferredTabs.isEmpty }
    var menuRebuildDeferred = false
    var headlessMenuPanel: KeyWindow?
    var directoryVisible = false
    var directoryQuery = "" { didSet { if oldValue != directoryQuery { resetDirectoryActionContext() } } }
    var directoryScopeFilter = "all" { didSet { if oldValue != directoryScopeFilter { resetDirectoryActionContext() } } }
    var directoryHarnessFilter: DirectoryHarnessSelection = .all { didSet { if oldValue != directoryHarnessFilter { resetDirectoryActionContext() } } }
    var directoryHub = "" { didSet {
        if directoryHub != oldValue {
            resetDirectoryActionContext()
            directoryDirty = true
        }
    } }
    var enabledDirectoryHubs: [String] { hubs.filter { $0.enabled != false }.map(\.name) }
    var showDirectoryRowHub: Bool { enabledDirectoryHubs.count > 1 && directoryHub.isEmpty }
    struct DirectoryViewport {
        var selectedIndex = 0
        var offset: NSPoint?
        var anchorRow = NSNotFound
        var deltaY: CGFloat = 0
    }
    var directoryViewports: [String: DirectoryViewport] = [:]
    var directorySelectedIndex: Int {
        get { directoryViewports[directoryMode]?.selectedIndex ?? 0 }
        set { directoryViewports[directoryMode, default: DirectoryViewport()].selectedIndex = newValue }
    }
    var mountedDirectoryMode: String?
    var restoringDirectorySelection = false
    var directoryPanel: KeyWindow?
    var directorySearchField: NSSearchField?
    var directoryModeDirPill: MenuControl?
    var directoryModeActPill: MenuControl?
    var directoryTableView: NSTableView?
    var directoryScrollView: NSScrollView?
    var directorySummaryLabel: NSTextField?
    var directoryShortcutsLabel: NSTextField?
    var serverDirectoryQuery: String?
    var serverDirectoryScope = "all"
    var serverDirectoryHarness: DirectoryHarnessSelection = .all

    var serverDirectoryHub = ""
    struct ActivityClearConfirmation {
        let snapshot: String
        let count: Int
    }
    var activityClearConfirmation: ActivityClearConfirmation?
    var activityClearConfirm: Bool { activityClearConfirmation != nil }
    var directoryFacetBar: NSView?
    var lastDirectoryFacetSignature: [(id: String, display_name: String)]?
    var directoryFacetControls: [String: MenuControl] = [:]
    var directoryComposerBar: NSView?
    var composerTargetPill: SurfaceView?
    var composerTargetLabel: NSTextField?
    var composerSendButton: MenuControl?
    var composerError = ""
    var composerInputField: NSTextField?
    var composerTarget = ""
    var composerDisplayTarget = ""
    var composerTargetHub = ""
    var composerReplySignalId: String?
    var composerErrorLabel: NSTextField?
    struct PendingComposerSend {
        let composerDraftIdempotencyKey: String
        let text: String
        let requestId: String
        let target: String
        let hub: String
        let replySignalId: String?
    }
    private func ownsComposerDraft(_ submission: PendingComposerSend) -> Bool {
        composerDraftIdempotencyKey == submission.composerDraftIdempotencyKey &&
            (composerTargetHub, composerTarget, composerReplySignalId) == (submission.hub, submission.target, submission.replySignalId)
    }
    var composerDraftText: String { composerInputField?.currentEditor()?.string ?? composerInputField?.stringValue ?? "" }

    private func showComposerFailure(_ error: String?, for submission: PendingComposerSend) {
        if ownsComposerDraft(submission) {
            showComposerFailure(error)
        } else {
            showComposerDirectoryNotice(error ?? "Send failed.")
        }
    }
    var pendingComposer: PendingComposerSend? { didSet {
        if let send = composerSendButton {
            send.reservedTitles = [("Send ⏎", nil), ("Sending…", nil)]
            if pendingComposer == nil {
                send.clearFeedback(title: "Send ⏎", accessibilityLabel: "Send message (Return)")
                send.isEnabled = true
                send.toolTip = "Send message (Return)"
            } else {
                send.setPending("Sending…")
                send.toolTip = "Sending message…"
                send.setAccessibilityLabel(send.toolTip)
            }
            send.frame.size.width = send.reservedWidth
        }
        layoutComposer()
    } }
    var settings: SettingsPayload? { didSet {
        discardOutOfScopeBanners()
        let mounted = mountedChannelsSettings
        for old in oldValue?.hubs ?? [] where !old.sharesChannelAuthority(with: settings?.hubs.first { $0.name == old.name }) {
            if settingsChannels.subscribedHub == old.name { settingsChannels.subscribedHub = "" }
            settingsScrollOffsets.removeValue(forKey: "\(SettingsTab.channels.scrollId):\(old.name)")
            // Reset the mounted pre-image too: rebuilding recaptures its offset before replacing it.
            if let mounted, mounted.hub == old.name, let scroll = mounted.enclosingScrollView {
                let top = max(0, mounted.frame.height - scroll.contentSize.height)
                scroll.contentView.scroll(to: NSPoint(x: 0, y: top))
                scroll.reflectScrolledClipView(scroll.contentView)
            }
        }
    } }
    var settingsVisible = false
    var settingsActiveTab = "apps" { didSet {
        if oldValue != settingsActiveTab { settingsBannerError = nil; hostPort.error = nil }
    } }
    var settingsPanel: KeyWindow?
    struct PendingHubSave: Equatable {
        let profile: HubFormProfile
        let requestId: String
        let generation: Int
        let nameExplicit: Bool
    }
    struct HubFormState: Equatable {
        enum Mode: Equatable {
            case closed
            case add
            case edit(HubFormProfile)
        }

        var mode: Mode
        var isOpen: Bool { if case .closed = mode { return false }; return true }
        var isEditing: Bool { if case .edit = mode { return true }; return false }
        var originalName: String { initialHub?.name ?? "" }
        var initialHub: HubFormProfile? { if case let .edit(hub) = mode { return hub }; return nil }
        var error: HubInlineError?
        var parseRequest = ""
        var isInviteDraft: Bool {
            let raw = url.trimmingCharacters(in: .whitespacesAndNewlines)
            return raw.hasPrefix("cito setup ") || raw.hasPrefix("{")
        }
        var proposedName: String? = nil
        var pendingSave: PendingHubSave?
        var generation = 0
        var name = ""
        var url = ""
        var auth = "none"
        var authExplicit = false
        var token = ""
        var user = ""
        var issuer = ""
        var clientId = ""
        var redirectPort = ""
        var oidcManualExpanded = false

        var hasOIDCDraft: Bool { !issuer.isEmpty || !clientId.isEmpty || !redirectPort.isEmpty }
        var oidcExpanded: Bool {
            if oidcManualExpanded { return true }
            if let initial = initialHub {
                return issuer != initial.issuer || clientId != initial.clientId || redirectPort != initial.redirectPort
            }
            return hasOIDCDraft
        }

        mutating func failSave(_ message: String, owner: BannerOwner? = nil) {
            pendingSave = nil
            error = .init(message, owner: owner)
            if isOpen && auth == "oidc" { oidcManualExpanded = true }
        }

        init(mode: Mode = .closed) { self.mode = mode }
        init(editing hub: Hub) {
            mode = .edit(hub.formProfile)
            name = hub.name
            url = hub.url
            auth = hub.auth_mode
            authExplicit = true
            user = hub.user ?? ""
            issuer = hub.issuer ?? ""
            clientId = hub.client_id ?? ""
            redirectPort = hub.redirect_port.map(String.init) ?? ""
        }
    }
    var hubForm = HubFormState()

    func normalizeHubName(_ raw: String) -> String {
        // Match Rust's Unicode White_Space trim and preserve valid explicit names.
        let name = raw.replacingOccurrences(of: #"\A\p{White_Space}+|\p{White_Space}+\z"#,
                                            with: "", options: .regularExpression)
        if name == "local" || (name.lowercased() != "local" &&
            name.range(of: #"\A[A-Za-z0-9][A-Za-z0-9_-]{0,31}\z"#, options: .regularExpression) != nil) {
            return name
        }
        let ascii = name.replacingOccurrences(of: "[^A-Za-z0-9]+", with: "-", options: .regularExpression)
        let normalized = String(ascii.drop(while: { $0 == "-" }).prefix(32))
        let slug = normalized.hasSuffix("-") ? String(normalized.dropLast()) : normalized
        return slug.lowercased() == "local" ? "" : slug
    }

    struct HostHubSubmission: Equatable {
        let requestId: String
        let port: Int
    }
    struct HostHubPortState: Equatable {
        var submission: HostHubSubmission?
        var pending: Bool { submission != nil }
        var error: HubInlineError?
        var draft: String?
    }
    var projectedHostErrorOwner: BannerOwner?
    struct HubInviteState: Equatable {
        var requestId: String?
    }
    struct SettingsChannelsState {
        var selectedHub = ""
        var subscribedHub = ""
        var inventory: [String: [ChannelSetupItem]] = [:]
        var errors: [String: String] = [:]
        var editors: [String: ChannelUiState] = [:]
    }
    var hostPort = HostHubPortState()
    var hubInvite = HubInviteState()
    var activeUninstallAlert: NSAlert?
    var settingsChannels = SettingsChannelsState() { didSet { discardOutOfScopeBanners() } }
    var settingsBannerError: String? {
        get { visibleBanner(settingsBanner) }
        set { settingsBanner = newValue.map { Banner(message: $0, owner: bannerOwner(surface: .settings)) } }
    }
    var menuBannerError: String? {
        get { visibleBanner(menuBanner) }
        set { menuBanner = newValue.map { Banner(message: $0, owner: bannerOwner(surface: .menu)) } }
    }
    enum ActionSurface { case menu, settings }
    struct BannerScope: Equatable {
        let surface: ActionSurface
        let tab: String?
        let hub: String
    }
    struct BannerOwner: Equatable {
        let scope: BannerScope
        let op: String
        let hub: String
        let target: String
    }
    struct HubInlineError: Equatable {
        let message: String
        let owner: BannerOwner?

        init(_ message: String, owner: BannerOwner? = nil) {
            self.message = message
            self.owner = owner
        }
    }
    enum SettingsInlineDiagnostic {
        case action(BannerOwner), hubRow(String), channel(String)

        func belongs(to owner: BannerOwner) -> Bool {
            switch self {
            case .action(let inlineOwner): return inlineOwner == owner
            case .hubRow(let name):
                return !["set_host_hub", "setup_save_hub", "paste_hub_invite"].contains(owner.op) && (owner.hub.isEmpty || name == owner.hub)
            case .channel(let name): return owner.hub.isEmpty || name == owner.hub
            }
        }
    }
    private struct Banner {
        let message: String
        let owner: BannerOwner
    }
    private var settingsBanner: Banner?
    private var menuBanner: Banner?

    func actionBannerOwner(for surface: ActionSurface) -> BannerOwner? {
        (surface == .menu ? menuBanner : settingsBanner)?.owner
    }

    private func bannerScope(_ surface: ActionSurface) -> BannerScope {
        switch surface {
        case .menu: return .init(surface: .menu, tab: nil, hub: effectiveTargetHub)
        case .settings: return .init(surface: .settings, tab: settingsActiveTab, hub: effectiveChannelHub)
        }
    }

    func bannerOwner(surface: ActionSurface, op: String = "", hub: String = "", target: String = "") -> BannerOwner {
        .init(scope: bannerScope(surface), op: op, hub: hub, target: target)
    }

    private func discardOutOfScopeBanners() {
        if let banner = settingsBanner, banner.owner.scope != bannerScope(.settings) { settingsBanner = nil }
        if let banner = menuBanner, banner.owner.scope != bannerScope(.menu) { menuBanner = nil }
    }

    private var activeBannerSurface: ActionSurface {
        settingsVisible && settingsPanel?.isMiniaturized != true ? .settings : .menu
    }

    private func actionSurface(for operation: String) -> ActionSurface {
        if SettingsTab.affected(by: operation) != nil ||
            ["open_settings", "setup_save_hub", "paste_hub_invite", "set_launch_at_login"].contains(operation) { return .settings }
        return .menu
    }

    private func showStandaloneBanner(_ message: String, surface: ActionSurface, op: String, hub: String?) {
        let owner = bannerOwner(surface: surface, op: op, hub: hub ?? "")
        if op == "open_settings", let hub, hub != owner.scope.hub { return }
        updateActionBanner(message, owner: owner)
    }

    private func visibleBanner(_ banner: Banner?) -> String? {
        guard let banner, !hasInlineDiagnostic(banner.message, owner: banner.owner) else { return nil }
        return banner.message
    }

    private func hasInlineDiagnostic(_ message: String, owner: BannerOwner) -> Bool {
        let text = message.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return false }
        func matches(_ diagnostic: String?) -> Bool {
            diagnostic?.trimmingCharacters(in: .whitespacesAndNewlines) == text
        }
        func rowMatches(_ status: String?, _ message: String) -> Bool {
            guard let inline = status?.trimmingCharacters(in: .whitespacesAndNewlines) else { return false }
            return inline == message || inline.hasSuffix(" · \(message)")
        }
        func mountedLabel(_ id: String, in root: NSView?) -> NSTextField? {
            guard let root, let label: NSTextField = findView(in: root, id: id), !label.isHiddenOrHasHiddenAncestor else { return nil }
            return label
        }
        switch (owner.scope.surface, owner.scope.tab) {
        case (.settings, "channels"):
            guard SettingsInlineDiagnostic.channel(effectiveChannelHub).belongs(to: owner) else { return false }
            let inbox = channelsPresentation()
            let mounted = mountedChannelsSettings
            if settingsDeferredTabs.contains(.channels) {
                guard mounted?.hub == inbox.hub else { return false }
                let summary = mountedLabel("inbox_control_summary", in: mounted)
                if matches(summary?.stringValue) || matches(summary?.toolTip) || matches(mountedLabel("channel_inventory_error", in: mounted)?.stringValue) { return true }
            } else {
                let summary = inbox.statusSummary
                if matches(summary.text) || matches(summary.tooltip) || matches(inbox.inventoryDiagnostic) { return true }
            }
            guard let mounted, mounted.hub == inbox.hub else { return false }
            return mounted.channels.contains { matches(mountedLabel("settings_channel_detail:\($0.id)", in: mounted)?.stringValue) }
        case (.settings, "hubs"):
            let deferred = settingsDeferredTabs.contains(.hubs)
            func rendered(_ id: String, _ projected: @autoclosure () -> String?) -> String? {
                deferred ? mountedLabel(id, in: settingsPanel?.contentView)?.stringValue : projected()
            }
            func actionMatches(_ id: String, _ diagnostic: HubInlineError?) -> Bool {
                if deferred {
                    guard let label = mountedLabel(id, in: settingsPanel?.contentView) as? HubDiagnosticLabel else { return false }
                    return label.diagnosticOwner == owner && matches(label.stringValue)
                }
                return diagnostic?.owner == owner && matches(diagnostic?.message)
            }
            if actionMatches("host_hub_error", hostError) ||
                (deferred || hubForm.isOpen) && actionMatches("add_hub_error", hubForm.error) { return true }
            guard deferred || !hubForm.isOpen else { return false }
            return resolvedSettingsHubs.contains { row in
                SettingsInlineDiagnostic.hubRow(row.name).belongs(to: owner) &&
                    rowMatches(rendered("settings_hub_status:\(row.name)", row.settingsRowSubtitle), text)
            }
        case (.menu, nil):
            let normalized = menuDiagnostic(text)
            if owner.hub.isEmpty { return hasVisibleDrawerStatus { rowMatches($0, normalized) } }
            let id = NSUserInterfaceItemIdentifier("drawer:\(owner.hub)")
            guard let item = cardMenu.items.first(where: { $0.view?.identifier == id }),
                  !item.isHidden, let drawer = item.view else { return false }
            return drawer.subviews.contains { view in
                guard let label = view as? NSTextField, !label.isHiddenOrHasHiddenAncestor else { return false }
                return rowMatches(label.stringValue, normalized)
            }
        default: return false
        }
    }

    func updateActionBanner(_ message: String?, owner: BannerOwner, advisory: Bool = false) {
        let origin = owner.scope.surface
        guard owner.scope == bannerScope(origin) else { return }
        let surface: ActionSurface = advisory && !settingsVisible ? .menu : origin
        let destination = surface == origin ? owner : bannerOwner(surface: surface, op: owner.op, hub: owner.hub, target: owner.target)
        if surface != origin, !owner.hub.isEmpty, owner.hub != destination.scope.hub { return }
        // Keep the receipt separate from the current owner: a projection or drawer
        // toggle can move the same diagnostic between inline and banner presentation.
        if let message {
            let banner = Banner(message: message, owner: destination)
            switch surface {
            case .settings: settingsBanner = banner
            case .menu: menuBanner = banner
            }
        } else {
            if settingsBanner?.owner == owner { settingsBanner = nil }
            let menuOwner = bannerOwner(surface: .menu, op: owner.op, hub: owner.hub, target: owner.target)
            if menuBanner?.owner == menuOwner { menuBanner = nil }
        }
    }
    var settingsFieldControls: [String: NSTextField] = [:]
    static let channelResetOps = ["channel_cancel_pair", "channel_unpair", "disconnect_human_channel"]
    static let channelSaveOps = ["channel_save", "save_hub_service"]
    static let channelControlOps = channelResetOps + channelSaveOps + ["channel_pair", "channel_test", "channel_toggle"]
    static let hubOrderOps = ["setup_reorder_hub", "setup_set_default_hub"]
    private static let hubSignInActions = ["login", "switch_account"]
    private static let trackedOps = channelControlOps + hubOrderOps + ["set_host_hub", "human_inbox_update", "unlisten_all", "setup_apply", "setup_remove_app", "setup_remove_hub", "set_scope", "set_auto_listen", "unlisten_session", "set_listen_mode", "rename_session", "hub_action", "setup_toggle_hub", "set_launch_at_login", "setup_disconnect_all", "listen_session", "setup_save_hub", "paste_hub_invite"]
    private lazy var receiptTimeout: TimeInterval = {
        if headless, let raw = ProcessInfo.processInfo.environment["CITO_UI_RECEIPT_TIMEOUT"],
           let seconds = TimeInterval(raw), seconds.isFinite, seconds > 0 { return seconds }
        return 120
    }()

    private var receiptTimers: [String: Timer] = [:]

    private func awaitsReceipt(_ request: String) -> Bool {
        pendingControls[request] != nil || pendingComposer?.requestId == request ||
            latestDirectoryActionRequestId == request || pendingBulkActivityRequest == request || pendingMessageCopy?.requestId == request ||
            hubForm.pendingSave?.requestId == request || hostPort.submission?.requestId == request ||
            hubInvite.requestId == request || hubForm.parseRequest == request
    }

    private func scheduleReceiptExpiry(request: String, operation: String) {
        receiptTimers.removeValue(forKey: request)?.invalidate()
        let timer = Timer(timeInterval: receiptTimeout, repeats: false) { [weak self] _ in
            guard let self else { return }
            self.receiptTimers.removeValue(forKey: request)
            guard self.awaitsReceipt(request) else { return }
            let frame = ReceiptEnvelope(op: "error", request_id: request, source_op: operation,
                error: "No confirmation was received. Refresh before retrying.")
            self.receive(frame) { nil }
        }
        receiptTimers[request] = timer
        RunLoop.main.add(timer, forMode: .common)
        RunLoop.main.add(timer, forMode: .eventTracking)
    }
    struct PendingControl {
        struct ChannelSave {
            let scope: String
            let values: [String: String]
        }

        let op: String, hub: String, target: String
        let appCheck: Bool
        let bannerOwner: BannerOwner
        let channelEditor: String?
        // A superseded save still owns its control receipt, but cannot reconcile drafts.
        var channelSave: ChannelSave?
        var channelReset: (hub: Bool, user: Bool, submitted: ChannelUiState)?
    }
    var pendingControls: [String: PendingControl] = [:]
    func isPending(_ op: String, hub: String = "", target: String = "") -> Bool {
        pendingControls.values.contains { $0.op == op && $0.hub == hub && $0.target == target }
    }
    func hubSignInPending(_ hub: String) -> Bool {
        pendingControls.values.contains {
            $0.op == "hub_action" && $0.hub == hub && Self.hubSignInActions.contains($0.bannerOwner.target)
        }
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
            cardMenu.cancelTracking()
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
        // Status-menu tracking can reclaim key focus as it finishes closing.
        DispatchQueue.main.async { [weak self] in
            guard let self,
                  (window === self.settingsPanel && self.settingsVisible) ||
                  (window === self.directoryPanel && self.directoryVisible) else { return }
            orderFront()
        }
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        guard sender === settingsPanel || sender === directoryPanel else { return true }
        sender.makeFirstResponder(nil)
        if sender === settingsPanel { closeSettingsPanel() }
        else { closeDirectoryPanel() }
        return false
    }

    func allowPanelKey(_ key: String, in window: NSWindow?) -> Bool {
        guard let window, (window.firstResponder as? NSTextInputClient)?.hasMarkedText() == true else { return true }
        switch key {
        case "command-3" where window !== settingsPanel: return false
        case "command-w", "command-comma", "command-k", "command-1", "command-2", "command-3":
            return window.makeFirstResponder(nil)
        default: return false
        }
    }

    func handleTextEditShortcut(_ key: String, in window: NSWindow?) -> Bool {
        guard let editor = window?.firstResponder as? NSTextView else { return false }
        let field = editor.delegate as? NSTextField
        guard headless || (menuOpen && field != nil && field === renameField && field?.enclosingMenuItem?.menu === cardMenu) else { return false }
        let key = key.lowercased()
        guard !editor.hasMarkedText(), editor.isEditable || (editor.isSelectable && ["command-a", "command-c"].contains(key)) else { return false }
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

    @objc func preferredScrollerStyleDidChange(_ notification: Notification) {
        DispatchQueue.main.async { [weak self] in
            self?.rebuildSettingsPanel(preservingEditor: true, scrollerStyle: self?.testScrollerStyleOverride ?? NSScroller.preferredScrollerStyle)
            self?.rebuild(preservingEditor: true)
        }
    }

    func start() {
        ensureEditMainMenu()
        if !headless {
            NotificationCenter.default.addObserver(self, selector: #selector(preferredScrollerStyleDidChange(_:)),
                name: NSScroller.preferredScrollerStyleDidChangeNotification, object: nil)
        }
        signal(SIGPIPE, SIG_IGN)
        cardMenu.autoenablesItems = false
        cardMenu.delegate = self
        settingsKeyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self = self else { return event }
            let window = event.window ?? NSApp.keyWindow
            if window?.sheetParent === self.settingsPanel && window?.sheetParent != nil { return event }
            let onPanelKey: ((String) -> Void)?
            if self.directoryVisible && window === self.directoryPanel { onPanelKey = self.handleDirectoryKey }
            else if self.settingsVisible && window === self.settingsPanel { onPanelKey = self.handleSettingsKey }
            else { onPanelKey = nil }
            if let key = panelShortcutKey(event, includingNative: self.headless || onPanelKey == nil) {
                if let onPanelKey { onPanelKey(key); return nil }
                if self.handleTextEditShortcut(key, in: window) { return nil }
                if key == "command-comma" { self.openSettingsShortcut(); return nil }
                if key == "command-k" { self.openDirectoryShortcut(); return nil }
                return event
            }
            // AppKit can match punctuation key equivalents with an extra Shift.
            // Do not let a rejected window shortcut fall through to the application menu.
            if event.modifierFlags.contains(.command), let character = panelShortcutCharacter(event),
               [",", "k"].contains(character) || (self.headless && character == "w") { return nil }
            // Text Services owns navigation and commit keys while the field editor is active.
            guard let onPanelKey, !(window?.firstResponder is NSTextView),
                  let key = [53:"escape",126:"up",125:"down",36:"return",76:"return",51:"delete",117:"delete"][event.keyCode] else { return event }
            if key == "delete" && event.isARepeat { return nil }
            if key == "return" && window === self.settingsPanel && event.isARepeat { return nil }
            onPanelKey(key == "return" && event.modifierFlags.contains(.shift) ? "shift-return" : key)
            return nil
        }
        MenuControl.tracksPhysicalPointer = !headless
        feedback.didExpire = { [weak self] actions in
            var tabs: Set<SettingsTab> = []
            if actions.contains(.appCheck) { tabs.insert(.apps) }
            if !actions.isDisjoint(with: [.hostPort, .invite]) { tabs.insert(.hubs) }
            if !actions.isDisjoint(with: [.channelPair, .channelSave]) { tabs.insert(.channels) }
            if !tabs.isEmpty { self?.rebuildSettingsPanel(preservingEditor: true, tabs: tabs) }
        }
        if headless { headlessStatusButton = NSButton(frame: .zero) }
        else {
            status = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
            status?.menu = cardMenu
        }
        updateStatusItem()
        startNDJSONReader(
            fd: STDIN_FILENO,
            onLine: { companion, line in companion.receive(line) },
            onEOF: { companion in companion.finishAfterDaemonEOF() }
        )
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
        guard !view.isHidden else { return nil }
        if view.identifier?.rawValue == id, let match = view as? T { return match }
        if let table = view as? NSTableView {
            for row in 0..<min(table.numberOfRows, 100) {
                if let cell = table.view(atColumn: 0, row: row, makeIfNecessary: true),
                   let match = findView(in: cell, id: id, as: type) { return match }
            }
            return nil
        }
        if let track = view as? SegmentedPillStrip,
           let control = track.subviews.first(where: { !$0.isHidden && $0.identifier?.rawValue == id }) as? T {
            return control
        }
        let children = (view as? NSScrollView)?.documentView.map { [$0] } ?? view.subviews
        return children.lazy.compactMap { self.findView(in: $0, id: id, as: type) }.first
    }
    func resolvedDefaultHub(requireEnabled: Bool = false, requireConnected: Bool = false) -> String? {
        if hubs.contains(where: \.hasDefaultMarker) {
            return hubs.first(where: {
                $0.is_default == true &&
                (!requireEnabled || $0.enabled != false) &&
                (!requireConnected || $0.status == "connected")
            })?.name
        }
        return settings?.hubs.first(where: {
            $0.is_default &&
            (!requireEnabled || $0.enabled) &&
            (!requireConnected || $0.status == "connected")
        }).flatMap { item in
            (!requireConnected || hubs.contains(where: { $0.name == item.name })) ? item.name : nil
        }
    }
    func refreshChannelSettingsIfNeeded() {
        let target = effectiveChannelHub
        guard settingsVisible, settingsActiveTab == "channels", !target.isEmpty,
              settingsChannels.subscribedHub != target else { return }
        settingsChannels.subscribedHub = target
        emit(["op": "open_settings", "hub": target], userInitiated: false)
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
        return settingsChannels.errors[target] != value.channel_inventory_error ||
            (value.channels.map { settingsChannels.inventory[target] != $0 } ?? false)
    }

    private func updateActivity(_ frame: Frame) -> Bool {
        let hub = frame.activity_hub ?? ""
        let query = frame.activity_query ?? ""
        guard let items = frame.activity, hub == directoryHub else { return false }
        // Production frames must own the current Activity slice. Older frames
        // without the Hub coordinate can only supply the all-Hubs projection.
        if frame.activity_hub != nil {
            guard frame.activity_filter == activityFilter,
                  query == (directoryMode == "activity" ? directoryQuery : "") else { return false }
        }
        let total = frame.activity_total
        let unread = frame.activity_unread_count ?? 0
        let changed = activityAllItems != items || activityTotal != total || activityUnreadCount != unread ||
            serverActivityHub != hub || serverActivityFilter != frame.activity_filter || serverActivityQuery != query ||
            (activitySnapshot == nil) != (frame.activity_snapshot == nil)
        (activityAllItems, activityTotal, activityUnreadCount, serverActivityHub, serverActivityFilter, serverActivityQuery, activitySnapshot) =
            (items, total, unread, hub, frame.activity_filter, query, frame.activity_snapshot)
        return changed
    }

    private func takeControlReceipt(_ frame: ReceiptEnvelope, projectionUnavailable: Bool = false) -> PendingControl? {
        // A usable pair code supplies instructions; settings carries the final receipt.
        guard frame.op != "pair_code" || frame.authority_changed == true || projectionUnavailable,
              let request = frame.request_id, let pending = pendingControls[request] else { return nil }
        let operation = frame.operation ?? ""
        let isChannel = Self.channelControlOps.contains(pending.op)
        if pending.op == "hub_action" {
            // A full state receipt's Hub is the default, not the action target.
            // Only the correlated terminal receipt (or its timeout) retires the action.
            guard frame.failed || frame.ok == true || frame.committed == true else { return nil }
        }
        if isChannel {
            let impliedOp = frame.op == "pair_code" ? "channel_pair" : frame.op == "channel_test_result" ? "channel_test" : ""
            let observedOp = operation.isEmpty ? impliedOp : operation
            guard frame.hub == nil || frame.hub == pending.hub,
                  frame.channel_id == nil || frame.channel_id == pending.target,
                  frame.channel == nil || frame.channel == pending.target,
                  observedOp == pending.op || (observedOp.isEmpty && (frame.op == "settings" || frame.failed)) else { return nil }
        } else {
            // Clipboard joins use setup_save_hub internally and older daemons
            // can report that operation name on the terminal receipt.
            let clipboardJoin = request == hubInvite.requestId && pending.op == "paste_hub_invite" && operation == "setup_save_hub"
            guard frame.op != "channel_test_result", frame.op != "pair_code",
                  operation == pending.op || clipboardJoin || (operation.isEmpty && frame.failed) ||
                  (frame.op == "settings" && operation.isEmpty && request == hostPort.submission?.requestId) else { return nil }
        }
        return pendingControls.removeValue(forKey: request)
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
        guard frame.authority_changed != true, frame.op != "error", frame.ok == true || frame.committed == true else { return }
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

    @discardableResult
    private func settleDirectoryActionSuccess(_ frame: ReceiptEnvelope) -> Bool {
        guard let request = frame.request_id, request == latestDirectoryActionRequestId,
              frame.ok != false, frame.error == nil else { return false }
        latestDirectoryActionRequestId = nil
        clearDirectoryActionError()
        if let warning = frame.warning, !warning.isEmpty {
            directoryActionWarning = warning
            updateDirectoryWarnings()
        }
        return true
    }

    @discardableResult
    private func settleReceiptOnly(_ frame: ReceiptEnvelope, pending: PendingControl?, projectionUnavailable: Bool = false) -> Bool {
        guard let request = frame.request_id else { return false }
        let failed = frame.failed
        let message = frame.warning ?? frame.error ?? (projectionUnavailable ? "The reply could not be displayed. Refresh before retrying." : nil)
        if request == pendingMessageCopy?.requestId {
            showMessageCopyError(message ?? "Message retrieval failed.")
            return true
        }
        if request == latestDirectoryActionRequestId {
            if !settleDirectoryActionSuccess(frame) {
                latestDirectoryActionRequestId = nil
                directoryActionError = message
                directoryActionErrorSourceOp = frame.operation
                updateDirectoryWarnings()
            }
            return true
        }
        if let submission = pendingComposer, request == submission.requestId {
            pendingComposer = nil
            if failed { showComposerFailure(message, for: submission) }
            else if frame.ok == true, ownsComposerDraft(submission) {
                if composerDraftText == submission.text { closeComposer() }
                else { composerDraftIdempotencyKey = UUID().uuidString }
            }
            if !failed, let message { showComposerDirectoryNotice(message) }
            return true
        }
        var settled = pending != nil
        var routedToForm = false
        let operation = frame.operation ?? pending?.op ?? ""
        let pendingOwner = pending?.bannerOwner
        if let pending = hubForm.pendingSave, request == pending.requestId,
           operation.isEmpty || ["setup_save_hub", "paste_hub_invite"].contains(operation) {
            if failed { hubForm.failSave(message ?? "Hub save failed.", owner: pendingOwner); routedToForm = true }
            else if frame.authority_changed != true && (frame.committed == true || frame.ok == true) {
                finishHubSave(pending, savedName: frame.hub)
            } else { hubForm.pendingSave = nil }
            settled = true
        }
        if request == hubForm.parseRequest && (operation.isEmpty || operation == "paste_hub_invite") {
            hubForm.parseRequest = ""; settled = true
            if failed || projectionUnavailable {
                hubForm.error = .init(message ?? "Hub invite could not be parsed.")
                routedToForm = true
            }
        }
        if hubInvite.requestId != nil && request == hubInvite.requestId && (operation.isEmpty || ["setup_save_hub", "paste_hub_invite"].contains(operation)) {
            hubInvite.requestId = nil; settled = true
        }
        if request == hostPort.submission?.requestId && (operation.isEmpty || operation == "set_host_hub") {
            hostPort.submission = nil; settled = true
            if failed {
                hostPort.error = .init(message ?? "Port update failed.", owner: pendingOwner)
                routedToForm = true
            }
        }
        if settled && !routedToForm && (operation != "channel_test" || projectionUnavailable) {
            if let pending {
                if let message, !message.isEmpty { updateActionBanner(message, owner: pending.bannerOwner, advisory: !failed) }
                else if !failed && (frame.ok == true || frame.committed == true) { updateActionBanner(nil, owner: pending.bannerOwner) }
            } else if let message, !message.isEmpty {
                updateActionBanner(message, owner: bannerOwner(surface: .settings, op: operation))
            }
        }
        return settled
    }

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

    func receive(_ data: Data) {
        if handleHeadlessTestCommand(data) || testPanelFocus(data) { return }
        do { try Frame.read(data, receive: receive) }
        catch { diagnostic("invalid frame envelope") }
    }

    private func receive(_ envelope: ReceiptEnvelope, decodeProjection: () -> Frame?) {
        let previousSettings = settingsPanel == nil ? nil : settingsPresentation()
        let pendingReceipt = envelope.request_id.flatMap { pendingControls[$0] }
        var matched = takeControlReceipt(envelope)
        let projection = decodeProjection()
        if projection == nil, matched == nil { matched = takeControlReceipt(envelope, projectionUnavailable: true) }
        if let request = envelope.request_id, request == pendingBulkActivityRequest,
           envelope.failed || envelope.ok == true || envelope.committed == true {
            pendingBulkActivityRequest = nil
        }
        if let matched, matched.appCheck, matched.op == "setup_apply", envelope.ok == true,
           envelope.authority_changed != true, envelope.warning == nil,
           projection?.settings?.apps.contains(where: { $0.id == matched.target && $0.hasCleanInspection }) == true {
            feedback.set(.init(.appCheck, matched.target), until: Date().addingTimeInterval(1.5))
        }
        let projectedSave = matched.flatMap { pending in
            projection.flatMap { pending.channelSave == nil ? nil : channelSaveProjection($0, for: pending) }
        }
        if let matched { applyControlReceipt(envelope, pending: matched, hasSaveProjection: projectedSave != nil) }
        var revealHubError = false
        var revealPairingChannel: String?
        defer {
            if let request = envelope.request_id, receiptTimers[request] != nil, !awaitsReceipt(request) {
                receiptTimers.removeValue(forKey: request)?.invalidate()
            }
            refreshChannelSettingsIfNeeded()
            if let previousSettings {
                let current = settingsPresentation()
                let tabs = current.changedTabs(from: previousSettings)
                if !tabs.isEmpty || current.banner != previousSettings.banner || current.launchAtLogin != previousSettings.launchAtLogin {
                    let closedForm = previousSettings.hubForm.isOpen && !current.hubForm.isOpen && settingsActiveTab == "hubs"
                    // Legacy form errors without a submission still reveal the full layout.
                    let editor = settingsPanel?.firstResponder as? NSTextView
                    let field = editor?.delegate as? NSTextField
                    let revealLegacyHubError = revealHubError && previousSettings.hubForm.pendingSave == nil &&
                        settingsActiveTab == "hubs" && field?.identifier?.rawValue.hasPrefix("settings_hub_") == true &&
                        editor?.hasMarkedText() != true
                    if previousSettings.hostPort.pending && !current.hostPort.pending && (current.host?.error != nil || current.hostPort.error != nil) {
                        refreshMountedHostPortFeedback()
                    }
                    rebuildSettingsPanel(preservingEditor: !closedForm && !revealLegacyHubError,
                        revealAddHub: revealHubError, revealChannel: revealPairingChannel, revealPairing: revealPairingChannel != nil,
                        syncFields: false, tabs: tabs)
                }
            }
        }
        guard let frame = projection else {
            if settleReceiptOnly(envelope, pending: matched, projectionUnavailable: true) {
                rebuild(preservingEditor: true)
                refreshDirectoryViews()
            } else if envelope.failed, envelope.request_id == nil, let error = envelope.error, !error.isEmpty {
                showStandaloneBanner(error, surface: activeBannerSurface, op: envelope.operation ?? "", hub: envelope.hub)
                rebuild(preservingEditor: true)
            }
            return
        }
        if frame.op == "reopen_ui" {
            _ = applicationShouldHandleReopen(NSApp, hasVisibleWindows: false)
            return
        }
        if frame.op == "hub_invite" {
            guard !hubForm.parseRequest.isEmpty, frame.request_id == hubForm.parseRequest, let cfg = frame.config else { return }
            hubForm.parseRequest=""
            if hubForm.isInviteDraft {
                hubForm.error=nil
                hubForm.url=cfg.url ?? ""; hubForm.name=cfg.name ?? ""
                hubForm.proposedName = cfg.resolved_name
                hubForm.auth=cfg.authMode ?? cfg.auth_mode ?? "none"
                hubForm.authExplicit = cfg.authMode != nil || cfg.auth_mode != nil
                hubForm.token=cfg.token ?? ""; hubForm.user=cfg.user ?? ""
                hubForm.issuer=cfg.issuer ?? cfg.oidcIssuer ?? ""
                hubForm.clientId=cfg.clientId ?? cfg.client_id ?? cfg.oidcClientId ?? ""
                hubForm.redirectPort=(cfg.redirect_port ?? cfg.redirectPort ?? cfg.oidcRedirectPort)?.text ?? ""
                if hubForm.hasOIDCDraft { hubForm.oidcManualExpanded = true }
                rebuildSettingsPanel(revealAddHub: true, syncFields: false)
            } else {
                hubForm.proposedName = cfg.resolved_name
                settingsFieldControls["settings_hub_name"]?.placeholderString = hubNamePlaceholder
            }
            return
        }
        // Receipt-only settlements never project settings or results from an
        // obsolete authority. They still own the matching request's pending UI.
        if (frame.op == "settings" && frame.settings == nil) ||
           (frame.authority_changed == true && ["settings", "pair_code", "channel_test_result"].contains(frame.op)) {
            let hubSaveRequest = hubForm.pendingSave?.requestId
            let settled = settleReceiptOnly(envelope, pending: matched)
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
                rebuild(preservingEditor: true)
                refreshDirectoryViews()
            }
        }
        let receiptHub = frame.hub ?? matched?.hub
        let settledControl = matched != nil
        let previousMenuBanner = menuBannerError
        let previousSettingsBanner = settingsBannerError
        let receiptOwner = settledControl ? pendingReceipt?.bannerOwner : nil
        if let receiptOwner, receiptOwner.op != "channel_test", frame.ok != false, frame.op != "error",
           frame.ok == true || frame.committed == true {
            let warning = frame.warning.flatMap { $0.isEmpty ? nil : $0 }
            updateActionBanner(warning, owner: receiptOwner, advisory: warning != nil)
        }
        let showStateBanner = {
            if frame.request_id == nil, frame.ok != false, let message = frame.error ?? frame.warning, !message.isEmpty {
                self.updateActionBanner(message, owner: self.bannerOwner(surface: self.activeBannerSurface, op: "state"))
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
        let actionFailure = (frame.op == "error" || frame.ok == false) && directoryActionOps.contains(frame.source_op ?? "")
        if actionFailure, let requestId = frame.request_id, !requestId.isEmpty,
           requestId != latestDirectoryActionRequestId {
            if requestId == pendingMessageCopy?.requestId { pendingMessageCopy = nil }
            return
        }
        if frame.op == "activity_message" {
            guard let pending = pendingMessageCopy, frame.request_id == pending.requestId else { return }
            guard let message = frame.message, frame.error == nil, frame.ok != false else {
                showMessageCopyError(frame.error ?? "Message retrieval failed.")
                return
            }
            if frame.request_id == latestDirectoryActionRequestId { clearDirectoryActionError() }
            let index = directoryMode == "activity" ? activityFilteredItems.firstIndex { $0.hub == pending.hub && $0.signal_id == pending.signalId } : nil
            let cell = index.flatMap { directoryTableView?.view(atColumn:0,row:$0,makeIfNecessary:false) as? DirectoryPeerCellView }
            let sameItem = cell?.activityItem?.hub == pending.hub && cell?.activityItem?.signal_id == pending.signalId
            copyText(message, control: sameItem ? cell?.copyControl : nil,
                     key: .init(.activityCopy, "\(pending.hub):\(pending.signalId)"))
            return
        }
        if frame.op == "error", let pending = pendingMessageCopy, frame.request_id == pending.requestId {
            showMessageCopyError(frame.error ?? "Message retrieval failed."); return
        }
        if frame.op == "composer_result" {
            guard let pending = pendingComposer, frame.request_id == pending.requestId else { return }
            pendingComposer = nil
            if frame.ok == true {
                if ownsComposerDraft(pending) {
                    if composerDraftText == pending.text { closeComposer() }
                    else {
                        composerDraftIdempotencyKey = UUID().uuidString
                        composerSendButton?.copied("✓ Sent")
                    }
                }
            } else {
                showComposerFailure(frame.error, for: pending)
            }
            if let warning = frame.warning, !warning.isEmpty {
                showComposerDirectoryNotice(warning)
            }
            return
        }
        let activityPresenceChanged = frame.activity_has_any.map { $0 != activityHasAny } ?? false
        var hostErrorOwner: BannerOwner?
        if frame.op == "settings", let value = nextSettings, frame.ok == false {
            // A matching projection can represent this receipt, but an older
            // host notice with the same text cannot claim a sibling's error.
            if let owner = receiptOwner, owner.op == "set_host_hub",
               let message = (frame.error ?? frame.warning)?.trimmingCharacters(in: .whitespacesAndNewlines),
               !message.isEmpty, message == value.host_hub.error?.trimmingCharacters(in: .whitespacesAndNewlines) {
                hostErrorOwner = owner
            }
            acceptSettings(value, hub: settingsHubHint, sourceOp: frame.source_op, hostErrorOwner: hostErrorOwner)
        }
        if frame.op == "error" || (frame.ok == false && frame.op != "channel_test_result") {
            let sourceOp = frame.source_op ?? frame.action ?? (settledControl ? pendingReceipt?.op : nil) ?? ""
            let clipboardJoin = hubInvite.requestId != nil && frame.request_id == hubInvite.requestId
            if sourceOp == "paste_hub_invite", let request = frame.request_id {
                guard clipboardJoin || (!hubForm.parseRequest.isEmpty && request == hubForm.parseRequest) ||
                      (hubForm.pendingSave != nil && request == hubForm.pendingSave?.requestId) else { return }
                if !hubForm.parseRequest.isEmpty && request == hubForm.parseRequest {
                    hubForm.parseRequest = ""
                    if hubForm.isInviteDraft {
                        hubForm.error = .init(frame.error ?? "Hub invite could not be parsed.")
                        revealHubError = true
                    }
                    return
                }
            }
            // A command may emit both its result and a trailing generic error.
            // Neither can settle a retry or overwrite its feedback.
            if sourceOp == "send_signal",
               (pendingComposer == nil || frame.request_id != pendingComposer?.requestId) { return }
            if sourceOp == "set_host_hub", let requestId = frame.request_id,
               requestId != hostPort.submission?.requestId && !settledControl { return }
            let isAddHubOp = ["setup_save_hub", "paste_hub_invite"].contains(sourceOp) || (hubForm.pendingSave != nil && frame.request_id == hubForm.pendingSave?.requestId)
            if sourceOp == "setup_save_hub", let requestId = frame.request_id,
               requestId != hubForm.pendingSave?.requestId && !clipboardJoin { return }
            // Only the matching save result owns an active form submission.
            // Untagged invite/transport failures remain visible in the settings banner.
            let isAddHubError: Bool
            if let pending = hubForm.pendingSave {
                isAddHubError = isAddHubOp && frame.request_id == pending.requestId
            } else {
                isAddHubError = hubForm.isOpen && isAddHubOp && !clipboardJoin && sourceOp != "paste_hub_invite"
            }
            let error = frame.error ?? frame.warning ?? ""
            let isPortFailure = (sourceOp == "set_host_hub" || sourceOp.isEmpty) &&
                hostPort.submission != nil && frame.request_id == hostPort.submission?.requestId
            if isPortFailure {
                hostPort.submission = nil
                if hostErrorOwner == nil {
                    hostPort.error = .init(error.isEmpty ? "Port update failed." : error, owner: receiptOwner)
                }
            }
            if clipboardJoin || frame.request_id == nil && (sourceOp.isEmpty || sourceOp == "paste_hub_invite") {
                if let id = hubInvite.requestId, frame.request_id == nil {
                    pendingControls.removeValue(forKey: id)
                    receiptTimers.removeValue(forKey: id)?.invalidate()
                }
                hubInvite.requestId = nil
                feedback.expire(.init(.invite))
            }
            if isAddHubError { hubForm.failSave(error.isEmpty ? "Hub save failed." : error, owner: receiptOwner) }
            let composerSubmission = pendingComposer.flatMap { submission in
                (sourceOp.isEmpty || sourceOp == "send_signal") && frame.request_id == submission.requestId ? submission : nil
            }
            if let composerSubmission {
                pendingComposer = nil
                if !error.isEmpty { showComposerFailure(error, for: composerSubmission) }
            } else if error.isEmpty || isAddHubError || isPortFailure { }
            else if ["query_directory", "open_directory", "directory"].contains(sourceOp) || (frame.op == "directory" && sourceOp.isEmpty) {
                if frame.request_id == nil || frame.request_id == directoryRequestId { directoryQueryError = error; updateDirectoryWarnings() }
            }
            else if directoryActionOps.contains(sourceOp) {
                if frame.request_id == latestDirectoryActionRequestId { latestDirectoryActionRequestId = nil }
                directoryActionError = error; directoryActionErrorSourceOp = sourceOp; updateDirectoryWarnings()
            }
            else if sourceOp == "channel_test" { }
            else if let receiptOwner { updateActionBanner(error, owner: receiptOwner) }
            else if frame.request_id == nil || !Self.trackedOps.contains(sourceOp) {
                let surface: ActionSurface = clipboardJoin || sourceOp == "paste_hub_invite" ? .settings : activeBannerSurface
                showStandaloneBanner(error, surface: surface, op: sourceOp, hub: frame.hub)
            }
            diagnostic("error \(error)")
            rebuild(preservingEditor: true)
            revealHubError = isAddHubError
            return
        }
        // State receipts still pass through normal failure and Directory action
        // correlation above; only successful commits may omit their projection.
        if frame.op == "state", frame.ok == true, frame.committed == true,
           frame.request_id != nil, frame.hubs == nil || frame.listeners == nil {
            settleReceiptOnly(envelope, pending: matched)
            rebuild(preservingEditor: true)
            refreshDirectoryViews()
            return
        }
        if ["state", "directory"].contains(frame.op) { settleDirectoryActionSuccess(envelope) }
        if frame.op == "settings", let value = nextSettings {
            let hubSaveSucceeded = frame.ok == true && ["setup_save_hub", "paste_hub_invite"].contains(frame.source_op ?? "")
            if hubInvite.requestId != nil && frame.request_id == hubInvite.requestId && hubSaveSucceeded {
                hubInvite.requestId = nil
                feedback.set(.init(.invite), until: Date().addingTimeInterval(1.2))
            }
            acceptSettings(value, hub: settingsHubHint, channelSave: settledControl ? projectedSave : nil, savedRequest: frame.request_id, sourceOp: frame.source_op, confirmHubSave: hubSaveSucceeded, savedHub: frame.hub)
            if receiptOwner == nil, let warning = frame.warning, !warning.isEmpty, frame.source_op != "channel_test",
               frame.request_id == nil || !Self.trackedOps.contains(frame.source_op ?? "") {
                showStandaloneBanner(warning, surface: .settings, op: frame.source_op ?? "settings", hub: frame.hub)
            }
            if matched?.op == "hub_action" || menuBannerError != previousMenuBanner { rebuild(preservingEditor: true) }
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
            settingsChannels.editors[key, default: ChannelUiState()].testResult = (ok: frame.ok == true, detail: frame.detail ?? frame.error ?? (frame.ok == true ? "Test sent" : "Test failed"))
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
            let r = (frame.my_remote_listeners ?? []).filter { $0.harness != "human" }
            // Only state carries the unfiltered network count; Directory replies are query-scoped.
            let onlineCount = frame.directory_online_count ?? networkOnlineCount
            let directoryRemoteChanged = r != myRemote || onlineCount != networkOnlineCount
            let nextUnread = frame.unread_count ?? unreadCount
            let previouslyShowHub = showDirectoryRowHub
            let previouslyMultiHub = enabledDirectoryHubs.count > 1
            let directoryMembershipChanged = h != hubs || l != listeners
            hubs = h
            showStateBanner()
            if !directoryHub.isEmpty && !enabledDirectoryHubs.contains(directoryHub) { directoryHub = "" }
            if previouslyShowHub != showDirectoryRowHub { directoryDirty = true }
            if previouslyMultiHub != (enabledDirectoryHubs.count > 1) {
                lastDirectoryFacetSignature = nil
                updateComposerTargetPresentation()
            }
            let activityProjectionChanged = updateActivity(frame)
            let activityChanged = activityPresenceChanged || nextUnread != unreadCount || activityProjectionChanged
            unreadCount = nextUnread
            let nextHarnesses = frame.harnesses ?? harnesses
            let harnessesChanged = nextHarnesses != harnesses
            if harnessesChanged { harnesses = nextHarnesses; directoryDirty = true }
            // An unchanged save acknowledgement still needs to refresh the settings feedback.
            let settingsChanged = nextSettings.map { $0 != settings } ?? false
            let inventoryChanged = nextSettings.map { channelInventoryChanged($0, hub: settingsHubHint) } ?? false
            let settingsReceipt = (hostPort.pending && frame.request_id == hostPort.submission?.requestId) || (settledControl && projectedSave != nil)
            let surfaceChanged = !hasRenderedState || settledControl || discoveryChanged || harnessesChanged || settingsChanged ||
                settingsReceipt || menuBannerError != previousMenuBanner || settingsBannerError != previousSettingsBanner || activityChanged || directoryMembershipChanged ||
                a != available || directoryRemoteChanged
            if surfaceChanged {
                listeners = l; available = a; myRemote = r; networkOnlineCount = onlineCount
            }
            if (settingsChanged || inventoryChanged || settingsReceipt), let value = nextSettings ?? settings {
                acceptSettings(value, hub: settingsHubHint, channelSave: settledControl ? projectedSave : nil, savedRequest: frame.request_id, sourceOp: frame.source_op)
            }
            if surfaceChanged {
                hasRenderedState = true
                rebuild(preservingEditor: true)
                refreshDirectoryViews()
            } else { updateStatusItem() }
            // The daemon gates passive frames on its revision vector, which
            // includes every Hub's directory revision. The summaries alone
            // cannot distinguish an invalidation, so conservatively requery.
            if directoryVisible && (directoryMembershipChanged || directoryRemoteChanged || frame.activity_hub != nil) {
                queryDirectory()
            }
            if !hasCheckedFirstLaunchOnboarding, let s = settings, !s.apps.isEmpty,
               !s.apps.contains(where: { $0.status == "checking" }) {
                hasCheckedFirstLaunchOnboarding = true
                if !headless && !s.apps.contains(where: { $0.isConfigured || $0.status == "error" }) {
                    let rawStateDir = ProcessInfo.processInfo.environment["CITO_STATE_DIR"] ?? (NSHomeDirectory() + "/.cito")
                    let expandedStateDir = rawStateDir.hasPrefix("~/")
                        ? (NSHomeDirectory() + "/" + String(rawStateDir.dropFirst(2)))
                        : (rawStateDir == "~" ? NSHomeDirectory() : rawStateDir)
                    let markerPath = expandedStateDir + "/onboarding-shown"
                    if !FileManager.default.fileExists(atPath: markerPath) {
                        pendingOnboardingMarker = markerPath
                        openSettingsPanel(tab: "apps")
                    }
                }
            }
            if headless { diagnostic("state hubs=\(h.count) listeners=\(l.count)" + (a.isEmpty ? "" : " available=\(a.count)")) }
        } else if frame.op == "directory", let peers = frame.peers {
            let hub = frame.hub ?? ""
            guard frame.request_id == directoryRequestId, hub == directoryHub,
                  frame.query == directoryQuery, frame.scope == directoryScopeFilter,
                  frame.harness == directoryHarnessFilter.wireHarness else { return }
            // Older receipts have no mode. Their reserved strings cannot identify a plugin.
            let mode = frame.harness_mode ?? (frame.harness == "all" || frame.harness == "human" ? frame.harness : "plugin")
            guard mode == directoryHarnessFilter.wireMode else { return }
            if let hasAny = frame.activity_has_any { activityHasAny = hasAny }
            let online = frame.online_count ?? peers.count
            let menuChanged = activityPresenceChanged || (frame.unread_count ?? unreadCount) != unreadCount
            let activityProjectionChanged = updateActivity(frame)
            let rowsChanged = menuChanged || activityProjectionChanged || (directoryMode == "directory" && (
                serverDirectoryQuery == nil || serverDirectoryQuery != directoryQuery ||
                serverDirectoryScope != directoryScopeFilter || serverDirectoryHarness != directoryHarnessFilter || serverDirectoryHub != hub ||
                directoryAllPeers != peers || directoryMatchedCount != (frame.matched_count ?? peers.count) ||
                scopedDirectoryOnlineCount != online))
            if directoryMode == "directory" {
                let warningsChanged = directoryQueryError != nil || (frame.warnings ?? directoryWarnings) != directoryWarnings
                directoryWarnings = frame.warnings ?? directoryWarnings
                directoryQueryError = nil
                directoryAllPeers = peers
                serverDirectoryQuery = directoryQuery
                serverDirectoryScope = directoryScopeFilter
                serverDirectoryHarness = directoryHarnessFilter
                serverDirectoryHub = hub
                directoryMatchedCount = frame.matched_count ?? peers.count
                scopedDirectoryOnlineCount = online
                if warningsChanged { updateDirectoryWarnings() }
            }
            if let u = frame.unread_count { unreadCount = u }
            if rowsChanged { refreshDirectoryViews() }
            if hasRenderedState && (menuChanged || settledControl) { rebuild(preservingEditor: true) }
            if headless { diagnostic("directory peers=\(peers.count) matched=\(directoryMatchedCount) online=\(scopedDirectoryOnlineCount)") }
        } else if frame.op == "state" {
            showStateBanner()
            if menuBannerError != previousMenuBanner { rebuild(preservingEditor: true) }
        }
    }

    func emit(_ action: [String: Any], userInitiated: Bool = true, appCheck: Bool = false, from origin: ActionSurface? = nil) {
        guard quitState == .running else { return }
        let operation = action["op"] as? String ?? ""
        if operation == "quit" { NSApp.terminate(nil); return }
        if operation == "hub_action", let hub = action["hub"] as? String,
           let intent = action["action"] as? String, Self.hubSignInActions.contains(intent), hubSignInPending(hub) { return }
        let surface = origin ?? actionSurface(for: operation)
        if userInitiated && surface == .menu && menuBanner?.owner.op == "" &&
            !["query_directory", "refresh_available", "close_settings", "close_directory"].contains(operation) {
            menuBannerError = nil; rebuild(preservingEditor: true)
        }
        var outgoing = action
        let isParsePreview = operation == "paste_hub_invite" && (action["parse_only"] as? Bool == true)
        let tracked = Self.trackedOps
        if tracked.contains(operation) || directoryActionOps.contains(operation) {
            outgoing["request_id"] = (action["request_id"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? UUID().uuidString
        }
        guard let data = try? JSONSerialization.data(withJSONObject: outgoing, options: [.sortedKeys]), data.count <= 1_048_576 else {
            let message = "This action is too large to send. Shorten the input and try again."
            if operation == "setup_save_hub" { hubForm.failSave(message) }
            else if operation == "set_host_hub" { hostPort.submission = nil; hostPort.error = .init(message) }
            else if operation == "paste_hub_invite" {
                if isParsePreview {
                    hubForm.parseRequest = ""
                    hubForm.error = .init(message)
                } else {
                    hubInvite.requestId = nil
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
            let hostTarget = action["auth_mode"] != nil ? "access" : (request == hostPort.submission?.requestId ? "port" : "sharing")
            let inboxTarget = action["paused"] != nil ? "paused" : (action["ack_on_delivery"] != nil ? "ack_on_delivery" : "scope")
            let controlTarget = operation == "set_host_hub" ? hostTarget : (operation == "human_inbox_update" ? inboxTarget : "")
            let target = channel ?? session ?? outgoing["harness"] as? String ?? controlTarget
            let bannerTarget = outgoing["listener_id"] as? String ?? outgoing["action"] as? String ?? target
            let owner = bannerOwner(surface: surface, op: operation, hub: hub, target: bannerTarget)
            let editor = channel.map { channelEditorKey(hub: hub, channel: $0) }
            var pending = PendingControl(op: operation, hub: hub, target: target, appCheck: appCheck, bannerOwner: owner, channelEditor: editor)
            if let key = editor {
                if operation == "channel_pair" {
                    var pairing = settingsChannels.editors[key]?.pairing ?? .init(origin: .requested(request))
                    pairing.origin = .requested(request)
                    settingsChannels.editors[key, default: ChannelUiState()].pairing = pairing
                }
                if operation == "channel_test" { settingsChannels.editors[key, default: ChannelUiState()].testResultIsLatest = false }
                if Self.channelSaveOps.contains(operation), let values = outgoing["values"] as? [String: Any] {
                    let scope = outgoing["scope"] as? String ?? (operation == "save_hub_service" ? "hub" : "user")
                    for old in Array(pendingControls.keys) where pendingControls[old].map({ $0.channelEditor == key && $0.channelSave?.scope == scope }) == true {
                        pendingControls[old]?.channelSave = nil
                    }
                    let submitted = values.compactMapValues { value in
                        (value as? String) ?? (value as? Bool).map(String.init)
                    }
                    pending.channelSave = .init(scope: scope, values: submitted)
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
        }
        if directoryActionOps.contains(operation), let request = outgoing["request_id"] as? String {
            // Full-message copy already owns this ID through its multipart buffer.
            if outgoing["ack_all"] as? Bool == true || outgoing["bulk"] as? Bool == true {
                guard pendingBulkActivityRequest == nil else { return }
                pendingBulkActivityRequest = request
            }
            latestDirectoryActionRequestId = request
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
               let root = settingsPanel?.contentView,
               let save: MenuControl = findView(in:root,id:"\(saveControl):\(id)") {
                // Pending feedback changes no fields; retain the editor's undo stack.
                save.setPending("Saving…")
            } else if settingsPanel != nil, hubMatchesMountedChannels(outgoing) { rebuildSettingsPanel(tabs: [.channels]) }
        }
        if (Self.hubOrderOps + ["set_host_hub", "hub_action", "setup_toggle_hub", "setup_remove_hub", "human_inbox_update", "unlisten_all", "setup_apply", "setup_remove_app", "listen_session"]).contains(operation) {
            rebuild(preservingEditor: true)
            if settingsPanel != nil, let tab = SettingsTab.affected(by: operation),
               tab != .channels || hubMatchesMountedChannels(outgoing) {
                rebuildSettingsPanel(preservingEditor: true, tabs: [tab])
            }
        }
        if operation == "open_settings", let hub = outgoing["hub"] as? String {
            settingsChannels.subscribedHub = hub
        }
        if let request = outgoing["request_id"] as? String,
           (tracked.contains(operation) && !isParsePreview) || directoryActionOps.contains(operation) || operation == "send_signal" {
            scheduleReceiptExpiry(request: request, operation: operation)
        }
        writeFrame(data + Data([10]))
    }
    func controlTextDidEndEditing(_ obj: Notification) {
        // Wait until AppKit releases the shared field editor before replacing views.
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            self.flushDeferredSettings()
            if self.menuRebuildDeferred { self.rebuild(preservingEditor: true) }
        }
    }

    func controlTextDidChange(_ obj: Notification) {
        if let field = obj.object as? NSSearchField, field === directorySearchField {
            updateDirectoryQuery(field.stringValue)
            return
        }
        if let field = obj.object as? NSTextField, field === composerInputField { composerDraftIdempotencyKey = UUID().uuidString }
        if let field = obj.object as? NSTextField, field.identifier?.rawValue == "host_hub_port" {
            hostPort.draft = field.stringValue
            feedback.expire(.init(.hostPort))
            hostPort.error = nil
            refreshMountedHostPortFeedback()
        }
        if let field = obj.object as? NSTextField, let id = field.identifier?.rawValue, id.hasPrefix("settings_hub_") {
            hubForm.generation += 1; hubForm.parseRequest=""
            syncAddHubFieldsFromControls()
            let editingURL = id == "settings_hub_url"
            if editingURL { hubForm.proposedName = nil }
            let needsName = id == "settings_hub_name" && hubForm.name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && hubForm.proposedName == nil
            let url = hubForm.url.trimmingCharacters(in: .whitespacesAndNewlines)
            if (editingURL || needsName) && (hubForm.isInviteDraft || ["http://", "https://"].contains { url.hasPrefix($0) && url.count > $0.count }) {
                hubForm.parseRequest = UUID().uuidString
                var action: [String: Any] = ["op":"paste_hub_invite", "invite":url, "parse_only":true, "request_id":hubForm.parseRequest]
                if hubForm.isEditing { action["original_name"] = hubForm.originalName }
                emit(action)
            }
            settingsFieldControls["settings_hub_name"]?.placeholderString = hubNamePlaceholder
        }
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy commandSelector: Selector) -> Bool {
        if textView.hasMarkedText() { return false }
        if control.identifier?.rawValue.hasPrefix("rename_field:") == true {
            if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
                renamingSessionKey = nil; rebuild(); return true
            }
            if commandSelector == #selector(NSResponder.insertNewline(_:)), let key = renamingSessionKey,
               let listener = listeners.first(where: { $0.scoped_id == key && $0.hub == effectiveTargetHub && $0.can_rename == true }) {
                let newTitle = textView.string
                guard !newTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, newTitle.unicodeScalars.count <= 128 else {
                    menuBannerError = "Title must contain 1 to 128 characters."
                    renameField?.textColor = CitoPalette.dangerText
                    renameField?.toolTip = menuBannerError
                    renameField?.setAccessibilityHelp(menuBannerError)
                    rebuild(preservingEditor: true); return true
                }
                emit(["op":"rename_session", "harness":listener.harness, "session_id":listener.session_id, "title":newTitle])
                renamingSessionKey = nil; rebuild(); return true
            }
            return false
        }
        if control.window === settingsPanel {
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
            if control === directorySearchField { return true }
            handleDirectoryKey(NSApp.currentEvent?.modifierFlags.contains(.shift) == true ? "shift-return" : "return")
            return true
        }
        if commandSelector == #selector(NSResponder.cancelOperation(_:)) { handleDirectoryKey("escape"); return true }
        return false
    }
}
