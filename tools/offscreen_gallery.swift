// Purpose: render production SwiftUI/AppKit content when the desktop is locked.
// Usage: capture_screenshots.py --offscreen; never linked into the companion.
// Effects: reads a fixture on stdin and writes its PNGs. The opted-in native menu orders a fixture window only.
// Requires: macOS 13+, AppKit/SwiftUI, and the in-repo production source files.
import AppKit
import SwiftUI

@main
@MainActor
struct OffscreenGallery {
    private typealias JSON = [String: Any]
    private enum RenderError: Error { case fixture(String), bitmap(String) }

    // Collect the mounted production action without changing SwiftUI's default rendering.
    private struct CaptureButtonStyle: PrimitiveButtonStyle {
        let mounted: (@escaping () -> Void) -> Void

        func makeBody(configuration: Configuration) -> some View {
            DefaultButtonStyle().makeBody(configuration: configuration)
                .onAppear { mounted { configuration.trigger() } }
        }
    }

    static func main() throws {
        let output = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
        guard let shots = try JSONSerialization.jsonObject(with: FileHandle.standardInput.readDataToEndOfFile()) as? [JSON] else {
            throw RenderError.fixture("Expected an array of shots")
        }
        NSApplication.shared.setActivationPolicy(.prohibited)
        for shot in shots {
            try render(shot, into: output)
            // Exercise transient and scrolled-out controls without replacing any gallery scenario.
            guard !CommandLine.arguments.contains("--single-shot"),
                  let key = shot["key"] as? String, ["b03", "c02", "d03"].contains(key) else { continue }
            for dark in [false, true] {
                let directory = output.appendingPathComponent(dark ? "controls/dark" : "controls/light")
                try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
                var sample = shot
                sample["dark"] = dark
                if key == "b03" { sample["publication"] = true }
                if key == "d03" { sample["width"] = 680; sample["height"] = 960; sample["key"] = "sharing"; sample["filename"] = "sharing" }
                try render(sample, into: directory)
            }
        }
    }

    private static func render(_ shot: JSON, into output: URL) throws {
        guard let key = shot["key"] as? String, let width = shot["width"] as? Int, let height = shot["height"] as? Int,
              let state = shot["state"] as? JSON, let response = shot["response"] as? JSON else { throw RenderError.fixture("Malformed shot") }
        let filename = shot["filename"] as? String ?? key
        let appearance: NSAppearance.Name = shot["dark"] as? Bool == true ? .darkAqua : .aqua
        if let path = shot["app_icon"] as? String {
            guard let icon = NSImage(contentsOfFile: path) else { throw RenderError.fixture(path) }
            try renderArtwork(icon, strip: key == "i02", filename: filename, width: width, height: height,
                              output: output, appearance: appearance)
            return
        }
        let now = Date(timeIntervalSince1970: 1_780_000_000)
        var writes: [OutboundRequest.Prepared] = []
        let app = AppStore(now: { now }, writer: { action, _, _ in writes.append(action) },
                           browserOpener: { _, completion in completion(true) })
        let workspace = app.workspace
        func receive(_ fields: JSON) throws {
            let frame = try JSONDecoder().decode(IncomingFrame.Envelope.self, from: JSONSerialization.data(withJSONObject: fields))
            guard frame.frame != nil else { throw RenderError.fixture(key) }
            app.receive(frame)
        }
        func receiveReadback(_ frame: JSON? = nil) throws {
            guard let request = writes.last?.requestID else { throw RenderError.fixture(key) }
            try receive((frame ?? response).merging(["request_id": request]) { _, actual in actual })
        }
        try receive(state)
        let content: AnyView
        var actions: [() -> Void] = []
        let capture = CaptureButtonStyle { actions.append($0) }
        var showedSettings = false
        var outboundAlert: NSAlert?
        let shotSurface = shot["surface"] as? String
        switch shotSurface == "Popover" ? "a" : shotSurface == "Inbox" ? "c" : key.first {
        case "g":
            content = AnyView(HowCitoWorksView(close: {}))
        case "h":
            content = AnyView(QuickSearchView.searchHelp.popoverContent)
        case "a":
            if key.hasPrefix("menu-") {
                guard app.menu.currentHub?.name == "work" else { throw RenderError.fixture(key) }
                if key == "menu-empty-auto-expanded" {
                    guard app.menu.availableExpanded, app.menu.availableAutoListenHint != nil else {
                        throw RenderError.fixture("Discovery must expand automatically with Auto off and no listeners")
                    }
                } else {
                    let local = app.menu.devices.first { $0.id == .thisMac }?.sessions ?? []
                    guard app.menu.inboxVisibilityGuide?.inbox?.scope == "self", local.count == 3,
                          local.filter(app.menu.showsOnlyMeIndicator).count == 2, !app.menu.availableExpanded else {
                        throw RenderError.fixture("Expected two private listening rows without expanding discovery")
                    }
                    for device in app.menu.devices where device.id != .thisMac && app.menu.expandedDevices.contains(device.id) {
                        app.menu.toggleDevice(device.id)
                    }
                }
            }
            if key == "a04" || key == "a06" {
                guard let other = app.pendingApprovals.first(where: { $0.settlement.approval_id == "approval-follow-up" }) else {
                    throw RenderError.fixture(key)
                }
                app.menu.chooseApproval(other.id)
                for device in app.menu.devices where !device.sessions.isEmpty && !app.menu.expandedDevices.contains(device.id) {
                    app.menu.toggleDevice(device.id)
                }
                if !app.menu.availableExpanded { app.menu.toggleAvailable() }
            }
            if key == "a18" {
                app.menu.setAllDevicesExpanded(false)
                if !app.menu.availableExpanded { app.menu.toggleAvailable() }
                let pending = app.menu.available.filter { $0.needs_reload == true }
                guard app.menu.availableExpanded, app.menu.reloadCount == 2, pending.count == 2,
                      pending.compactMap(app.menu.reloadCommand) == ["/reload"] else {
                    throw RenderError.fixture("Expected both a declared reload command and restart-only guidance")
                }
            }
            if key == "a07", app.statusItemPresentation.visualState != .warning || app.approvalAttentionCount != 1 {
                throw RenderError.fixture("Expected approval-only ambient warning")
            }
            if key == "a08", let remote = app.menu.devices.first(where: { $0.hostID?.wrappedValue == "device-west" }) {
                app.menu.selectDevice(remote.id)
                guard app.menu.displayedActiveCount == 1, app.menu.expandedDevices == [remote.id] else {
                    throw RenderError.fixture("Expected selected remote only")
                }
            }
            if key == "a09" || key == "a10" {
                app.menu.setAllDevicesExpanded(false)
                let foldFleet = shot["fold_fleet"] as? Bool == true
                if !foldFleet { app.menu.toggleDevice(.thisMac) }
                if app.menu.availableExpanded { app.menu.toggleAvailable() }
                let attention = key == "a10"
                let status = app.statusItemPresentation
                guard app.menu.devices.flatMap(\.sessions).count == 9,
                      app.menu.expandedDevices == (foldFleet ? [] : [.thisMac]),
                      app.menu.devices.contains(where: { $0.id != .thisMac && $0.canManage && $0.autoListen == true }),
                      app.pendingApprovals.count == (attention ? 1 : 0),
                      status.visualState == (attention ? .warning : .active), status.badgeText == "2" else {
                    throw RenderError.fixture(key)
                }
                if !foldFleet {
                    let badge = NSHostingView(rootView: HStack(spacing: 4) {
                        Image(nsImage: CitoStatusIcon.image(status.visualState))
                        Text(status.badgeText ?? "").font(.system(size: 12, weight: .semibold).monospacedDigit())
                    }.padding(6).background(Color(nsColor: CitoPalette.canvas)))
                    badge.appearance = NSAppearance(named: appearance)
                    let size = badge.fittingSize
                    badge.frame.size = CGSize(width: ceil(size.width), height: ceil(size.height))
                    try snapshot(badge, key: filename + "-status", output: output, appearance: appearance)
                }
            }
            if key == "a12" {
                guard let row = app.menu.devices.flatMap(\.sessions).first(where: { $0.use_app_title == true }),
                      let name = app.menu.harness(row.harness)?.display_name,
                      row.menuTitle(harnessDisplayName: name) == "\(name) session #a31f",
                      let approval = app.pendingApprovals.first, ApprovalHeadline.requester(approval.requester_title) == nil,
                      !app.menu.approvalHeadline(for: approval).canApproveDirectly else { throw RenderError.fixture(key) }
            }
            if key == "a11" {
                guard app.menu.devices.contains(where: { $0.title == "Spare Laptop" && $0.sessions.isEmpty && $0.canManage }),
                      app.menu.devices.flatMap(\.sessions).filter({ $0.title == "Release Review" }).count == 2 else {
                    throw RenderError.fixture("Expected duplicate sessions and a manageable zero-session device")
                }
                app.menu.setAllDevicesExpanded(true)
            }
            let renameIDs = ["a13": "this-mac", "a14": "device-west", "a15": "device-empty", "a16": "device-west"]
            if let id = renameIDs[key] {
                app.menu.setAllDevicesExpanded(key == "a13")
                guard let device = app.menu.devices.first(where: { $0.hostID?.wrappedValue == id }),
                      app.menu.expandedDevices.contains(device.id) == (key == "a13"),
                      device.sessions.isEmpty == (key == "a15"), app.menu.canBeginDeviceRename(device) else {
                    throw RenderError.fixture(key)
                }
                app.menu.beginDeviceRename(device)
                guard app.menu.isEditingDevice(device),
                      app.drafts[.deviceRename]?.text.wrappedValue == device.name?.prefill else {
                    throw RenderError.fixture("Device rename did not open with its effective name")
                }
                app.menu.editDeviceRename(key == "a13" ? "Studio Workstation" : key == "a14" ? "" : "Travel Laptop")
                guard app.menu.canSubmitDeviceRename else { throw RenderError.fixture("Rename draft not editable") }
                if key == "a16" {
                    guard let frame = shot["interaction"] as? JSON else { throw RenderError.fixture(key) }
                    app.menu.submitDeviceRename()
                    try receiveReadback(frame)
                    guard app.menu.deviceRename?.failure != nil, app.drafts[.deviceRename]?.text.wrappedValue == "Travel Laptop" else {
                        throw RenderError.fixture("The failed rename must retain its draft")
                    }
                }
            } else if key == "a17" {
                guard let legacy = app.menu.devices.first(where: { $0.hostID?.wrappedValue == "device-west" }),
                      !legacy.supportsRename else { throw RenderError.fixture("Expected a device on an older Hub") }
                app.menu.selectDevice(legacy.id)
                app.menu.setAllDevicesExpanded(false)
            }
            content = AnyView(MenuPopoverView(store: app.menu, openDirectory: { _ in }, openInbox: {}, openSettings: {}, quit: {}))
        case "b":
            if key == "b01" || key == "b10" {
                var query = workspace.query
                query.text = OpaqueString(wrappedValue: response["query"] as? String ?? "")
                workspace.changeQuery(query)
            }
            workspace.open()
            try receiveReadback()
            if key == "b04" { workspace.selectDeviceScope(.device(.init(wrappedValue: "device-west"))) }
            if key == "b06" {
                guard let human = workspace.peers.first(where: { $0.harness == "human" }), !workspace.canMessage(human) else {
                    throw RenderError.fixture("Expected non-messageable Human")
                }
                workspace.selectDirectory(.peer(.init(wrappedValue: human.scoped_id)))
            }
            if ["b02", "b03", "b07", "b08", "b09"].contains(key), let peer = workspace.peers.first {
                workspace.selectDirectory(.peer(.init(wrappedValue: peer.scoped_id)))
                if !["b02", "b08"].contains(key), let hub = peer.hub {
                    workspace.openComposer(hub: hub, target: peer.scoped_id, display: peer.directoryCopyAddress)
                    workspace.editComposer("The release review is ready. Please verify the rollback test before proceeding.")
                    if ["b07", "b09"].contains(key), let other = workspace.peers.dropFirst().first {
                        workspace.selectDirectory(.peer(.init(wrappedValue: other.scoped_id)))
                    }
                    if shot["publication"] as? Bool == true {
                        workspace.sendComposer()
                        guard let request = writes.last?.requestID else { throw RenderError.fixture(key) }
                        try receive(["op": "composer_result", "source_op": "send_signal", "request_id": request,
                                     "hub": hub, "signal_id": "personal:sent", "ok": true, "committed": true,
                                     "maintenance_warning": "Message sent; local sent history could not be refreshed"])
                        guard workspace.lastSent?.advisory != nil else { throw RenderError.fixture(key) }
                    }
                }
            }
            if key == "b12" || key == "b13" {
                let id = OpaqueString(wrappedValue: "device-west")
                if key == "b13" { workspace.selectDeviceScope(.device(id)) }
                guard let name = shot["device_name"] as? String,
                      let peer = workspace.visiblePeers.first(where: { $0.host_id == id.wrappedValue }),
                      workspace.deviceName(for: peer) == name, workspace.deviceTitle(id) == name,
                      key != "b13" || (workspace.selectedDeviceScope == .device(id) && workspace.visiblePeers.count < workspace.peers.count) else {
                    throw RenderError.fixture("Directory must show the renamed device")
                }
                workspace.selectDirectory(.peer(.init(wrappedValue: peer.scoped_id)))
            }
            let directory = QuickSearchView(store: workspace, copyAddress: { _ in false }, close: {})
            if key == "b10" || key == "b11" {
                guard workspace.directoryCoverage?.status == .ok, workspace.visiblePeers.isEmpty, workspace.visibleCandidates.isEmpty,
                      (workspace.query != .init()) == (key == "b10") else { throw RenderError.fixture(key) }
                workspace.showSettings = { showedSettings = true }
                content = AnyView(directory.buttonStyle(capture))
            } else { content = AnyView(directory) }
        case "c", "o":
            if let raw = response["activity_filter"] as? String, let filter = ActivityFilter(rawValue: raw) {
                var query = workspace.query
                query.filter = filter
                query.hub = response["activity_hub"] as? String ?? ""
                query.text = .init(wrappedValue: response["activity_query"] as? String ?? "")
                workspace.changeQuery(query)
            }
            workspace.open(mode: .activity)
            try receiveReadback()
            if key == "c11" {
                guard workspace.query.hub == "personal", !workspace.queryPending,
                      !workspace.activityRows.isEmpty, workspace.activityRows.allSatisfy({ $0.hub == workspace.query.hub }) else {
                    throw RenderError.fixture("Expected settled Activity scoped to the selected Hub")
                }
            }
            if key.hasPrefix("outbound-empty-") {
                guard workspace.activity != nil, workspace.activityRows.isEmpty, !workspace.queryPending else {
                    throw RenderError.fixture("Expected a confirmed empty Activity view")
                }
                content = AnyView(InboxView(store: workspace, app: app))
                break
            }
            guard let row = workspace.activityRows.first else { throw RenderError.fixture(key) }
            workspace.selectActivity(.init(row))
            if ["c03", "c07"].contains(key) {
                workspace.reply(to: row)
                workspace.editComposer("I can verify the rollback before the release.")
            }
            if key == "c04" {
                guard let review = workspace.bulkReview(.clearHistory),
                      review.effect == .clearHistory(hidden: workspace.activityRows.count,
                                                     acknowledged: workspace.activityRows.filter(\.unread).count),
                      review.effect == .clearHistory(hidden: 3, acknowledged: 2) else { throw RenderError.fixture(key) }
                workspace.confirmBulk(review)
                guard let request = app.confirmation else { throw RenderError.fixture(key) }
                let (alert, primary, cancel) = AppShell.makeConfirmationAlert(request)
                guard primary === cancel else { throw RenderError.fixture(key) }
                alert.icon = NSImage(systemSymbolName: "exclamationmark.triangle", accessibilityDescription: "Warning")
                alert.layout()
                try snapshot(alert.window.contentView!, key: key, output: output, appearance: appearance)
                return
            }
            if ["c08", "c09", "c10"].contains(key) {
                let approvals = key == "c08" ? app.pendingApprovals : app.approvals.recent
                guard approvals.count == 1, let approval = approvals.first,
                      key == "c08" ? !app.menu.approvalHeadline(for: approval).canApproveDirectly
                                   : approval.settlement.execution_status == (key == "c09" ? .superseded : .committed) else {
                    throw RenderError.fixture(key)
                }
                workspace.reviewApproval(approval)
                guard workspace.selectedActivity == .init(row) else { throw RenderError.fixture("Review dropped Activity context") }
            }
            switch key {
            case "inbox-auth-and-reply-guard":
                let draft = "Yes — discovery is live at https://work.example.com/.well-known/openid-configuration."
                guard workspace.authRecoveryBanner?.action.title == "Sign In…", row.hub == "work",
                      workspace.composeFromActivity(row, action: .reply) else { throw RenderError.fixture(key) }
                workspace.editComposer(draft)
                guard workspace.draft?.text == draft, let note = workspace.composerVisibilityNotice,
                      note.canSetEveryone, note.message.contains("up to 7 days") else { throw RenderError.fixture(key) }
            case "outbound-sent":
                let cues = workspace.recipientDiscriminators
                guard workspace.activityRows.prefix(2).compactMap({ cues[.init($0)] }) == ["reviewer", "builder"] else {
                    throw RenderError.fixture("Expected distinct recipient cues for a shared short address")
                }
            case "outbound-follow-up":
                guard workspace.composeFromActivity(row, action: .followUp) else { throw RenderError.fixture(key) }
                workspace.editComposer("Thanks for checking the rollback. Can you also verify the migration on a fresh install?")
            case "outbound-unavailable", "outbound-hub-offline":
                guard (row.followUpTarget != nil) == (key == "outbound-hub-offline"),
                      workspace.activityPrimaryAction(for: row)?.enabled == false,
                      workspace.followUpExplanation(for: row) != nil else { throw RenderError.fixture(key) }
            case "outbound-details":
                guard row.deliveryReceiptLabel == "Accepted · live stream" else { throw RenderError.fixture(key) }
            case "outbound-all":
                guard row.outbound == true, row.activitySenderIconID.flatMap(app.menu.harness) != nil,
                      workspace.activityPrimaryAction(for: row) == nil else { throw RenderError.fixture(key) }
            case "outbound-clear-sent", "outbound-clear-for-me", "outbound-clear-all":
                guard workspace.bulkReview(.markRead) == nil, let review = workspace.bulkReview(.clearHistory) else {
                    throw RenderError.fixture(key)
                }
                workspace.confirmBulk(review)
                guard let request = app.confirmation else { throw RenderError.fixture(key) }
                let (alert, primary, cancel) = AppShell.makeConfirmationAlert(request)
                guard primary === cancel else { throw RenderError.fixture(key) }
                outboundAlert = alert
            default: break
            }
            let showDetails = ["c05", "outbound-details"].contains(key)
            if showDetails || (width < 720 && ["outbound-unavailable", "outbound-hub-offline"].contains(key)) {
                content = AnyView(InboxReader(store: workspace, app: app, copyFeedback: app.copyFeedback, item: row,
                                              compose: { _ in }, details: .constant(showDetails)))
            } else { content = AnyView(InboxView(store: workspace, app: app)) }
        default:
            let tab: SettingsStore.Tab = switch key {
            case "d02", "d10", "d16", "d18", "d22", "d23": .channels
            case "d03", "d06", "d07", "d08", "d09", "d11", "d15", "d19", "d20", "d25", "d26", "d27", "sharing",
                 "settings-hub-manage-oidc": .hubs
            default: .apps
            }
            app.settings.open(tab: tab, hub: key == "d18" ? "work" : "personal")
            try receiveReadback()
            if let browserURL = shot["login_browser"] as? String {
                guard tab == .hubs, let hub = app.hub("work"), let action = hub.authenticationAction else {
                    throw RenderError.fixture("Expected an interactive sign-in Hub for \(key)")
                }
                app.settings.accessHub(hub, action: action)
                try receiveReadback(["op": "login_browser", "hub": hub.name, "source_op": "hub_action", "url": browserURL])
                guard app.settings.hubAuthState(for: hub.name)?.browserURL?.absoluteString == browserURL else {
                    throw RenderError.fixture("No pending browser handoff for \(key)")
                }
            }
            if key == "d18" {
                guard app.settings.tabIsHealthy(.channels), let inbox = app.settings.sharedInbox, inbox.canSetScope,
                      app.hub(inbox.hub)?.auth_mode == "oidc", inbox.scope.flatMap(SessionVisibility.init(rawValue:)) != nil else {
                    throw RenderError.fixture("Expected a healthy paired destination and editable Shared Inbox visibility")
                }
            }
            if key == "settings-apps-first-run" {
                guard app.settings.inspectedConfiguredAppCount == 0,
                      app.settings.gettingStartedSteps?.map(\.complete) == [false, true, false],
                      app.settings.firstSignalStep == nil else { throw RenderError.fixture(key) }
            }
            if key == "d05", let first = app.settings.apps.first { app.settings.openFirstSignalGuide(for: first.id) }
            if key == "d03" {
                let endpoint = "https://studio.example.com"
                app.settings.editHub(.init(name: "", key: "url"), text: endpoint, original: "")
                app.settings.previewHubName(for: .init(endpoint))
                guard let request = writes.last?.requestID else { throw RenderError.fixture(key) }
                try receive(["op": "hub_invite", "source_op": "paste_hub_invite", "request_id": request,
                             "config": ["url": endpoint, "resolved_name": "studio"]])
            }
            if ["d11", "d25", "d26"].contains(key) {
                guard let invite = shot["invite_url"] as? String, let frame = shot["interaction"] as? JSON else { throw RenderError.fixture(key) }
                app.settings.reviewInvite(invite)
                try receiveReadback(frame)
                guard app.settings.invite?.canJoin == true, app.settings.invite?.usesInviteToken == true,
                      app.settings.joinTrust == .untrusted else { throw RenderError.fixture(key) }
                if key == "d26" {
                    app.settings.joinTrust = .trusted
                    guard app.settings.joinTrust == .trusted else { throw RenderError.fixture(key) }
                }
            }
            let updateSheet = UpdateSheetView(store: app.settings, app: app, close: {})
            if ["d12", "d13", "d14"].contains(key) {
                _ = app.settings.openDiagnosticSheet(.updates)
                if key != "d12" {
                    guard let frame = shot["interaction"] as? JSON else { throw RenderError.fixture(key) }
                    if key == "d13" { app.settings.checkForUpdates() }
                    else {
                        guard let candidate = app.candidate else { throw RenderError.fixture(key) }
                        app.settings.install(candidate, confirmedMajor: false)
                    }
                    try receiveReadback(frame)
                }
                let expected: AppStore.UpdateFailure = key == "d12" ? .unspecified : key == "d13" ? .check : .install
                guard app.settings.updateRecovery == expected, updateSheet.offersManualDownload == (key != "d13") else {
                    throw RenderError.fixture(key)
                }
            }
            if key == "d15" {
                guard app.settings.hostName?.env_override == true, let hub = app.hub("personal"),
                      hub.can_manage_trust == false, hub.management_policy != nil else { throw RenderError.fixture(key) }
            }
            if key == "d16" || key == "d23" {
                let services = app.settings.channels(.service)
                guard services.count == 1, let service = services.first,
                      app.settings.hubServicePresentationState(service) == .summary(changeTitle: "Replace Credentials"),
                      service.can_configure_hub == true, service.supports_outbound_only == true,
                      service.inbound_mode_env == "outbound_only" else {
                    throw RenderError.fixture("Expected one ready Hub Service with environment-managed Delivery Mode")
                }
            }
            content = switch key {
            case "d16", "d23": AnyView(SettingsChannelsView(store: app.settings, app: app, openHubSettings: { _, _ in })
                .buttonStyle(capture))
            case "sharing": AnyView(SettingsHubsView(store: app.settings, app: app))
            case "d15": AnyView(SettingsHubsView(store: app.settings, app: app, managementExpanded: true))
            case "d03": AnyView(SettingsHubEditor(store: app.settings, app: app, original: nil))
            case "settings-hub-manage-oidc":
                if let hub = app.hub("work"), app.settings.managedInbox(for: hub)?.scope == "self",
                   hub.defaultSessionScope == .onlyMe, app.settings.canCopyHubInvite(hub) {
                    AnyView(ZStack(alignment: .bottom) {
                        SettingsAndUpdateView(store: app.settings, app: app, openUpdates: {})
                            .overlay(.black.opacity(0.24))
                        SettingsHubEditor(store: app.settings, app: app, original: hub)
                            .clipShape(RoundedRectangle(cornerRadius: 12))
                            .overlay { RoundedRectangle(cornerRadius: 12).strokeBorder(CitoTokens.hairline) }
                            .shadow(radius: 16, y: 6).padding(.bottom, CitoTokens.Spacing.page)
                    })
                } else { throw RenderError.fixture(key) }
            case "d08", "d20": AnyView(SettingsHubEditor(store: app.settings, app: app, original: app.hub("work")))
            case "d09", "d11", "d25", "d26": AnyView(SettingsHubEditor(store: app.settings, app: app, original: nil, reviewRequested: key != "d09"))
            case "d04", "d12", "d13", "d14", "d21": AnyView(updateSheet)
            default: AnyView(SettingsAndUpdateView(store: app.settings, app: app, openUpdates: {}))
            }
        }
        let opaque = shot["opaque"] as? Bool == true
        let host = NSHostingView(rootView: content)
        let window = NSWindow(contentRect: .init(x: 0, y: 0, width: width, height: height),
                              styleMask: key == "a17" ? [.titled] : [.borderless], backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: appearance)
        let surface = NSVisualEffectView(frame: window.contentView!.bounds)
        surface.material = .popover
        surface.blendingMode = .withinWindow
        surface.state = .active
        if opaque { window.contentView = host }
        else {
            let base = NSView(frame: window.contentView!.bounds)
            surface.autoresizingMask = [.width, .height]
            base.addSubview(surface)
            base.addSubview(host)
            window.contentView = base
        }
        let h = height == 0 ? ceil(host.fittingSize.height) : CGFloat(height)
        window.setContentSize(.init(width: width, height: Int(h)))
        host.frame = window.contentView!.bounds
        host.layoutSubtreeIfNeeded()
        if key == "c11" || key == "d27" {
            let value = key == "c11" ? workspace.query.text.wrappedValue : app.settings.hostName?.configured
            guard let value, !value.isEmpty else { throw RenderError.fixture("Missing focus field value for \(key)") }
            try focusField(value, in: host, window: window)
        }
        if key == "a06" {
            guard let scroll = fleetScroll(in: host), let document = scroll.documentView,
                  document.bounds.height > scroll.contentView.bounds.height else {
                throw RenderError.fixture("Dense fleet must overflow its own viewport")
            }
            let clip = scroll.contentView
            let y = document.isFlipped ? document.frame.maxY - clip.bounds.height : document.frame.minY
            clip.scroll(to: NSPoint(x: clip.bounds.minX, y: y))
            scroll.reflectScrolledClipView(clip)
        }
        if key == "d16" || key == "d23" {
            RunLoop.main.run(until: Date().addingTimeInterval(0.06))
            guard actions.count == 1, let open = actions.popLast() else {
                throw RenderError.fixture("Expected one Replace Credentials action, got \(actions.count)")
            }
            let requestCount = writes.count
            open()
            RunLoop.main.run(until: Date().addingTimeInterval(0.06))
            guard actions.count == 1, writes.count == requestCount else {
                throw RenderError.fixture("Expected the editor's Cancel action without a request")
            }
        }
        if key == "a17" {
            try captureLegacyMenu(in: window, output: output.appendingPathComponent(filename + ".png"))
        } else if let alert = outboundAlert {
            // Native sheets can be wider than a compact parent. Preserve both
            // the requested Inbox geometry and the alert's natural point size.
            alert.window.appearance = NSAppearance(named: appearance)
            alert.icon = NSImage(systemSymbolName: "exclamationmark.triangle", accessibilityDescription: "Warning")
            alert.layout()
            let parent = try bitmap(window.contentView!, key: filename, appearance: appearance)
            let dialog = try bitmap(alert.window.contentView!, key: filename, appearance: appearance)
            let backdrop = NSHostingView(rootView: ZStack(alignment: .top) {
                Image(nsImage: image(parent)).overlay(.black.opacity(0.24))
                Image(nsImage: image(dialog))
                    .background(Color(nsColor: .windowBackgroundColor), in: RoundedRectangle(cornerRadius: 12))
                    .overlay { RoundedRectangle(cornerRadius: 12).strokeBorder(Color(nsColor: CitoPalette.hairline)) }
                    .padding(.top, 6)
            }.frame(width: max(parent.size.width, dialog.size.width), height: parent.size.height)
              .background(Color(nsColor: CitoPalette.canvas)))
            backdrop.frame.size = .init(width: max(parent.size.width, dialog.size.width), height: parent.size.height)
            try snapshot(backdrop, key: filename, output: output, appearance: appearance)
        } else { try snapshot(window.contentView!, key: filename, output: output, appearance: appearance) }
        if key == "b10" || key == "b11" {
            guard actions.count == 1, let recover = actions.first else {
                throw RenderError.fixture("Expected one Directory recovery action, got \(actions.count)")
            }
            recover()
            if key == "b10" {
                guard workspace.query == .init(), workspace.queryPending, let page = shot["interaction"] as? JSON else {
                    throw RenderError.fixture("Reset Filters did not query the full inventory")
                }
                try receiveReadback(page)
                guard !workspace.visiblePeers.isEmpty else { throw RenderError.fixture("Reset Filters returned no sessions") }
            } else if !showedSettings || !app.settings.isOpen || app.settings.tab != .apps {
                throw RenderError.fixture("Set Up Agent Apps did not open Apps settings")
            }
        }
        actions.removeAll()
        window.orderOut(nil)
    }

    private static func captureLegacyMenu(in window: NSWindow, output: URL) throws {
        guard CGPreflightScreenCaptureAccess(), NSScreen.main?.backingScaleFactor == 2 else {
            throw RenderError.fixture("Native menu capture requires preauthorized Screen Recording and a 2× desktop")
        }
        let app = NSApplication.shared
        let caller = NSWorkspace.shared.frontmostApplication
        let pid = ProcessInfo.processInfo.processIdentifier
        func ownWindows() -> [[String: Any]] {
            (CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID) as? [[String: Any]] ?? [])
                .filter { $0[kCGWindowOwnerPID as String] as? Int32 == pid }
        }
        window.isReleasedWhenClosed = false
        window.center()
        app.setActivationPolicy(.accessory)
        app.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
        defer {
            window.orderOut(nil)
            if caller?.processIdentifier != pid { caller?.activate(options: [.activateIgnoringOtherApps]) }
        }
        var result: Result<Void, Error>?
        func stop() {
            app.stop(nil)
            if let wake = NSEvent.otherEvent(with: .applicationDefined, location: .zero, modifierFlags: [],
                timestamp: 0, windowNumber: 0, context: nil, subtype: 0, data1: 0, data2: 0) {
                app.postEvent(wake, atStart: true)
            }
        }
        let center = NotificationCenter.default
        let tracking = center.addObserver(forName: NSMenu.didBeginTrackingNotification, object: nil, queue: .main) { note in
            MainActor.assumeIsolated {
                guard let menu = note.object as? NSMenu else { return }
                // Capture on the menu's tracking loop after its window is composited.
                let timer = Timer(timeInterval: 0.2, repeats: false) { _ in
                    MainActor.assumeIsolated {
                        result = Result {
                            let labels = menu.items.map(\.title)
                            let overlays = ownWindows().filter { ($0[kCGWindowLayer as String] as? Int ?? 0) >= NSWindow.Level.popUpMenu.rawValue }
                            guard labels.contains("Copy Device Name"), labels.contains(where: { $0.hasPrefix("Filter in Quick Search") }),
                                  !labels.contains(where: { $0.hasPrefix("Rename Device") }), overlays.count == 1,
                                  let id = overlays.first?[kCGWindowNumber as String] as? Int else {
                                throw RenderError.fixture("Expected one open older-Hub device options menu; got \(labels)")
                            }
                            let capture = Process()
                            capture.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
                            capture.arguments = ["-x", "-o", "-l\(id)", output.path]
                            try capture.run()
                            capture.waitUntilExit()
                            guard capture.terminationStatus == 0 else { throw RenderError.bitmap("Native menu window \(id)") }
                        }
                        menu.cancelTracking()
                        stop()
                    }
                }
                RunLoop.main.add(timer, forMode: .eventTracking)
            }
        }
        defer { center.removeObserver(tracking) }
        // The filtered fixture keeps This Mac above the one remote device.
        // Press the remote row's options button without moving the system pointer.
        let point = NSPoint(x: 326, y: window.contentView!.bounds.height - 149)
        let events = try [NSEvent.EventType.leftMouseDown, .leftMouseUp].map { type in
            guard let event = NSEvent.mouseEvent(with: type, location: point, modifierFlags: [],
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber, context: nil,
                eventNumber: 0, clickCount: 1, pressure: 1) else { throw RenderError.fixture("Could not open the device options menu") }
            return event
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(250)) {
            events.forEach { app.postEvent($0, atStart: false) }
        }
        let timeout = Timer(timeInterval: 3, repeats: false) { _ in MainActor.assumeIsolated { stop() } }
        RunLoop.main.add(timeout, forMode: .common)
        defer { timeout.invalidate() }
        app.run()
        guard let result else { throw RenderError.fixture("No native device options menu began tracking") }
        try result.get()
    }

    private static func renderArtwork(_ icon: NSImage, strip: Bool, filename: String, width: Int, height: Int,
                                      output: URL, appearance: NSAppearance.Name) throws {
        let states = StatusItemPresentation.VisualState.allCases
        let size: CGFloat = strip ? 20 : 88
        let host = NSHostingView(rootView: HStack(spacing: strip ? 34 : 25) {
            if !strip {
                VStack(spacing: 10) {
                    Image(nsImage: icon).resizable().frame(width: size, height: size)
                    Text("AppIcon").font(.caption)
                }
            }
            ForEach(states.indices, id: \.self) { index in
                let state = states[index]
                VStack(spacing: 10) {
                    Image(nsImage: CitoStatusIcon.image(state)).renderingMode(.template).resizable()
                        .frame(width: size, height: size).foregroundStyle(Color.primary)
                    if !strip { Text(String(describing: state).capitalized).font(.caption) }
                }
            }
        }.frame(width: CGFloat(width), height: CGFloat(height)).background(Color(nsColor: .windowBackgroundColor)))
        host.frame.size = CGSize(width: width, height: height)
        try snapshot(host, key: filename, output: output, appearance: appearance)
    }

    private static func focusField(_ value: String, in view: NSView, window: NSWindow) throws {
        func fields(in view: NSView) -> [NSTextField] {
            if let field = view as? NSTextField, field.isEditable, field.stringValue == value { return [field] }
            return view.subviews.flatMap(fields(in:))
        }
        RunLoop.main.run(until: Date().addingTimeInterval(0.06))
        let matches = fields(in: view)
        guard matches.count == 1, let field = matches.first,
              window.makeFirstResponder(field), let editor = field.currentEditor(), window.firstResponder === editor else {
            throw RenderError.fixture("Could not focus the mounted field with value \(value)")
        }
        editor.selectedRange = NSRange(location: value.utf16.count, length: 0)
    }

    private static func fleetScroll(in view: NSView) -> NSScrollView? {
        (view as? NSScrollView) ?? view.subviews.lazy.compactMap(fleetScroll(in:)).first
    }

    private static func image(_ bitmap: NSBitmapImageRep) -> NSImage {
        let result = NSImage(size: bitmap.size)
        result.addRepresentation(bitmap)
        return result
    }

    private static func bitmap(_ view: NSView, key: String, appearance: NSAppearance.Name) throws -> NSBitmapImageRep {
        let bounds = view.bounds
        guard bounds.width > 0, bounds.height > 0,
              let image = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(bounds.width * 2), pixelsHigh: Int(bounds.height * 2),
                                           bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .calibratedRGB,
                                           bytesPerRow: 0, bitsPerPixel: 0) else { throw RenderError.bitmap(key) }
        image.size = bounds.size
        view.appearance = NSAppearance(named: appearance)
        view.layoutSubtreeIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.06))
        view.cacheDisplay(in: bounds, to: image)
        return image
    }

    private static func snapshot(_ view: NSView, key: String, output: URL, appearance: NSAppearance.Name) throws {
        let data = try bitmap(view, key: key, appearance: appearance)
        guard let png = data.representation(using: .png, properties: [:]) else { throw RenderError.bitmap(key) }
        try png.write(to: output.appendingPathComponent(key + ".png"), options: .withoutOverwriting)
    }
}
