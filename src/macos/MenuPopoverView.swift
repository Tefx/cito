import SwiftUI

@MainActor
struct MenuPopoverView: View {
    static let width: CGFloat = 360
    @ObservedObject var store: MenuStore
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.displayScale) private var scale
    let openDirectory: (MenuStore.DirectoryDevice?) -> Void
    let openInbox: () -> Void
    let openSettings: () -> Void
    let quit: () -> Void

    var body: some View {
        // Back the dark material at its perimeter so its edge survives a white desktop.
        let darkBacking = colorScheme == .dark && !reduceTransparency
        Group {
            if let app = store.app {
                MenuPopoverContent(store: store, app: app, workspace: app.workspace, feedback: app.copyFeedback,
                                   openDirectory: openDirectory, openInbox: openInbox, openSettings: openSettings, quit: quit)
            } else { Text("Waiting for Cito…").frame(maxWidth: .infinity, minHeight: 40) }
        }
        .background { if !reduceTransparency { Rectangle().fill(NativeSurfaceTokens.material) } }
        .background(NativeSurfaceTokens.opaqueSurface)
        .padding(darkBacking ? 1 / scale : 0)
        .background { if darkBacking { NativeSurfaceTokens.darkVibrancyOnWhite } }
        .frame(width: Self.width)
    }
}

@MainActor
private struct MenuPopoverContent: View {
    @ObservedObject var store: MenuStore
    @ObservedObject var app: AppStore
    @ObservedObject var workspace: WorkspaceStore
    @ObservedObject var feedback: CopyFeedback
    let openDirectory: (MenuStore.DirectoryDevice?) -> Void
    let openInbox: () -> Void
    let openSettings: () -> Void
    let quit: () -> Void
    @FocusState private var renameFocused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            Divider()
            ForEach(Array(store.alertStrips.enumerated()), id: \.offset) { _, strip in
                alertStrip(strip).padding(.horizontal, CitoTokens.Spacing.medium).padding(.top, CitoTokens.Spacing.small)
            }
            ViewThatFits(in: .vertical) {
                fleet.fixedSize(horizontal: false, vertical: true)
                ScrollView { fleet }
            }
            Divider()
            footer
        }
    }

    private var fleet: some View {
        VStack(alignment: .leading, spacing: 10) {
            if store.devices.count > 1 {
                Picker("Devices", selection: Binding(get: { store.selectedDevice }, set: { store.selectDevice($0) })) {
                    Text("All Devices").tag(nil as MenuStore.DeviceID?)
                    ForEach(store.devices) { Text(verbatim: $0.title).tag(Optional($0.id)) }
                }.labelsHidden().pickerStyle(.menu).controlSize(.small)
                    .help("Filter devices · \(store.displayedActiveCount) online")
            }
            ForEach(store.displayedDevices) { device in
                CitoCard(header: { deviceHeader(device) }) {
                    if store.expandedDevices.contains(device.id) {
                        VStack(spacing: 0) {
                            ForEach(device.sessions, id: \.menuRowID) { row in
                                sessionRow(row, device: device, showsSeparator: row.menuRowID != device.sessions.last?.menuRowID)
                            }
                        }
                    }
                }
            }
            if let hub = store.currentHub, store.includesSessions(on: .thisMac) {
                available(on: hub)
            } else if store.currentHub == nil {
                Text("Waiting for an enabled Hub…").foregroundStyle(NativeSurfaceTokens.secondary)
            }
        }.padding(.horizontal, CitoTokens.Spacing.medium).padding(.vertical, CitoTokens.Spacing.small)
    }

    private var header: some View {
        let status = app.statusItemPresentation
        let current = store.currentHub
        let tone: CitoTone = status.visualState == .warning ? .warning : current?.readiness == .connected ? .success : .muted
        let shortcut = store.registeredGlobalShortcut == nil ? MenuStore.appShortcutDisplay :
            "\(MenuStore.appShortcutDisplay) · \(store.globalShortcutDisplay)"
        return HStack(spacing: CitoTokens.Spacing.tiny) {
            HStack(spacing: CitoTokens.Spacing.tiny) {
                CitoHealthDot(tone: tone, label: status.accessibilityLabel).accessibilityHidden(true)
                Text("Cito").font(CitoTokens.title)
            }.fixedSize().accessibilityElement(children: .ignore).accessibilityLabel(status.accessibilityLabel).help(status.tooltip)
            let hubs = app.hubs.filter(\.enabled)
            if !hubs.isEmpty {
                Menu {
                    ForEach(hubs, id: \.name) { hub in
                        let summary = [hub.readiness.label, hub.human_paused == true ? "Inbox paused" : nil,
                                       hub.this_mac_human?.state == .detached ? "This Mac detached" : nil].compactMap { $0 }
                        Button { store.selectHub(hub.name) } label: {
                            let title = ([hub.name] + summary).joined(separator: " · ")
                            if hub.name == current?.name { Label(title, systemImage: "checkmark") }
                            else { Text(verbatim: title) }
                        }
                    }
                } label: { Text(verbatim: singleLineDisplayText(current?.name ?? "Hub")).lineLimit(1) }
                .menuStyle(.borderlessButton).lineLimit(1)
                .accessibilityLabel("Hub: \(current?.name ?? "None")")
                .help(current.map { "\($0.name) · \($0.readiness.label) · \(store.displayedActiveCount) online" }
                      ?? "Switch Hubs and check readiness")
            }
            if let hub = current {
                CitoOverflowMenu(label: "Hub Options") {
                    if hub.this_mac_human?.state == .attached { Text("This Mac Inbox: Attached ✓") }
                    if let paused = hub.human_paused, inboxRequest(hub, paused: !paused) != nil {
                        Button(paused ? "Resume Inbox" : "Pause Inbox") { setInbox(hub, paused: !paused) }
                            .disabled(app.draftEditFenceActive)
                    }
                    Button("Channels…") { navigate(.channels, hub: hub.name) }
                    if let action = hub.authenticationAction { Button(action.title) { access(hub, action: action) } }
                    Button("Hub Settings…") { navigate(.hubs, hub: hub.name) }
                    if hub.this_mac_human?.can_detach == true {
                        Divider()
                        Button("Detach This Mac…", role: .destructive) { changeAttachment(hub, attach: false) }
                            .disabled(app.draftEditFenceActive)
                    }
                }.help("Hub Options")
            }
            Spacer(minLength: 0)
            Button { openDirectory(nil) } label: { Label("Search", systemImage: "magnifyingglass") }
                .buttonStyle(CitoGhostActionStyle()).fixedSize().keyboardShortcut("k").help("Quick Search · \(shortcut)")
            Button(action: openSettings) { Label("Settings", systemImage: "gearshape").labelStyle(.iconOnly) }
                .buttonStyle(CitoGhostActionStyle()).fixedSize().help("Settings (⌘,)")
        }.controlSize(.small).padding(.horizontal, CitoTokens.Spacing.medium).frame(height: 40)
    }

    @ViewBuilder private func alertStrip(_ strip: MenuStore.AlertStrip) -> some View {
        switch strip {
        case .pendingApprovals(let approvals):
            needsYou(approvals)
        case .currentHub(let attention):
            let status = [attention.readiness?.label, attention.inboxPaused ? "Inbox paused" : nil,
                          attention.thisMacDetached ? "This Mac detached" : nil].compactMap { $0 }.joined(separator: " · ")
            HStack(spacing: CitoTokens.Spacing.small) {
                CitoHealthDot(tone: .warning, label: status).accessibilityHidden(true)
                Text(verbatim: status).font(CitoTokens.secondary).lineLimit(2).help(status)
                Spacer(minLength: 0)
                if let hub = store.currentHub, hub.name == attention.hub {
                    if let recovery = attention.readiness?.recovery {
                        Button(recovery.title) { access(hub, action: recovery) }
                    } else if attention.thisMacDetached, hub.this_mac_human?.can_attach == true {
                        Button("Attach This Mac") { changeAttachment(hub, attach: true) }.disabled(app.draftEditFenceActive)
                    } else if attention.inboxPaused, inboxRequest(hub, paused: false) != nil {
                        Button("Resume Inbox") { setInbox(hub, paused: false) }.disabled(app.draftEditFenceActive)
                    } else {
                        Button("Channels…") { navigate(.channels, hub: hub.name) }
                    }
                }
            }.controlSize(.small)
        case .otherHubs(let names):
            Menu {
                ForEach(names, id: \.self) { name in Button(name) { store.selectHub(name) } }
            } label: {
                Label(names.count == 1 ? "1 other Hub needs attention" : "\(names.count) other Hubs need attention",
                      systemImage: "exclamationmark.circle").font(CitoTokens.tabular(CitoTokens.secondary))
            }.menuStyle(.borderlessButton).controlSize(.small).help(names.joined(separator: ", "))
        }
    }

    private func needsYou(_ approvals: [ManagementApproval]) -> some View {
        let approval = store.selectedApproval(in: approvals)
        let headline = approval.map { ApprovalHeadline($0, devices: store.approvalDevices(for: $0)) }
        let canDecide = !app.draftEditFenceActive && approval.flatMap { app.hub($0.hub)?.can_manage_trust } == true
        return CitoCard(tone: .warning) {
            CitoDisclosureRow(isExpanded: $store.needsYouExpanded) {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                    if let headline {
                        Text(verbatim: headline.text).font(CitoTokens.body.weight(.semibold))
                            .lineLimit(3).fixedSize(horizontal: false, vertical: true).help(headline.text)
                    }
                    if approvals.count > 1 || approval == nil {
                        Picker("Approval request", selection: Binding(get: { approval?.id }, set: { if let id = $0 { store.chooseApproval(id) } })) {
                            if approval == nil { Text("Choose request").tag(nil as ManagementApproval.ID?) }
                            ForEach(Array(approvals.enumerated()), id: \.element.id) { index, request in
                                Text("\(index + 1). \(approvalLabel(request))").tag(Optional(request.id))
                            }
                        }.pickerStyle(.menu).labelsHidden().lineLimit(1).help(approval.map(approvalLabel) ?? "Choose an approval request")
                    } else if let approval {
                        let context = approvalLabel(approval)
                        Text(verbatim: context).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.warning))
                            .lineLimit(1).help(context)
                    }
                    if let approval, let failure = app.approvalFailure(approval) {
                        let message = "\(failure) Review before trying again."
                        Text(verbatim: message).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.warning))
                            .lineLimit(2).fixedSize(horizontal: false, vertical: true).help(message)
                    }
                    CitoActionBar(leading: {
                        Button("Deny", role: .destructive) { if let approval { store.deny(approval) } }
                            .buttonStyle(CitoGhostActionStyle(tone: .danger)).disabled(!canDecide)
                    }, trailing: {
                        HStack(spacing: CitoTokens.Spacing.tiny) {
                            if headline?.canApproveDirectly == false {
                                Button("Review") { if let approval { store.review(approval) } }
                                    .buttonStyle(CitoPrimaryActionStyle())
                                    .help("Review the full request before approving")
                            } else {
                                Button("Review") { if let approval { store.review(approval) } }
                                    .buttonStyle(CitoGhostActionStyle()).disabled(approval == nil)
                                    .help("Review the full request before deciding")
                                Button("Approve Once") { if let approval { store.approveOnce(approval) } }
                                    .buttonStyle(CitoPrimaryActionStyle()).disabled(!canDecide)
                            }
                        }.fixedSize(horizontal: true, vertical: false)
                    })
                }.controlSize(.small)
            } label: {
                HStack {
                    Text("Needs You").font(CitoTokens.body.weight(.semibold)).accessibilityAddTraits(.isHeader)
                    Spacer(minLength: 0)
                    CitoStatusPill(tone: .warning, text: "\(approvals.count)").accessibilityLabel("\(approvals.count) pending approvals")
                }
            }
        }
    }

    private func approvalLabel(_ approval: ManagementApproval) -> String {
        [approval.hub, approval.requester_title ?? ""].map(singleLineDisplayText).filter { !$0.isEmpty }.joined(separator: " · ")
    }

    private func deviceHeader(_ device: MenuStore.Device) -> some View {
        let opened = store.expandedDevices.contains(device.id)
        let hasRows = store.includesSessions(on: device.id) && !device.sessions.isEmpty
        return HStack(spacing: 8) {
            Button {
                store.toggleDevice(device.id, all: NSEvent.modifierFlags.contains(.option))
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: opened ? "chevron.down" : "chevron.right").font(.caption2.weight(.semibold)).frame(width: 10)
                        .foregroundStyle(CitoTokens.foreground(.muted)).accessibilityHidden(true)
                    Text(verbatim: device.title).lineLimit(1)
                    Text("· \(device.sessions.count)").font(CitoTokens.tabular()).fixedSize()
                }.font(CitoTokens.body.weight(.semibold))
                    .foregroundStyle(hasRows ? Color.primary : CitoTokens.foreground(.muted))
                    .frame(maxWidth: .infinity, minHeight: 32, alignment: .leading).contentShape(Rectangle())
            }.buttonStyle(.plain)
                .disabled(!hasRows)
                .accessibilityLabel("\(device.title), \(device.sessions.count) sessions")
                .accessibilityValue(!hasRows ? "No sessions in this filter" : opened ? "Expanded" : "Collapsed")
                .help("\(device.title) · \(device.online ? "Online" : "Offline") · Option-click to expand or collapse all")
            if let enabled = device.autoListen {
                let canToggle = device.canManage && (device.id == .thisMac || device.online)
                let tone: CitoTone = enabled && canToggle ? .success : .muted
                Toggle("Auto", isOn: Binding(get: { enabled }, set: { store.setAutoListen(device, enabled: $0) }))
                    .toggleStyle(CitoToggleStyle(shape: .slider)).font(CitoTokens.meta.weight(.medium))
                    .foregroundStyle(CitoTokens.foreground(tone)).fixedSize()
                    .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
                    .background(CitoTokens.background(tone), in: Capsule())
                    .accessibilityLabel("Auto Listen on \(device.title)")
                    .help(canToggle ? "Auto Listen on \(device.title)" : "Auto Listen cannot be changed on this device")
                    .disabled(!canToggle || app.draftEditFenceActive)
            }
            if let id = device.hostID {
                let stop = store.stopSnapshot(host: id.wrappedValue)
                CitoOverflowMenu(label: "Options for \(device.title)") {
                    Button("Filter in Quick Search…") { if let filter = store.directoryDevice(device) { openDirectory(filter) } }
                    if let stop {
                        Divider()
                        Button("Stop All…", role: .destructive) { app.stopDevice(stop) }
                            .disabled(app.draftEditFenceActive)
                    }
                }.help("Options for \(device.title)")
            }
        }.frame(height: 32)
    }

    @ViewBuilder private func sessionRow(_ row: FleetEntry, device: MenuStore.Device, showsSeparator: Bool) -> some View {
        let meta = store.harnesses.first { $0.id == row.harness }
        let title = singleLineDisplayText((row.use_app_title == true ? meta?.display_name : row.display_title) ?? row.title ?? meta?.display_name ?? "Session")
        let canSee = row.can_set_scope && store.currentHub?.supportsSessionVisibility == true
        if store.renaming?.menuRowID == row.menuRowID {
            HStack(spacing: CitoTokens.Spacing.small) {
                entityIcon(meta)
                TextField("Conversation title", text: Binding(get: { app.drafts[.rename]?.text.wrappedValue ?? "" }, set: { store.editRename($0) }))
                    .focused($renameFocused).onAppear { renameFocused = true }
                    .onSubmit(store.submitRename).onExitCommand(perform: store.cancelRename)
                    .disabled(app.draftEditFenceActive)
                Button("Cancel", action: store.cancelRename).disabled(app.draftEditFenceActive)
                Button("Save", action: store.submitRename).disabled(app.draftEditFenceActive || app.drafts[.rename]?.dirty != true)
            }.controlSize(.small).frame(height: 38)
        } else {
            CitoInlineRow(title: title, showsSeparator: showsSeparator, leading: {
                entityIcon(meta).frame(height: 38)
            }, trailing: {
                HStack(spacing: CitoTokens.Spacing.tiny) {
                    if device.autoListen == true && row.listen_mode == "manual" {
                        Image(systemName: "pin.fill").accessibilityLabel("Pinned").help("Pinned")
                    }
                    if row.availability != "ACTIVE" {
                        Image(systemName: "pause.circle").accessibilityLabel("Paused or offline").help("Paused or offline")
                    }
                    if !row.display_address.isEmpty { copyButton(row) }
                    if !row.display_address.isEmpty || row.can_message || row.can_rename || row.can_pin || row.can_stop || canSee {
                        sessionActions(row, title: title, canSee: canSee)
                    }
                }.font(CitoTokens.meta).foregroundStyle(CitoTokens.foreground(.muted)).fixedSize()
            }).lineLimit(1).controlSize(.small)
                .help([title, row.menuContext].filter { !$0.isEmpty }.joined(separator: " · "))
        }
    }

    private func copyButton(_ row: FleetEntry) -> some View {
        let result = feedback.result(for: WorkspaceStore.addressCopyKey(row.routeID))
        let label = result == .copied ? "Copied" : result == .failed ? "Copy failed" : "Copy Address"
        return Button { store.perform(.copyAddress, on: row) } label: {
            if let result {
                Image(systemName: result == .copied ? "checkmark" : "exclamationmark.circle").frame(minWidth: 29)
            } else { Text("Copy").frame(minWidth: 29) }
        }.buttonStyle(CitoGhostActionStyle(tone: result == .failed ? .danger : .muted))
            .accessibilityLabel(label).help("\(label): \(row.display_address)")
    }

    private func sessionActions(_ row: FleetEntry, title: String, canSee: Bool) -> some View {
        CitoOverflowMenu(label: "Actions for \(title)") {
            if row.can_message { Button("Message…") { message(row) }.disabled(app.draftEditFenceActive) }
            if !row.display_address.isEmpty { Button("Copy Address") { store.perform(.copyAddress, on: row) } }
            if row.can_rename { Button("Rename…") { store.beginRename(row) }.disabled(app.draftEditFenceActive) }
            if row.can_pin {
                let pinned = row.listen_mode == "manual"
                Button(pinned ? "Unpin" : "Pin") { store.perform(.attachment(pinned ? .unpin : .pin), on: row) }.disabled(app.draftEditFenceActive)
            }
            if canSee {
                Menu("Visibility") {
                    ForEach(SessionVisibility.allCases, id: \.self) { visibility in
                        Button { store.perform(.visibility(visibility), on: row) } label: {
                            if row.scope == visibility.rawValue { Label(visibility.title, systemImage: "checkmark") }
                            else { Text(visibility.title) }
                        }
                    }
                }.disabled(app.draftEditFenceActive)
            }
            if row.can_stop {
                Divider()
                Button("Stop", role: .destructive) { store.perform(.attachment(.stop), on: row) }.disabled(app.draftEditFenceActive)
            }
        }.help("Actions for \(title)")
    }

    private func reloadNotice(_ title: String) -> some View {
        CitoInlineRow(title: title, trailing: {
            Menu {
                ForEach(store.reloadCommands, id: \.self) { command in
                    Button { copyReload(command) } label: { Label(command, systemImage: "doc.on.doc") }
                }
                Button("Open Quick Search…") { openDirectory(nil) }
            } label: {
                Label("Reload", systemImage: "doc.on.doc").foregroundStyle(CitoTokens.foreground(.warning))
            }.menuStyle(.borderlessButton).fixedSize()
        }).controlSize(.small)
    }

    private func copyReload(_ command: String) {
        if !workspace.copyText(command) { app.notice("Could not copy", "Reload command: \(command)") }
    }

    private func available(on hub: Hub) -> some View {
        let groups = store.localDiscoveryGroups
        let total = groups.reduce(0) { $0 + $1.total }
        let reloads = store.reloadCount
        let reloadTitle = reloads == 1 ? "1 needs reload" : "\(reloads) need reload"
        // Allocate the eight preview slots round-robin, then display by app.
        let slots = (0..<8).lazy.flatMap { index in groups.filter { $0.preview.indices.contains(index) }.map(\.id) }
        let shown = Dictionary(grouping: slots.prefix(8), by: { $0 })
        return CitoCard {
            CitoDisclosureRow(isExpanded: Binding(get: { store.availableExpanded }, set: {
                if $0 != store.availableExpanded { store.toggleAvailable() }
            })) {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
                    if reloads > 0 { reloadNotice(reloadTitle) }
                    if total == 0 {
                        Text("No sessions available to listen").font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                        HStack(spacing: CitoTokens.Spacing.small) {
                            Button("Refresh", action: store.refreshAvailable)
                            Button("Agent Apps…") { navigate(.apps) }
                        }.controlSize(.small)
                    }
                    ForEach(groups) { group in
                        if let count = shown[group.id]?.count {
                            let meta = store.harnesses.first { $0.id == group.id }
                            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                                Text("\(meta?.display_name ?? "Session") · \(group.total)")
                                    .font(CitoTokens.tabular().weight(.semibold)).lineLimit(1).accessibilityAddTraits(.isHeader)
                                ForEach(group.preview.prefix(count), id: \.opaqueSessionID) { row in
                                    candidateRow(row, meta: meta, hub: hub)
                                }
                            }
                        }
                    }
                    if total > 8 {
                        Button("More in Quick Search…") { openDirectory(nil) }.buttonStyle(.borderless)
                    }
                }
            } label: {
                HStack(spacing: CitoTokens.Spacing.tiny) {
                    Text("Available on This Mac").font(CitoTokens.body.weight(.semibold))
                    Text("· \(total)").font(CitoTokens.tabular())
                    if !store.availableExpanded, reloads > 0 {
                        Spacer(minLength: 0)
                        CitoStatusPill(tone: .warning, text: reloadTitle).fixedSize()
                    }
                }
            }
        }
    }

    private func candidateRow(_ row: Candidate, meta: HarnessMeta?, hub: Hub) -> some View {
        let title = singleLineDisplayText(row.title.isEmpty ? meta?.display_name ?? "Session" : row.title)
        let detail = row.needs_reload == true ? row.reload_hint ?? "Reload the app to listen." : row.cwd
        return HStack(spacing: 8) {
            entityIcon(meta)
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: title).lineLimit(1).help(title)
                Text(verbatim: detail).font(.caption).foregroundStyle(NativeSurfaceTokens.secondary).lineLimit(1).help(detail)
            }
            Spacer(minLength: 0)
            if row.needs_reload == true, let command = store.reloadCommand(row) {
                Button { copyReload(command) } label: {
                    Label(command, systemImage: "doc.on.doc").font(CitoTokens.opaqueValue)
                        .lineLimit(1).frame(maxWidth: 116, alignment: .trailing).fixedSize(horizontal: true, vertical: false)
                        .foregroundStyle(CitoTokens.foreground(.warning))
                        .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
                        .background(CitoTokens.background(.warning), in: Capsule())
                }.buttonStyle(.borderless)
                    .accessibilityLabel("Copy reload command: \(command)").help("Copy \(command)")
            } else if row.needs_reload != true {
                Button { listen(row, on: hub) } label: { Label("Listen", systemImage: "plus").foregroundStyle(CitoTokens.foreground(.accent)) }.disabled(!canListen(row, on: hub))
            }
        }.controlSize(.small).padding(.leading, 12)
    }

    private func entityIcon(_ meta: HarnessMeta?) -> CitoEntityIcon {
        CitoEntityIcon(iconPath: meta?.icon_path, title: meta?.display_name ?? "Session", tint: meta?.tint,
                       systemImage: meta?.sf_symbol ?? "terminal", size: 18)
    }

    private var footer: some View {
        let unread = workspace.unreadCount.map { "\($0) unread" }
        let unreadHelp = unread.map { "\($0) across all Hubs" } ?? "Unread count unavailable"
        return HStack(spacing: CitoTokens.Spacing.small) {
            Button(unread.map { "Inbox · \($0)" } ?? "Inbox", action: openInbox)
                .accessibilityLabel("Inbox, \(unreadHelp)").help("Inbox (⌘2) · \(unreadHelp)").fixedSize()
            if let update = app.update, app.candidate != nil || update.progress == .staged {
                let version = app.candidate?.versionLabel ?? update.latest_version.map { "v\($0)" }
                let title = version.map { "Update \($0) ↑" } ?? "Update staged…"
                Button(title) { navigate(.updates) }.lineLimit(1)
                    .help(update.progress == .staged ? "Update staged · \(title)" : title)
            }
            Spacer(minLength: 0)
            Button("Quit", action: quit).fixedSize().help("Quit Cito (⌘Q)")
        }.font(CitoTokens.tabular(CitoTokens.secondary)).buttonStyle(.borderless)
            .foregroundStyle(CitoTokens.foreground(.muted)).frame(height: 34)
            .padding(.horizontal, CitoTokens.Spacing.medium)
    }

    private func message(_ row: FleetEntry) {
        store.perform(.message, on: row)
        if workspace.draft != nil { openDirectory(nil) }
    }

    private func navigate(_ tab: SettingsStore.Tab, hub: String? = nil) {
        openSettings()
        app.settings.open(tab: tab, hub: hub)
    }

    private func access(_ hub: Hub, action: HubReadiness.Recovery) {
        if action.hubAction != nil { app.settings.accessHub(hub, action: action) }
        else { navigate(.hubs, hub: hub.name) }
    }

    private func inboxRequest(_ hub: Hub, paused: Bool) -> OutboundRequest? {
        guard hub.readiness == .connected, let authority = hub.action_authority, let node = hub.human_listener_id,
              !node.isEmpty, let revision = hub.human_control_revision else { return nil }
        var fields: [String: Any] = ["hub": hub.name, "expected_authority": authority.wireValue, "expected_node_id": node,
                                    "expected_control_revision": revision, "paused": paused]
        fields["principal_id"] = authority.principal_id
        return .init(.humanInboxUpdate, fields: fields)
    }

    private func setInbox(_ hub: Hub, paused: Bool) {
        guard !app.draftEditFenceActive, let live = store.currentHub, live.name == hub.name,
              ControlFence(live) == ControlFence(hub), live.human_paused == hub.human_paused,
              live.human_listener_id == hub.human_listener_id, live.human_control_revision == hub.human_control_revision,
              let request = inboxRequest(hub, paused: paused) else { return }
        app.submit(request, fence: { [weak app] in
            guard let current = app?.hub(hub.name) else { return nil }
            return ControlFence(current, target: .init(node: current.human_listener_id.map(OpaqueString.init(wrappedValue:)),
                                                       controlRevision: current.human_control_revision.map(Int64.init)))
        })
    }

    private func changeAttachment(_ hub: Hub, attach: Bool) {
        guard !app.draftEditFenceActive, let stamp = hub.action_authority, let attachment = hub.this_mac_human,
              attach ? attachment.can_attach : attachment.can_detach else { return }
        let isCurrent = { [weak app] in
            guard let app, !app.draftEditFenceActive, let live = app.hub(hub.name), live.action_authority == stamp else { return false }
            return live.this_mac_human == attachment
        }
        guard isCurrent() else { return }
        let apply = { [weak app] in
            guard let app, isCurrent() else { return }
            let binding = attachment.binding.map(OutboundRequest.BindingReview.binding) ?? .absent
            app.submit(.setHumanDevice(hub: hub.name, attach: attach, authority: stamp, binding: binding), fence: { [weak app] in
                guard let live = app?.hub(hub.name), let current = live.this_mac_human else { return nil }
                return ControlFence(live, target: .init(binding: current.binding.map(ControlFence.Target.Binding.present) ?? .absent))
            })
        }
        if attach { apply() }
        else {
            app.enqueue(.init(surface: .settings, title: "Detach This Mac?",
                              detail: "Stops delivery on this Mac without pausing the Shared Inbox or changing personal destinations.",
                              acceptTitle: "Detach This Mac", defaultAction: .cancel, destructive: true,
                              isCurrent: isCurrent, complete: { if $0 { apply() } }))
        }
    }

    private func canListen(_ row: Candidate, on hub: Hub) -> Bool {
        !app.draftEditFenceActive && hub.readiness == .connected && row.needs_reload != true &&
            (row.endpoint_pid != nil || store.harnesses.first(where: { $0.id == row.harness })?.pid_bound == false)
    }

    private func listen(_ row: Candidate, on hub: Hub) {
        guard let current = store.currentHub, ControlFence(current) == ControlFence(hub), canListen(row, on: current),
              store.available.contains(row) else { return }
        var fields: [String: Any] = ["hub": hub.name, "harness": row.harness, "session_id": row.session_id, "cwd": row.cwd]
        fields["expected_authority"] = hub.action_authority?.wireValue
        fields["endpoint_pid"] = row.endpoint_pid
        app.submit(.init(.listenSession, fields: fields), fence: { [weak app] in
            app?.hub(hub.name).map { ControlFence($0) }
        })
    }
}

private struct SessionRowID: Hashable {
    let hub: String
    let host: OpaqueString
    let listener: OpaqueString
    let session: OpaqueString?
}

private extension FleetEntry {
    var menuRowID: SessionRowID {
        .init(hub: hub, host: .init(wrappedValue: host_id), listener: .init(wrappedValue: listener_id),
              session: session_id.map(OpaqueString.init(wrappedValue:)))
    }

    var menuContext: String {
        let repoName = repo ?? cwd.map { ($0 as NSString).lastPathComponent }
        let location = [repoName, branch].compactMap { $0 }.map(singleLineDisplayText).filter { !$0.isEmpty }.joined(separator: "/")
        let rawID = singleLineDisplayText(session_id ?? listener_id)
        return [location, rawID.isEmpty ? "" : "#" + rawID].filter { !$0.isEmpty }.joined(separator: " · ")
    }
}

private extension Candidate { var opaqueSessionID: OpaqueString { .init(wrappedValue: session_id) } }
