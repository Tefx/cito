import AppKit

enum SettingsTab: String, CaseIterable {
    case apps, channels, hubs

    var scrollId: String { "settings_\(rawValue)_tab" }

    static func affected(by operation: String) -> Self? {
        if Companion.channelControlOps.contains(operation) || ["human_inbox_update", "set_human_device"].contains(operation) { return .channels }
        if Companion.hubOrderOps.contains(operation) { return .hubs }
        switch operation {
        case "setup_apply", "setup_remove_app", "setup_disconnect_all", "set_launch_at_login", "set_global_shortcut": return .apps
        case "set_host_name", "set_host_hub", "hub_action", "setup_toggle_hub", "setup_remove_hub", "set_auto_listen": return .hubs
        default: return nil
        }
    }
}

final class SettingsCheckbox: NSButton {
    convenience init(title: String, target: AnyObject?, action: Selector) {
        self.init(checkboxWithTitle: title, target: target, action: action)
        controlSize = .small
        font = NSFont.systemFont(ofSize: CitoMetrics.supportingText)
        if !title.isEmpty { sizeToFit() }
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { false }
    override var canBecomeKeyView: Bool { isEnabled && acceptsFirstResponder && !isHiddenOrHasHiddenAncestor }
}

final class SettingsRootView: NSView {
    var sharingOptionsExpanded = false
    var hubMenu: String?
    var layoutChrome: (() -> Void)?

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        layoutChrome?()
    }
    var connectorHub: String?
    var remoteMCPInstructionsExpanded = true
    var mountedBanner: Companion.Diagnostic?
    enum JoinReview { case implicit, explicit(Bool) }
    var joinReview: JoinReview?
    var firstSignal: FirstSignalFlow?
    var committedChannelSaves: [String: [String: Companion.PendingControl.ChannelSave]] = [:]
    var pairingClipboard: PairingClipboard?
    var pairingExpiry: Timer?

    deinit { pairingExpiry?.invalidate() }
}

struct FirstSignalFlow: Equatable {
    let app: String

    enum Step: Equatable {
        case setup(String), listen(name: String, hub: String?, reload: String), test(hub: String)
    }
}

private final class SettingsScrollView: NSScrollView {
    weak var companion: Companion?

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if let style = companion?.testScrollerStyleOverride, scrollerStyle != style { scrollerStyle = style }
    }

    override func tile() {
        // AppKit can restore the system scroller style during initial mount.
        if let style = companion?.testScrollerStyleOverride, scrollerStyle != style { scrollerStyle = style }
        super.tile()
        // Resize the existing document, including while its field editor is mounted.
        if let document = documentView {
            let height = (document as? ChannelsSettingsView)?.documentHeight(for: contentSize.height) ?? document.frame.height
            let size = NSSize(width: contentSize.width, height: height)
            if document.frame.size != size { document.setFrameSize(size) }
        }
    }
}

// Reserve wrapping height at the narrowest supported viewport, including
// a legacy scrollbar, without replacing mounted editors during resize.
func settingsScrollerAllowance(_ scroll: NSScrollView) -> CGFloat {
    let legacy = NSScroller.scrollerWidth(for: scroll.verticalScroller?.controlSize ?? .regular, scrollerStyle: .legacy)
    let minimum = scroll.window?.contentMinSize.width ?? scroll.bounds.width
    return max(0, scroll.contentSize.width - (min(scroll.bounds.width, minimum) - legacy))
}

// Compare the presentation inputs around a received frame, not its envelope:
// a receipt may carry a full projection, or no projection at all.
struct SettingsPresentation {
    var apps: [AppSetupItem]
    var harnesses: [HarnessMeta]
    var activeAppSessions: [String: Int]
    var appChecks: [String: Date]
    var shortcut: GlobalHotKeyState.Presentation
    var hostName: HostNameSettings?
    var hostNameEditor: Companion.HostNameEditor
    var hubRows: [Hub]
    var host: HostHubSummary?
    var hostNotice: Companion.Diagnostic?
    var hubForm: Companion.HubFormState
    var hostPort: Companion.HostHubPortState
    var hostPortFeedback: Date?
    var channels: ChannelsPresentation
    var mountedChannels: ChannelsPresentation?
    var pending: [SettingsTab: Set<String>]
    var banner: Companion.Diagnostic?
    var launchAtLogin: Bool
    var firstSignal: FirstSignalFlow.Step?

    func changedTabs(from old: Self) -> Set<SettingsTab> {
        var tabs: Set<SettingsTab> = []
        if apps != old.apps || harnesses != old.harnesses || activeAppSessions != old.activeAppSessions ||
            appChecks != old.appChecks || shortcut != old.shortcut || firstSignal != old.firstSignal {
            tabs.insert(.apps)
        }
        if hostName != old.hostName || hostNameEditor != old.hostNameEditor ||
            hubRows != old.hubRows || host != old.host || hostNotice != old.hostNotice ||
            hubForm != old.hubForm || hostPort != old.hostPort ||
            hostPortFeedback != old.hostPortFeedback {
            tabs.insert(.hubs)
        }
        if channels != old.channels || mountedChannels != old.mountedChannels { tabs.insert(.channels) }
        for tab in SettingsTab.allCases where pending[tab] != old.pending[tab] { tabs.insert(tab) }
        return tabs
    }
}

extension Companion {
    func settingsProjectionRepresents(_ diagnostic: Diagnostic) -> Bool {
        guard settingsVisible, mountedUpdates == nil else { return false }
        if activeSettingsTab == .channels, !diagnostic.advisory, let owner = diagnostic.owner, owner.op == "open_settings",
           let subscription = settingsChannels.subscription, subscription.hub == owner.hub,
           subscription.error != nil, let mounted = mountedChannelsSettings, mounted.hub == owner.hub,
           !mounted.isHiddenOrHasHiddenAncestor { return true }
        guard activeSettingsTab == .hubs else { return false }
        let inline = [hubForm.isOpen ? hubForm.error : nil, hostPort.error].compactMap { $0 }
        // Passive Hub readiness has no request owner, even when its text matches.
        return inline.contains { $0.advisory == diagnostic.advisory && diagnostic.isRepresented(by: $0.owner) }
    }

    func settingsPresentation() -> SettingsPresentation {
        let channel = channelsPresentation()
        let mountedHub = mountedChannelsSettings?.hub
        let mounted = mountedHub.flatMap { $0 == channel.hub ? nil : channelsPresentation(hub: $0) }
        var pending: [SettingsTab: Set<String>] = [:]
        for (id, control) in pendingControls {
            guard let tab = SettingsTab.affected(by: control.op),
                  tab != .channels || control.hub == channel.hub || control.hub == mountedHub else { continue }
            pending[tab, default: []].insert(id)
        }
        return SettingsPresentation(apps: resolvedSettingsApps, harnesses: harnesses, activeAppSessions: activeAppSessionCounts,
            appChecks: feedback.deadlines(for: .appCheck), shortcut: globalShortcutPresentation, hostName: hostNameSettings,
            hostNameEditor: hostNameEditor, hubRows: resolvedSettingsHubs, host: settings?.host_hub, hostNotice: hostError, hubForm: hubForm,
            hostPort: hostPort, hostPortFeedback: feedback.deadline(.init(.hostPort)),
            channels: channel, mountedChannels: mounted,
            pending: pending, banner: visibleSettingsBanner,
            launchAtLogin: settings?.launch_at_login == true, firstSignal: firstSignalStep)
    }

    func acceptSettings(_ value: SettingsPayload, hub: String? = nil, channelSave: PendingControl? = nil, savedRequest: String? = nil, sourceOp: String? = nil, confirmHubSave: Bool = false, savedHub: String? = nil, receiptFailed: Bool = false, projectedHostAction: DiagnosticOwner? = nil) {
        let target = settingsHub(value, hub: hub)
        if projectedHostAction != nil || settings?.host_hub.action_error != value.host_hub.action_error {
            projectedHostActionOwner = projectedHostAction
        }
        if settings?.host_hub.enabled == true && !value.host_hub.enabled {
            settingsRoot?.sharingOptionsExpanded = false
        }
        settings = value
        reconcileHostName(value.host_name)
        if !settingsChannels.selectedHub.isEmpty && !value.hubs.contains(where: { $0.name == settingsChannels.selectedHub && $0.enabled }) {
            settingsChannels.selectedHub = value.hubs.first(where: { $0.enabled })?.name ?? ""
        }
        reconcileHubSettings(value, savedRequest: savedRequest, confirmHubSave: confirmHubSave, savedHub: savedHub, receiptFailed: receiptFailed)
        // A partial Settings projection is not a channel observation. Inventory
        // freshness never acknowledges the subscription that requested updates.
        if let status = value.channel_inventory_status {
            settingsChannels.inventoryStatus[target] = status
            if status == .unfetched {
                settingsChannels.inventory[target] = nil
            } else {
                settingsChannels.errors[target] = value.inventoryFailure
                reconcileChannelSettings(value, target: target, channelSave: channelSave, sourceOp: sourceOp)
            }
        }
        reconcileFirstLaunch(value.apps)
    }

    private func reconcileFirstLaunch(_ apps: [AppSetupItem]) {
        if !hasCheckedFirstLaunchOnboarding {
            guard !apps.isEmpty, !apps.contains(where: { $0.status == "checking" }) else { return }
            hasCheckedFirstLaunchOnboarding = true
            guard !apps.contains(where: \.isConfigured),
                  let first = apps.first(where: { $0.status == "not_configured" }) else { return }
            let marker = onboardingMarker
            guard !FileManager.default.fileExists(atPath: marker) else { return }
            pendingOnboardingMarker = marker
            settingsRoot?.firstSignal = FirstSignalFlow(app: first.id)
            if !headless && settingsPanel == nil && directoryPanel == nil && !menuState.isOpen {
                openSettingsPanel(tab: .apps, activate: false)
            }
            return
        }
        // Only the daemon's committed setup projection can complete onboarding.
        guard let marker = pendingOnboardingMarker, apps.contains(where: \.isConfigured) else { return }
        if headless { pendingOnboardingMarker = nil; return }
        do {
            try FileManager.default.createDirectory(atPath: (marker as NSString).deletingLastPathComponent, withIntermediateDirectories: true)
            try "1\n".write(toFile: marker, atomically: true, encoding: .utf8)
            pendingOnboardingMarker = nil
        } catch {
            diagnostic("Could not record completion of initial setup.")
        }
    }

    private var onboardingMarker: String {
        let stateDir = ProcessInfo.processInfo.environment["CITO_STATE_DIR"] ?? "~/.cito"
        return (stateDir as NSString).expandingTildeInPath + "/onboarding-shown"
    }

    func allowReplacingHubDraft(_ nextAction: String) -> Bool {
        let composing = settingsFieldControls.contains { id, field in
            HubFormState.fieldKeys[id] != nil && (field.currentEditor() as? NSTextInputClient)?.hasMarkedText() == true
        }
        if !composing { syncAddHubFieldsFromControls() }
        guard hubForm.hasUnsavedDraft || composing else { return true }
        hubForm.error = .init("Save or cancel the current Hub draft before \(nextAction).")
        rebuildSettingsPanel(preservingEditor: true, revealAddHub: true, syncFields: false, tabs: [.hubs])
        return false
    }

    var firstSignalStep: FirstSignalFlow.Step? {
        guard let flow = settingsRoot?.firstSignal,
              let app = resolvedSettingsApps.first(where: { $0.id == flow.app }) else { return nil }
        guard app.hasCleanInspection else { return .setup(app.display_name) }
        let local = resolvedSettingsHubs.first { $0.is_builtin == true && $0.enabled }
        if let local, local.readiness == .connected,
           listeners.contains(where: { $0.hub == local.name && $0.harness == app.id }) {
            return .test(hub: local.name)
        }
        return .listen(name: app.display_name, hub: local?.name, reload: appReloadHint(for: app))
    }

    func makeFirstSignalGuide(width: CGFloat, allowance: CGFloat) -> NSView? {
        guard let step = firstSignalStep else { return nil }
        let title: String
        let detail: String
        var action: (title: String, run: () -> Void)?
        var testCommand: String?
        switch step {
        case .setup(let app):
            title = "First Signal · Set Up an App"
            detail = "Set up \(app) below, or choose another inspected app. Setup connects that app to Cito; it does not send a message."
        case .listen(_, nil, let reload):
            title = "First Signal · Listen Locally"
            detail = "\(reload) Enable the built-in Hub in Hubs & Network to continue locally. No remote sign-in is needed."
        case .listen(let name, .some(let hub), let reload):
            title = "First Signal · Listen Locally"
            detail = "\(reload) In Directory, choose Listen next to your \(name) session under Available on This Mac, then return here."
            action = ("Open Local Directory…", { [weak self] in
                guard let self, let app = settingsRoot?.firstSignal?.app else { return }
                directoryHub = hub
                directoryHarnessFilter = .plugin(app)
                activeDirectoryScope = .all
                directoryQuery = ""
                directorySearchField?.stringValue = ""
                openDirectoryPanel()
                refreshDirectoryViews(resetDirectoryViewport: true)
            })
        case .test(let hub):
            title = "First Signal · Try the Local Inbox"
            detail = "Run this command in Terminal, then open Inbox to read your test."
            testCommand = "cito send --hub \(hub) --to @self --message 'Hello from Cito'"
            action = ("Open Local Inbox", { [weak self] in
                guard let self else { return }
                directoryHub = hub
                directoryQuery = ""
                directorySearchField?.stringValue = ""
                activeActivityFilter = .me
                openDirectoryPanel(mode: .activity)
                refreshDirectoryViews(resetDirectoryViewport: true)
            })
        }
        let inset = CitoMetrics.cardInset
        let textWidth = width - 2 * inset
        let height = max(16, measureWrappedHeight(detail, width: textWidth - allowance, font: .systemFont(ofSize: CitoMetrics.supportingText)))
        let commandFont = NSFont.monospacedSystemFont(ofSize: 11, weight: .regular)
        let commandHeight = testCommand.map { max(16, measureWrappedHeight($0, width: textWidth - allowance, font: commandFont)) } ?? 0
        let commandSpace = commandHeight > 0 ? commandHeight + CitoMetrics.gap : 0
        let guide = NSView(frame: NSRect(x: 0, y: 0, width: width, height: height + commandSpace + 66))
        guide.identifier = NSUserInterfaceItemIdentifier("first_signal_guide")
        guide.autoresizingMask = [.width]
        let heading = textLabel(title, NSRect(x: inset, y: height + commandSpace + 42, width: textWidth, height: 18), size: CitoMetrics.rowText, weight: .semibold)
        heading.identifier = NSUserInterfaceItemIdentifier("first_signal_step")
        let body = textLabel(detail, NSRect(x: inset, y: 34 + commandSpace, width: textWidth, height: height), size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
        body.maximumNumberOfLines = 0
        body.lineBreakMode = .byWordWrapping
        body.isSelectable = true
        for label in [heading, body] { label.autoresizingMask = [.width]; guide.addSubview(label) }
        let dismiss = MenuControl("Dismiss Guide", frame: NSRect(x: 0, y: 0, width: 0, height: 22))
        dismiss.identifier = NSUserInterfaceItemIdentifier("dismiss_first_signal")
        dismiss.pressed = { [weak self] in
            guard let self else { return }
            settingsRoot?.firstSignal = nil
            rebuildSettingsPanel(tabs: [.apps])
            if let root = settingsRoot, let tab: MenuControl = findView(in: root, id: "settings_tab:apps") {
                settingsPanel?.makeFirstResponder(tab)
            }
        }
        guide.addSubview(dismiss)
        var actions = [dismiss]
        if let testCommand {
            let command = textLabel(testCommand, NSRect(x: inset, y: 34, width: textWidth, height: commandHeight))
            command.font = commandFont
            command.identifier = NSUserInterfaceItemIdentifier("first_signal_send_command")
            command.isSelectable = true
            command.maximumNumberOfLines = 0
            command.lineBreakMode = .byWordWrapping
            command.autoresizingMask = [.width]
            guide.addSubview(command)
            let copy = MenuControl("Copy Test Command", frame: NSRect(x: 0, y: 0, width: 0, height: 22))
            copy.identifier = NSUserInterfaceItemIdentifier("copy_first_signal_test")
            copy.pressed = { [weak self, weak copy] in
                guard let self, firstSignalStep == step else { return }
                copyText(testCommand, control: copy)
            }
            guide.addSubview(copy)
            actions.append(copy)
        }
        if let action {
            let next = MenuControl(action.title, frame: NSRect(x: 0, y: 0, width: 0, height: 22))
            next.identifier = NSUserInterfaceItemIdentifier("first_signal_continue")
            next.style = .prominent
            next.pressed = { [weak self] in
                guard self?.firstSignalStep == step else { return }
                action.run()
            }
            guide.addSubview(next)
            actions.append(next)
        }
        layoutBar(in: guide, insetRight: inset, y: 6, height: 22, trailing: actions)
        return guide
    }

    // MARK: - Surface 3: Native AppKit Settings Window

    static let settingsDefaultSize = NSSize(width: 520, height: 460)
    private static let settingsHeaderHeight = 2 * CitoMetrics.majorSectionGap
    private static let settingsFooterHeight = CitoMetrics.majorSectionGap + CitoMetrics.sectionGap + CitoMetrics.inlineGap

    var settingsRoot: SettingsRootView? { settingsPanel?.contentView as? SettingsRootView }

    func ensureSettingsPanel() {
        guard settingsPanel == nil else { return }
        ensureEditMainMenu()
        let size = Self.settingsDefaultSize
        let window = makeKeyWindow(title: "Settings", width: size.width, height: size.height, headerHeight: Self.settingsHeaderHeight, appearance: testAppearance)
        window.styleMask.insert(.resizable)
        window.contentMinSize = NSSize(width: 480, height: 360)
        window.standardWindowButton(.zoomButton)?.isEnabled = true
        window.delegate = self
        window.onKey = { [weak self] key in self?.handleSettingsKey(key) }
        window.handlesNativeShortcuts = headless
        let root = SettingsRootView(frame: NSRect(origin: .zero, size: size))
        root.identifier = NSUserInterfaceItemIdentifier("settings_panel")
        if pendingOnboardingMarker != nil, let first = resolvedSettingsApps.first(where: { $0.status == "not_configured" }) {
            root.firstSignal = FirstSignalFlow(app: first.id)
        }
        let effect = NSVisualEffectView(frame:root.bounds)
        effect.material = .windowBackground; effect.blendingMode = .behindWindow; effect.state = .followsWindowActiveState
        effect.autoresizingMask = [.width, .height]
        root.addSubview(effect); window.contentView = root
        root.layoutChrome = { [weak self, weak root] in
            if let root { self?.layoutSettingsChrome(in: root) }
        }
        if !headless { window.restorePlacement(named: "CitoSettingsWindow") }
        window.layoutWindowButtons()
        settingsPanel = window
    }

    private func navigateSettings(to tab: SettingsTab?, channelHub: String? = nil, opening: Bool = false) {
        let previousHub = effectiveChannelHub
        var changed = false
        var tabs: Set<SettingsTab> = []
        if let tab, tab != activeSettingsTab,
           settingsPanel?.firstResponder is NSTextView ? settingsPanel?.makeFirstResponder(nil) == true : true {
            if !hubForm.isOpen { hubForm.error = nil }
            disarmSettingsConfirmations()
            if recordingGlobalHotKey {
                recordingGlobalHotKey = false
                tabs.insert(.apps)
            }
            activeSettingsTab = tab
            changed = true
        }
        if let channelHub {
            if channelHub != previousHub { disarmSettingsConfirmations() }
            settingsChannels.selectedHub = channelHub
        }
        if tab != nil { closeUpdates(restoringFocus: false) }
        let hubChanged = effectiveChannelHub != previousHub
        if changed || hubChanged || (opening && !settingsVisible) {
            settingsVisible = true
            if hubChanged { tabs.insert(.channels) }
            rebuildSettingsPanel(tabs: tabs)
        } else if let root = settingsRoot {
            if updateSettingsChrome(in: root) { layoutSettingsChrome(in: root) }
        }
        if opening { emit(["op": "open_settings", "hub": effectiveChannelHub]) }
        else if activeSettingsTab == .channels { refreshChannelSettingsIfNeeded(explicitly: true) }
    }

    func handleSettingsKey(_ key: String) {
        let key = key.lowercased()
        if let sheet = confirmationSheet, sheet.parent === settingsPanel {
            if key == "escape" { cancelConfirmationSheet(for: settingsPanel) }
            return
        }
        guard allowPanelKey(key, in: settingsPanel), !handleTextEditShortcut(key, in: settingsPanel) else { return }
        let responder = settingsPanel?.firstResponder
        let field = (responder as? NSTextView)?.delegate as? NSTextField ?? responder as? NSTextField
        let fieldId = field?.identifier?.rawValue ?? ""
        switch key {
        case "command-comma": openSettingsPanel()
        case "command-w": if headless && settingsVisible { settingsPanel?.performClose(nil) }
        case "command-k": openDirectoryPanel()
        case "command-1", "command-2", "command-3":
            guard let tab: SettingsTab = ["command-1": .apps, "command-2": .channels, "command-3": .hubs][key] else { return }
            navigateSettings(to: tab)
        case "escape":
            if let updates = mountedUpdates {
                if !updates.cancelConfirmation() { closeUpdates() }
            }
            else if !draftEditFenceActive && activeSettingsTab == .hubs {
                switch fieldId {
                case "host_name", "host_hub_port":
                    guard settingsPanel?.makeFirstResponder(nil) == true else { return }
                    if fieldId == "host_name" {
                        hostNameEditor.draft = nil
                        if case .pending = hostNameEditor.settlement {} else { hostNameEditor.settlement = .idle }
                    } else {
                        hostPort.draft = nil
                        hostPort.error = nil
                        feedback.expire(.init(.hostPort))
                    }
                    rebuildSettingsPanel(syncFields: false, tabs: [.hubs])
                default:
                    let owner = field ?? responder as? NSView
                    if let form: NSView = settingsRoot.flatMap({ findView(in: $0, id: "add_hub_form") }),
                       owner?.isDescendant(of: form) == true {
                        cancelHubFormWithEscape()
                    } else { closeSettingsPanel() }
                }
            }
            else if !draftEditFenceActive && activeSettingsTab == .channels, let mounted = mountedChannelsSettings {
                if !cancelChannelEditing(in: mounted, focused: field ?? responder as? NSView) { closeSettingsPanel() }
            }
            else { closeSettingsPanel() }
        case "up", "down":
            guard let picker = responder as? InventoryPicker, picker.canBecomeKeyView,
                  let event = NSApp.currentEvent, event.type == .keyDown,
                  event.keyCode == (key == "up" ? 126 : 125) else { return }
            picker.keyDown(with: event)
        case "return":
            if let focused = responder as? NSControl, focused is MenuControl || focused is InventoryPicker {
                if focused.isEnabled && !focused.isHiddenOrHasHiddenAncestor { focused.performClick(nil) }
                return
            }
            guard let field, settingsFieldControls[fieldId] === field, !field.isHiddenOrHasHiddenAncestor else { return }
            let actionId: String
            if activeSettingsTab == .hubs && fieldId == "host_hub_port" { actionId="apply_host_hub_port" }
            else if activeSettingsTab == .hubs && fieldId == "host_name" { actionId="save_host_name" }
            else if activeSettingsTab == .channels, let (channel, schema) = mountedChannelsSettings?.channelField(fieldId) {
                actionId=(schema.scope == "hub" ? "save_hub_service:" : "save_channel:")+channel.id
            } else if activeSettingsTab == .hubs && HubFormState.fieldKeys[fieldId] != nil { actionId="submit_add_hub" }
            else { return }
            syncLiveDraftEditors(only: field)
            if let root = settingsRoot, let control: MenuControl = findView(in: root, id: actionId),
               control.isEnabled && !control.isHiddenOrHasHiddenAncestor { control.pressed?() }
        default: break
        }
    }
    func makeEditableField(_ id: String, frame: NSRect, placeholder: String, value: String, secret: Bool = false, accessibilityLabel: String) -> NSTextField {
        let field: NSTextField = secret ? SecureEntryField(frame: frame) : EntryField(frame: frame)
        field.focusRingType = .none
        field.identifier = NSUserInterfaceItemIdentifier(id)
        field.setAccessibilityLabel(accessibilityLabel)
        field.stringValue = value
        field.isEditable = !draftEditFenceActive
        field.isSelectable = true
        field.isBezeled = true
        field.bezelStyle = .roundedBezel
        field.font = .systemFont(ofSize: CitoMetrics.supportingBodyText)
        field.setEntryPlaceholder(placeholder)
        field.delegate = self
        settingsFieldControls[id] = field
        return field
    }

    private func makeSettingsScroll(in root: NSView, top: CGFloat) -> NSScrollView {
        let footer = Self.settingsFooterHeight
        let scroll = SettingsScrollView(frame: NSRect(x: 0, y: footer, width: root.bounds.width, height: top - footer))
        scroll.companion = self
        scroll.autoresizingMask = [.width]
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.drawsBackground = false
        root.addSubview(scroll)
        if let style = testScrollerStyleOverride { scroll.scrollerStyle = style }
        // Tab builders measure contentSize before mounting their documents.
        scroll.tile()
        return scroll
    }

    private func settingsScrollKey(for content: NSView?) -> String {
        let id = content?.identifier?.rawValue ?? ""
        if let channels = content as? ChannelsSettingsView { return "\(id):\(channels.hub)" }
        return id
    }

    func mountSettingsCards(_ content: NSView, on scroll: NSScrollView) {
        let id = content.identifier?.rawValue ?? ""
        if let channels = content as? ChannelsSettingsView {
            for child in channels.subviews { child.autoresizingMask.insert(.minYMargin) }
            channels.setFrameSize(NSSize(width: scroll.contentSize.width, height: channels.documentHeight(for: scroll.contentSize.height)))
        } else {
            content.frame.size.width = scroll.contentSize.width
            fitSettingsCards(content, minimumHeight: content.frame.height)
        }
        scroll.identifier = NSUserInterfaceItemIdentifier(id)
        scroll.isHidden = content.isHidden
        content.isHidden = false
        if scroll.documentView !== content { scroll.documentView = content }
        retileSettingsScroll(scroll, style: testScrollerStyleOverride ?? scroll.scrollerStyle)
        let top = max(0, content.frame.height - scroll.contentSize.height)
        scroll.contentView.scroll(to: NSPoint(x: 0, y: top - min(top, settingsScrollOffsets[settingsScrollKey(for: content)] ?? 0)))
        scroll.reflectScrolledClipView(scroll.contentView)
    }

    @discardableResult
    func fitSettingsCards(_ content: NSView, minimumHeight: CGFloat) -> CGFloat {
        let minY = content.subviews.map { $0.frame.minY }.min() ?? 8
        let delta = max(minimumHeight - content.frame.height, 8 - minY)
        if delta != 0 {
            for child in content.subviews { child.frame.origin.y += delta }
            content.frame.size.height += delta
        }
        return delta
    }

    private func retileSettingsScroll(_ scroll: NSScrollView, style: NSScroller.Style) {
        if scroll.scrollerStyle != style { scroll.scrollerStyle = style }
        scroll.tile()
        scroll.layoutSubtreeIfNeeded()
    }

    func flushDeferredSettings() {
        guard settingsRebuildDeferred else { return }
        rebuildSettingsPanel(preservingEditor: true, syncFields: false, tabs: settingsDeferredTabs)
    }

    func rebuildSettingsPanel(preservingEditor: Bool? = nil, revealAddHub: Bool = false, revealChannel: String? = nil, revealPairing: Bool = false, revealEditorScope: String = "hub", syncFields: Bool = true, scrollerStyle: NSScroller.Style? = nil, tabs: Set<SettingsTab>? = nil) {
        reconcilePairingClipboard(receivedChannel: revealPairing ? revealChannel : nil)
        if let scrollerStyle {
            // A style notification changes geometry, not the mounted Settings state.
            for case let scroll as SettingsScrollView in settingsPanel?.contentView?.subviews ?? [] {
                retileSettingsScroll(scroll, style: testScrollerStyleOverride ?? scrollerStyle)
            }
            return
        }
        guard settingsVisible || renderingForInspection, let window = settingsPanel, let root = window.contentView else {
            settingsDirty = true
            return
        }
        let allTabs = Set(SettingsTab.allCases)
        let full = tabs == nil || settingsDirty
        var targets = full ? allTabs : tabs ?? []
        let active = activeSettingsTab
        if confirmationSheet?.parent === window,
           confirmationSheet?.invoker?.enclosingScrollView?.identifier?.rawValue == active.scrollId,
           targets.remove(active) != nil {
            // Preserve the invoker and its native ancestry while the sheet is
            // current. Revalidation runs before any projection-driven rebuild.
            settingsDeferredTabs.insert(active)
        }
        let focusedField = settingsFieldControls.values.first { $0.currentEditor() != nil && $0.currentEditor() === window.firstResponder }
        let channelFocus = active == .channels && targets.contains(.channels) ? mountedChannelsSettings?.settlementFocus : nil
        let hubFocus = active == .hubs && targets.contains(.hubs) ? hubSettlementFocus : nil
        let settlementFocus = channelFocus ?? hubFocus
        if settlementFocus != nil, focusedField != nil { window.makeFirstResponder(nil) }
        // The emitter's tab-only channel repaint is a pending-state update,
        // not an instruction to replace a live field editor.
        let sameChannelOwner = active != .channels || (!channelsAuthorityInvalidated && mountedChannelsSettings?.hub == effectiveChannelHub)
        let preserve = sameChannelOwner && ((preservingEditor ?? (tabs == [.channels])) || (!syncFields && tabs != nil))
        var replacedHubRows = false
        let hostNameEditorRemoved = active == .hubs && focusedField?.identifier?.rawValue == "host_name" &&
            (hostNameSettings?.env_override != false)
        if preserve, settlementFocus == nil, targets.contains(active), focusedField != nil, !hostNameEditorRemoved {
            settingsDeferredTabs.insert(active)
            targets.remove(active)
            if active == .hubs {
                refreshMountedHubFormFeedback()
                refreshMountedHostNameFeedback()
                refreshMountedHostPortFeedback()
                refreshMountedHubInviteFeedback()
                replacedHubRows = refreshMountedHubRows()
            } else if active == .channels {
                mountedChannelsSettings?.refreshMountedActions()
                mountedChannelsSettings?.refreshMountedInbox()
            }
        }
        settingsDirty = false
        settingsDeferredTabs.subtract(targets)
        let focusedControl = window.focusedView as? NSControl
        let replacingEditor = targets.contains(active)
        let focused = replacingEditor ? settingsFieldControls.first { $0.value.currentEditor() != nil && $0.value.currentEditor() === window.firstResponder } : nil
        let focusedId = focused?.key
        let previousChannels = mountedChannelsSettings
        let previousChannelHub = previousChannels?.hub
        let selectedRange = (focused?.value.currentEditor() as? NSTextView)?.selectedRange()
        if syncFields && targets.contains(.hubs) { syncAddHubFieldsFromControls() }
        for case let scroll as SettingsScrollView in root.subviews {
            guard let tab = SettingsTab.allCases.first(where: { $0.scrollId == scroll.identifier?.rawValue }), targets.contains(tab) else { continue }
            settingsScrollOffsets[settingsScrollKey(for: scroll.documentView)] = max(0, (scroll.documentView?.frame.height ?? 0) - scroll.contentSize.height - scroll.contentView.bounds.origin.y)
            MenuControl.clearHoverWhere { $0.isDescendant(of: scroll) }
            settingsFieldControls = settingsFieldControls.filter { !$0.value.isDescendant(of: scroll) }
        }
        if !root.subviews.contains(where: { $0.identifier?.rawValue == "settings_header" }) {
            mountSettingsChrome(in: root)
        }
        // Size replacement documents against the mounted chrome before updating its height.
        let mountedTop = settingsContentTop(in: root)
        let appsScroll = root.subviews.first { $0.identifier?.rawValue == SettingsTab.apps.scrollId } as? NSScrollView
        let appsWasAtTop = appsScroll.map { scroll in
            (scroll.documentView?.frame.height ?? 0) - scroll.contentSize.height - scroll.contentView.bounds.origin.y < 1
        } ?? true
        let renderedHub = effectiveChannelHub
        var hubBar = root.subviews.first { $0.identifier?.rawValue == "settings_channel_hub_bar" }
        let channelHubs = enabledChannelHubs
        if channelHubs.count < 2 {
            hubBar?.removeFromSuperview()
            hubBar = nil
        } else if let bar = hubBar {
            if let picker = bar.subviews.compactMap({ $0 as? InventoryPicker }).first,
               picker.selectedItem?.identifier?.rawValue != renderedHub || picker.itemArray.compactMap({ $0.identifier?.rawValue }) != channelHubs {
                picker.replaceChoices(channelHubs.map { .init($0, $0) }, selected: renderedHub)
            }
        } else if active == .channels {
            mountChannelHubBar(in: root, top: mountedTop, renderedHub: renderedHub)
            hubBar = root.subviews.first { $0.identifier?.rawValue == "settings_channel_hub_bar" }
        }
        let channelTop = hubBar?.frame.minY ?? mountedTop
        for tab in SettingsTab.allCases where targets.contains(tab) {
            let top = tab == .channels ? channelTop : mountedTop
            let scroll: NSScrollView
            if let existing = root.subviews.compactMap({ $0 as? SettingsScrollView }).first(where: { $0.identifier?.rawValue == tab.scrollId }) {
                scroll = existing
            } else {
                scroll = makeSettingsScroll(in: root, top: top)
            }
            layoutSettingsScroll(scroll, top: top)
            switch tab {
            case .apps: buildAppsTab(in: scroll)
            case .channels: buildChannelsTab(in: scroll, renderedHub: renderedHub)
            case .hubs: buildHubsTab(in: scroll)
            }
            retileSettingsScroll(scroll, style: testScrollerStyleOverride ?? scroll.scrollerStyle)
        }
        // Health changes already invalidate Hubs. Update the mounted Apps card
        // without replacing its document, focus, or shortcut recording controls.
        if !targets.contains(.apps), let document = appsScroll?.documentView {
            refreshMountedRemoteMCPCard(in: document)
        }
        let chromeChanged = updateSettingsChrome(in: root)
        if !targets.isEmpty || chromeChanged { settingsRebuildCount += 1 }
        layoutSettingsChrome(in: root, keepAppsAtTop: chromeChanged && appsWasAtTop)
        let updates = mountedUpdates
        for case let scroll as SettingsScrollView in root.subviews {
            scroll.isHidden = updates != nil || scroll.identifier?.rawValue != active.scrollId
        }
        hubBar?.isHidden = updates != nil || active != .channels
        if let updates {
            updates.refresh()
        }
        if !targets.isEmpty || chromeChanged || replacedHubRows || tabs?.isEmpty == true { window.recalculateKeyViewLoop() }
        window.invalidateShadow()
        if let settlementFocus {
            for id in settlementFocus {
                if let control: MenuControl = findView(in: root, id: id), !control.isHiddenOrHasHiddenAncestor, control.isEnabled {
                    control.scrollToVisible(control.bounds)
                    if window.makeFirstResponder(control) { break }
                }
            }
        } else if let id = focusedId, let field = settingsFieldControls[id],
           !(id.hasPrefix("channel_field:") || id.hasPrefix("pairing_instruction:")) ||
                (previousChannelHub == renderedHub && !channelsAuthorityInvalidated) {
            window.makeFirstResponder(field)
            if let range = selectedRange, let editor = field.currentEditor() as? NSTextView { editor.setSelectedRange(range) }
        } else if let focusedControl, focusedControl.window !== window,
                  let id = focusedControl.identifier?.rawValue,
                  let control: NSControl = findView(in: root, id: id.hasPrefix("settings_tab:") ? "settings_tab:\(activeSettingsTab.rawValue)" : id),
                  control.canBecomeKeyView, !control.isHiddenOrHasHiddenAncestor,
                  control.enclosingScrollView?.identifier?.rawValue != SettingsTab.channels.scrollId || previousChannelHub == renderedHub {
            control.scrollToVisible(control.bounds)
            window.makeFirstResponder(control)
        }
        if targets.contains(.hubs) && revealAddHub && hubForm.isOpen,
           let scroll: NSScrollView = findView(in: root, id: "settings_hubs_tab"),
           let form: NSView = findView(in: scroll, id: "add_hub_form") {
            form.scrollToVisible(NSRect(x: 0, y: 0, width: form.bounds.width, height: 44))
            scroll.reflectScrolledClipView(scroll.contentView)
        }
        if targets.contains(.channels), let channel = revealChannel,
           let scroll: NSScrollView = findView(in: root, id: "settings_channels_tab"),
           let card: NSView = findView(in: scroll, id: "settings_channel:\(channel)") {
            root.layoutSubtreeIfNeeded()
            let viewportHeight = scroll.contentView.bounds.height
            var target = card.bounds
            if target.height > viewportHeight {
                target.origin.y = max(0, card.bounds.height - viewportHeight)
                target.size.height = viewportHeight
                if revealPairing {
                    if let instruction: NSTextField = findView(in: card, id: "pairing_instruction:\(channel)"),
                       let copy: MenuControl = findView(in: card, id: "copy_pair_command:\(channel)") {
                        target = card.convert(instruction.bounds, from: instruction)
                            .union(card.convert(copy.bounds, from: copy))
                    }
                } else {
                    let saveId = (revealEditorScope == "hub" ? "save_hub_service:" : "save_channel:") + channel
                    if let save: MenuControl = findView(in: card, id: saveId), !save.isHidden,
                       let editor = save.superview {
                        let fields = editor.subviews.compactMap { $0 as? NSTextField }
                            .filter { $0.isEditable && !$0.isHidden }
                        if !fields.isEmpty {
                            target = fields.reduce(card.convert(save.bounds, from: save)) { rect, field in
                                rect.union(card.convert(field.bounds, from: field))
                            }
                        }
                    } else if revealEditorScope == "user",
                              let manual: MenuControl = findView(in: card, id: "manual_channel:\(channel)"),
                              let copy: MenuControl = findView(in: card, id: "copy_pair_command:\(channel)") {
                        // Collapsing manual entry removes Save, not the pairing actions.
                        target = card.convert(manual.bounds, from: manual)
                            .union(card.convert(copy.bounds, from: copy))
                    }
                }
                target = target.intersection(card.bounds)
                // The card is non-flipped: keep the action row if the region exceeds the viewport.
                target.size.height = min(target.height, viewportHeight)
            }
            card.scrollToVisible(target)
            scroll.reflectScrolledClipView(scroll.contentView)
        }
    }


    private func layoutSettingsScroll(_ scroll: NSScrollView, top: CGFloat, keepTop: Bool = false) {
        let height = top - scroll.frame.minY
        guard scroll.frame.height != height else { return }
        // A mounted editor owns its origin even at the top: a receipt banner
        // must not move it. Resting documents follow their top edge on resize.
        let origin = scroll.contentView.bounds.origin
        let editing = settingsFieldControls.values.contains { $0.enclosingScrollView === scroll && $0.currentEditor() != nil }
        let atTop = !editing && origin.y + scroll.contentSize.height >= (scroll.documentView?.frame.height ?? 0) - 1
        scroll.setFrameSize(NSSize(width: scroll.frame.width, height: height))
        let maxY = max(0, (scroll.documentView?.frame.height ?? 0) - scroll.contentSize.height)
        scroll.contentView.scroll(to: NSPoint(x: origin.x, y: keepTop || atTop ? maxY : min(maxY, max(0, origin.y))))
        scroll.reflectScrolledClipView(scroll.contentView)
    }

    private func settingsContentTop(in root: NSView) -> CGFloat {
        let banner = root.subviews.first { $0.identifier?.rawValue == "settings_error_banner" }
        return banner.map { $0.frame.minY - CitoMetrics.inlineGap } ?? (root.bounds.height - Self.settingsHeaderHeight)
    }

    private func layoutSettingsChrome(in root: NSView, keepAppsAtTop: Bool = false) {
        let width = root.bounds.width
        if let header: NSView = findView(in: root, id: "settings_header") {
            header.frame = NSRect(x: 0, y: root.bounds.height - Self.settingsHeaderHeight, width: width, height: Self.settingsHeaderHeight)
            if let track: SegmentBar = findView(in: header, id: "settings_tab_track") {
                track.frame.origin.x = max(78, floor((width - track.frame.width) / 2))
            }
        }
        if let footer: NSView = findView(in: root, id: "settings_footer") { footer.frame.size.width = width }
        if let banner: NSView = findView(in: root, id: "settings_error_banner"),
           let label: NSTextField = findView(in: banner, id: "settings_error_label"),
           let dismiss: MenuControl = findView(in: banner, id: "dismiss_settings_error") {
            let bannerWidth = width - 2 * CitoMetrics.settingsInset
            let gap = CitoMetrics.relatedGap
            let textHeight = label.measuredHeight(forWidth: bannerWidth - 3 * gap - dismiss.reservedWidth)
            let rowHeight = max(dismiss.frame.height, label.measuredIntrinsicHeight, textHeight)
            let height = rowHeight + 2 * gap
            banner.frame = NSRect(x: CitoMetrics.settingsInset, y: root.bounds.height - Self.settingsHeaderHeight - CitoMetrics.inlineGap - height,
                                  width: bannerWidth, height: height)
            layoutBar(in: banner, insetLeft: gap, insetRight: gap, y: gap, height: rowHeight,
                      spacing: gap, flexible: label, trailing: [dismiss])
        }
        let top = settingsContentTop(in: root)
        let hubBar = root.subviews.first { $0.identifier?.rawValue == "settings_channel_hub_bar" }
        if let hubBar {
            hubBar.frame.origin.y = top - CitoMetrics.settingsHubBarHeight
            hubBar.frame.size.width = width
        }
        for case let scroll as SettingsScrollView in root.subviews {
            let channels = scroll.identifier?.rawValue == SettingsTab.channels.scrollId
            if channels, let hubBar, let picker: InventoryPicker = findView(in: hubBar, id: "channel_hub_picker") { picker.scrollReceiver = scroll }
            layoutSettingsScroll(scroll, top: channels ? hubBar?.frame.minY ?? top : top,
                                 keepTop: keepAppsAtTop && scroll.identifier?.rawValue == SettingsTab.apps.scrollId)
        }
        let footer = Self.settingsFooterHeight
        mountedUpdates?.frame = NSRect(x: 0, y: footer, width: width, height: top - footer)
    }

    private func mountSettingsChrome(in root: NSView) {
        let headerHeight = Self.settingsHeaderHeight
        let panelWidth = root.bounds.width
        let header = NSView(frame: NSRect(x: 0, y: root.bounds.height - headerHeight, width: panelWidth, height: headerHeight))
        header.identifier = NSUserInterfaceItemIdentifier("settings_header")

        let tabPadding = CitoMetrics.relatedGap
        let tabFont = NSFont.systemFont(ofSize: CitoMetrics.supportingBodyText, weight: .medium)
        let options = [(SettingsTab.apps, "Agent Apps", "square.grid.2x2"),
                       (.channels, "Human Channels", "bubble.left.and.bubble.right"),
                       (.hubs, "Hubs & Network", "network")]
        let pills = options.map { tab, title, symbol in
            let width = MenuControl.intrinsicWidth(title, font: tabFont, leadingSymbol: symbol, paddingX: tabPadding)
            let pill = MenuControl(title, frame: NSRect(x: 0, y: 0, width: width, height: CitoMetrics.majorSectionGap), leadingSymbol: symbol, paddingX: tabPadding)
            pill.label.font = tabFont
            pill.identifier = NSUserInterfaceItemIdentifier("settings_tab:\(tab.rawValue)")
            pill.pressed = { [weak self] in self?.navigateSettings(to: tab) }
            return pill
        }
        let width = pills.reduce(0) { $0 + $1.frame.width }
        root.addSubview(header)
        let trackHeight = CitoMetrics.majorSectionGap + CitoMetrics.inlineGap
        SegmentBar.mount(in: header, frame: NSRect(x: max(78, floor((panelWidth - width) / 2)), y: (headerHeight - trackHeight) / 2, width: width, height: trackHeight),
            id: "settings_tab_track", segments: pills,
            selected: pills.first { $0.identifier?.rawValue == "settings_tab:\(activeSettingsTab.rawValue)" })
        let headerDivider = roundedView(NSRect(x: 0, y: 0, width: panelWidth, height: 1), radius: 0, color: .labelColor.withAppearanceAlpha(0.08))
        headerDivider.autoresizingMask = [.width]
        header.addSubview(headerDivider)
        let footerHeight = Self.settingsFooterHeight
        let footerBar = NSView(frame: NSRect(x: 0, y: 0, width: panelWidth, height: footerHeight))
        footerBar.identifier = NSUserInterfaceItemIdentifier("settings_footer")
        let footerDivider = roundedView(NSRect(x: 0, y: footerHeight - 1, width: panelWidth, height: 1), radius: 0, color: .labelColor.withAppearanceAlpha(0.08))
        footerDivider.autoresizingMask = [.width]
        footerBar.addSubview(footerDivider)
        let loginBtn = SettingsCheckbox(title: "Start Cito at Login", target: self, action: #selector(toggleLaunchAtLogin(_:)))
        loginBtn.identifier = NSUserInterfaceItemIdentifier("settings_launch_at_login")
        loginBtn.focusRingType = .default
        loginBtn.state = settings?.launch_at_login == true ? .on : .off
        footerBar.addSubview(loginBtn)

        let updates = MenuControl("Updates…", frame: NSRect(x: 0, y: 0, width: 0, height: 24))
        updates.identifier = NSUserInterfaceItemIdentifier("open_updates")
        updates.reservedTitles = [("Updates…", nil), ("Updates… · Approval Needed", nil)]
        updates.pressed = { [weak self] in self?.showUpdates() }
        footerBar.addSubview(updates)
        let rowHeight = max(CitoMetrics.majorSectionGap, loginBtn.measuredIntrinsicHeight)
        layoutBar(in: footerBar, insetLeft: CitoMetrics.settingsInset, insetRight: CitoMetrics.settingsInset,
                  y: (footerHeight - rowHeight) / 2, height: rowHeight, leading: [loginBtn], trailing: [updates])
        root.addSubview(footerBar)

    }

    private func updateSettingsChrome(in root: NSView) -> Bool {
        if let track: SegmentBar = findView(in: root, id: "settings_tab_track"),
           let selected: MenuControl = findView(in: track, id: "settings_tab:\(activeSettingsTab.rawValue)") {
            track.select(selected)
        }
        let login: NSButton? = findView(in: root, id: "settings_launch_at_login")
        let state: NSControl.StateValue = settings?.launch_at_login == true ? .on : .off
        let loginChanged = login?.state != state
        login?.state = state
        login?.isEnabled = !draftEditFenceActive && !isPending("set_launch_at_login")
        let approval = draftRestartRequest != nil
        let updates: MenuControl? = findView(in: root, id: "open_updates")
        let updatesTitle = approval ? "Updates… · Approval Needed" : "Updates…"
        let updatesChanged = updates?.label.stringValue != updatesTitle
        if updatesChanged, let updates {
            updates.clearFeedback(title: updatesTitle, accessibilityLabel: updatesTitle)
            updates.toolTip = approval ? "An update is waiting for restart approval." : nil
        }
        let existing = root.subviews.first { $0.identifier?.rawValue == "settings_error_banner" }
        let notice = mountedUpdates == nil ? visibleSettingsBanner : nil
        let ink = notice?.advisory == true ? CitoPalette.warningText : CitoPalette.dangerText
        guard settingsRoot?.mountedBanner != notice || (existing == nil && notice != nil) else { return loginChanged || updatesChanged }
        settingsRoot?.mountedBanner = notice
        existing?.removeFromSuperview()
        if let message = notice?.message {
            let banner=roundedView(NSRect(x:CitoMetrics.settingsInset,y:368,width:root.bounds.width - 2 * CitoMetrics.settingsInset,height:40),radius:6,color:ink.withAppearanceAlpha(0.10))
            banner.identifier=NSUserInterfaceItemIdentifier("settings_error_banner")
            let label = textLabel(message, .zero, size: CitoMetrics.supportingBodyText, color: ink)
            label.maximumNumberOfLines = 2; label.lineBreakMode = .byWordWrapping
            label.cell?.truncatesLastVisibleLine = true
            label.toolTip = label.stringValue
            label.isSelectable = true
            label.identifier=NSUserInterfaceItemIdentifier("settings_error_label"); banner.addSubview(label)
            let dismiss=MenuControl("Dismiss",frame:NSRect(x:450,y:10,width:22,height:20),symbol:"xmark")
            dismiss.identifier=NSUserInterfaceItemIdentifier("dismiss_settings_error")
            dismiss.style = .subtleHeader
            dismiss.pressed = { [weak self] in
                guard let self else { return }
                let restoreHostError = hostDiagnosticOwnedByBanner
                dismissSettingsBanner()
                if restoreHostError { projectedHostActionOwner = nil }
                rebuildSettingsPanel(tabs: restoreHostError ? [.hubs] : [])
            }
            banner.addSubview(dismiss)
            root.addSubview(banner)
        }
        return true
    }

    @objc private func toggleLaunchAtLogin(_ sender: NSButton) {
        let enabled = sender.state == .on
        // The settings receipt, not the local click, owns the committed value.
        sender.state = settings?.launch_at_login == true ? .on : .off
        guard !sender.isHidden, !draftEditFenceActive, !isPending("set_launch_at_login") else { return }
        emit(["op": "set_launch_at_login", "enabled": enabled])
        sender.isEnabled = !isPending("set_launch_at_login")
    }

    func openSettingsPanel(tab: SettingsTab? = nil, channelHub: String? = nil, activate: Bool = true) {
        ensureSettingsPanel()
        navigateSettings(to: tab, channelHub: channelHub, opening: true)
        if !headless, let window = settingsPanel {
            if activate { presentPanel(window) }
            else { window.orderFront(nil) }
        }
    }

    func disarmSettingsConfirmations() {
        settingsRoot?.hubMenu = nil
        cancelConfirmationSheet(for: settingsPanel)
    }

    func closeSettingsPanel() {
        disarmSettingsConfirmations()
        MenuControl.clearHoverWhere { $0.window === self.settingsPanel }
        settingsVisible = false
        if let request = draftRestartRequest { decideRestart(request, confirm: false) }
        if let updates = mountedUpdates {
            updates.removeFromSuperview()
            rebuild(preservingEditor: true)
        }
        recordingGlobalHotKey = false
        endChannelSettingsSubscription()
        settingsBannerError = nil
        if !hubForm.isOpen { hubForm.error = nil }
        settingsDirty = true
        settingsPanel?.orderOut(nil)
        restoreAccessoryPolicyIfNoWindows()
        emit(["op": "close_settings"])
    }

}
