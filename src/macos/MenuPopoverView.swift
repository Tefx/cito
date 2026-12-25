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
                VStack(alignment: .leading, spacing: 4) {
                    alertStrip(strip)
                    if case .pendingApprovals(let approvals) = strip,
                       let approval = store.selectedApproval(in: approvals), let failure = app.approvalFailure(approval) {
                        Text(verbatim: failure + " Review before trying again.").font(CitoTokens.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }.padding(.horizontal, 12).padding(.vertical, 4)
                Divider()
            }
            navigationRail
            Divider()
            ViewThatFits(in: .vertical) {
                fleet.fixedSize(horizontal: false, vertical: true)
                ScrollView { fleet }
            }
            if let update = app.update, app.candidate != nil || update.progress == .staged {
                Divider()
                let title = update.progress == .staged ? "Update staged…" : "Update available: \(app.candidate?.versionLabel ?? "")"
                Button { navigate(.updates) } label: { Label(title, systemImage: "arrow.down.circle") }
                    .monospacedDigit().buttonStyle(.plain).padding(12)
            }
            Divider()
            Button("Quit", action: quit).buttonStyle(.plain).foregroundStyle(NativeSurfaceTokens.secondary)
                .help("Quit Cito (⌘Q)").frame(maxWidth: .infinity, alignment: .trailing).padding(12)
        }
    }

    private var fleet: some View {
        VStack(alignment: .leading, spacing: 4) {
            if store.devices.count > 1 {
                Picker("Devices", selection: Binding(get: { store.selectedDevice }, set: { store.selectDevice($0) })) {
                    Text("All Devices").tag(nil as MenuStore.DeviceID?)
                    ForEach(store.devices) { Text(verbatim: $0.title).tag(Optional($0.id)) }
                }.pickerStyle(.menu).controlSize(.small)
            }
            ForEach(store.displayedDevices) { device in
                deviceRow(device)
                if store.expandedDevices.contains(device.id) {
                    ForEach(device.sessions, id: \.menuRowID) { sessionRow($0, device: device) }
                }
            }
            if let hub = store.currentHub, store.selectedDevice == nil || store.selectedDevice == .thisMac {
                if store.reloadCount > 0 { reloadNotice }
                available(on: hub)
            } else if store.currentHub == nil {
                Text("Waiting for an enabled Hub…").foregroundStyle(NativeSurfaceTokens.secondary)
            }
        }.padding(.horizontal, 12).padding(.vertical, 8)
    }

    private var header: some View {
        let status = app.statusItemPresentation
        let current = store.currentHub
        return HStack(spacing: 8) {
            Label { Text("Cito").font(CitoTokens.title) } icon: {
                Image(nsImage: CitoStatusIcon.image(status.visualState)).renderingMode(.template)
            }.accessibilityLabel(status.accessibilityLabel).help(status.tooltip)
            let hubs = app.hubs.filter(\.enabled)
            if let readiness = current?.readiness {
                Circle().fill(CitoTokens.foreground(readiness == .connected ? .success : .muted)).frame(width: 6, height: 6)
                    .accessibilityLabel(readiness.label).help(readiness.label)
            }
            if hubs.count > 1 {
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
                } label: { Text(current?.name ?? "Hub").lineLimit(1) }
                .menuStyle(.borderlessButton).fixedSize(horizontal: false, vertical: true)
                .accessibilityLabel("Hub: \(current?.name ?? "None")").help("Switch Hubs and check readiness")
            } else if let current { Text(current.name).lineLimit(1).help(current.name) }
            Spacer(minLength: 2)
            Text("\(store.displayedActiveCount) online").font(CitoTokens.tabular()).fixedSize()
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
        }.padding(.horizontal, 12).frame(height: 40)
    }

    @ViewBuilder private func alertStrip(_ strip: MenuStore.AlertStrip) -> some View {
        HStack(spacing: 7) {
            Image(systemName: "exclamationmark.circle").foregroundStyle(.primary).accessibilityHidden(true)
            switch strip {
            case .pendingApprovals(let approvals):
                let approval = store.selectedApproval(in: approvals)
                VStack(alignment: .leading, spacing: 0) {
                    Text(approvals.count == 1 ? "1 approval pending" : "\(approvals.count) approvals pending")
                        .font(.callout.weight(.medium)).monospacedDigit()
                    if approvals.count > 1 || approval == nil {
                        Picker("Approval request", selection: Binding(get: { approval?.id }, set: { if let id = $0 { store.chooseApproval(id) } })) {
                            if approval == nil { Text("Choose request").tag(nil as ManagementApproval.ID?) }
                            ForEach(approvals, id: \.id) { Text(verbatim: approvalLabel($0)).tag(Optional($0.id)) }
                        }.pickerStyle(.menu).labelsHidden().help(approval.map(approvalLabel) ?? "Choose an approval request")
                    }
                }
                Spacer(minLength: 0)
                Button("Review") { if let approval { store.review(approval) } }
                    .buttonStyle(.borderedProminent).disabled(approval == nil)
                    .help("Review the selected request and its consequence")
                Button("Deny", role: .destructive) { if let approval { store.deny(approval) } }
                    .disabled(app.draftEditFenceActive || approval.flatMap { app.hub($0.hub)?.can_manage_trust } != true)
                    .help("Deny the selected request")
            case .currentHub(let attention):
                let parts = [attention.readiness?.label, attention.inboxPaused ? "Inbox paused" : nil,
                             attention.thisMacDetached ? "This Mac detached" : nil].compactMap { $0 }
                Text(parts.joined(separator: " · ")).font(.callout).fixedSize(horizontal: false, vertical: true)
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
            case .otherHubs(let names):
                if names.count > 1 {
                    Menu("\(names.count) other Hubs need attention") {
                        ForEach(names, id: \.self) { name in Button(name) { store.selectHub(name) } }
                    }.menuStyle(.borderlessButton).monospacedDigit().help(names.joined(separator: ", "))
                } else if let name = names.first { Button("\(name) needs attention") { store.selectHub(name) } }
            }
        }.controlSize(.small)
    }

    private func approvalLabel(_ approval: ManagementApproval) -> String {
        [approval.hub, approval.requester_title ?? "", approval.settlement.approval_id]
            .map(singleLineDisplayText).filter { !$0.isEmpty }.joined(separator: " · ")
    }

    private func deviceRow(_ device: MenuStore.Device) -> some View {
        let opened = store.expandedDevices.contains(device.id)
        let hasRows = store.includesSessions(on: device.id) && !device.sessions.isEmpty
        return HStack(spacing: 8) {
            Button {
                if NSEvent.modifierFlags.contains(.option) { store.toggleAllDevices() }
                else { store.toggleDevice(device.id) }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: opened ? "chevron.down" : "chevron.right").font(.caption2).frame(width: 10)
                        .foregroundStyle(CitoTokens.foreground(.muted)).opacity(hasRows ? 1 : 0)
                    Text(device.title).lineLimit(1)
                    Text("· \(device.sessions.count)").monospacedDigit().fixedSize()
                }.font(.callout.weight(.semibold)).contentShape(Rectangle())
            }.buttonStyle(.plain)
                .disabled(!hasRows)
                .accessibilityValue(!hasRows ? "No sessions in this filter" : "\(device.sessions.count) sessions, \(opened ? "expanded" : "collapsed")")
                .help("\(device.title) · Option-click to expand or collapse all")
            Spacer(minLength: 0)
            CitoStatusPill(tone: device.online ? .success : .muted, text: device.online ? "Online" : "Offline").fixedSize()
            Group {
                if let enabled = device.autoListen, device.canManage, device.id == .thisMac || device.online {
                    Toggle("Auto", isOn: Binding(get: { enabled }, set: { store.setAutoListen(device, enabled: $0) }))
                        .toggleStyle(.switch).controlSize(.small)
                        .accessibilityLabel("Auto Listen on \(device.title)").disabled(app.draftEditFenceActive)
                } else {
                    Text("Auto: \(device.autoListen.map { $0 ? "On" : "Off" } ?? "—")")
                        .font(CitoTokens.meta).foregroundStyle(NativeSurfaceTokens.secondary)
                        .help("Auto Listen is unavailable on this device")
                }
            }.fixedSize().frame(width: 80, alignment: .trailing)
            if let id = device.hostID {
                let stop = store.stopSnapshot(host: id.wrappedValue)
                CitoOverflowMenu(label: "Options for \(device.title)") {
                    Button("Filter in Quick Search…") { if let filter = store.directoryDevice(device) { openDirectory(filter) } }
                    if let stop {
                        Divider()
                        Button("Stop All Sessions on \(device.title)…", role: .destructive) { app.stopDevice(stop) }
                            .disabled(app.draftEditFenceActive)
                    }
                }.help("Options for \(device.title)")
            }
        }.frame(minHeight: 28)
    }

    private func sessionRow(_ row: FleetEntry, device: MenuStore.Device) -> some View {
        let meta = store.harnesses.first { $0.id == row.harness }
        let title = singleLineDisplayText((row.use_app_title == true ? meta?.display_name : row.display_title) ?? row.title ?? meta?.display_name ?? "Session")
        let canSee = row.can_set_scope && store.currentHub?.supportsSessionVisibility == true
        let editing = store.renaming?.menuRowID == row.menuRowID
        let result = feedback.result(for: WorkspaceStore.addressCopyKey(row.scoped_id))
        let copyLabel = result == .copied ? "Copied" : result == .failed ? "Copy failed" : "Copy Address"
        return HStack(spacing: 8) {
            entityIcon(meta)
            VStack(alignment: .leading, spacing: 2) {
                if editing {
                    TextField("Conversation title", text: Binding(get: { app.drafts[.rename]?.text.wrappedValue ?? "" }, set: { store.editRename($0) }))
                        .focused($renameFocused).onAppear { renameFocused = true }
                        .onSubmit(store.submitRename).onExitCommand(perform: store.cancelRename)
                        .disabled(app.draftEditFenceActive)
                } else {
                    HStack(spacing: 3) {
                        Text(title).font(.callout.weight(.medium)).lineLimit(1)
                        if device.autoListen == true && row.listen_mode == "manual" { Image(systemName: "pin.fill").accessibilityLabel("Pinned") }
                        if row.availability != "ACTIVE" { Image(systemName: "pause.circle").accessibilityLabel("Offline") }
                    }.font(.caption2).help(title)
                }
                row.menuSubtitle
            }.frame(maxWidth: .infinity, alignment: .leading)
            if editing {
                Button("Cancel", action: store.cancelRename)
                Button("Save", action: store.submitRename).disabled(app.drafts[.rename]?.dirty != true)
            } else {
                if !row.display_address.isEmpty {
                    Button { store.perform(.copyAddress, on: row) } label: {
                        Label(copyLabel, systemImage: result == .copied ? "checkmark" : result == .failed ? "exclamationmark.circle" : "doc.on.doc")
                            .labelStyle(.iconOnly).padding(4).contentShape(Rectangle())
                    }.buttonStyle(.borderless).help("\(copyLabel): \(row.display_address)")
                }
                if !row.display_address.isEmpty || row.can_message || row.can_rename || row.can_pin || row.can_stop || canSee {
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
                                    Button {
                                        store.perform(.visibility(visibility), on: row)
                                    } label: {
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
            }
        }.controlSize(.small).padding(.leading, 14).frame(minHeight: 32)
    }

    private var reloadNotice: some View {
        CitoInlineRow(title: "\(store.reloadCount) need reload", trailing: {
            Menu {
                ForEach(store.reloadCommands, id: \.self) { command in
                    Button { copyReload(command) } label: { Label(command, systemImage: "doc.on.doc") }
                }
                Button("Open Quick Search…") { openDirectory(nil) }
            } label: {
                Label("Reload", systemImage: "doc.on.doc").foregroundStyle(CitoTokens.foreground(.accent))
            }.menuStyle(.borderlessButton).fixedSize()
        }).controlSize(.small)
    }

    private func copyReload(_ command: String) {
        if !workspace.copyText(command) { app.notice("Could not copy", "Reload command: \(command)") }
    }

    private func available(on hub: Hub) -> some View {
        let groups = store.localDiscoveryGroups
        let total = groups.reduce(0) { $0 + $1.total }
        // Allocate the eight preview slots round-robin, then display by app.
        let slots = (0..<8).lazy.flatMap { index in groups.filter { $0.preview.indices.contains(index) }.map(\.id) }
        let shown = Dictionary(grouping: slots.prefix(8), by: { $0 })
        return DisclosureGroup(isExpanded: Binding(get: { store.availableExpanded }, set: {
            if $0 != store.availableExpanded { store.toggleAvailable() }
        })) {
            if total == 0 {
                CitoInlineRow(title: "No sessions available to listen", trailing: {
                    Button("Refresh", action: store.refreshAvailable)
                    CitoOverflowMenu(label: "Discovery options") { Button("Agent Apps…") { navigate(.apps) } }.help("Discovery options")
                }).controlSize(.small)
            }
            ForEach(groups) { group in
                let meta = store.harnesses.first { $0.id == group.id }
                Text("\(meta?.display_name ?? group.id) · \(group.total)").font(.caption.weight(.semibold)).monospacedDigit()
                    .frame(maxWidth: .infinity, alignment: .leading).accessibilityAddTraits(.isHeader)
                ForEach(group.preview.prefix(shown[group.id]?.count ?? 0), id: \.opaqueSessionID) { row in
                    candidateRow(row, meta: meta, hub: hub)
                }
            }
            if total > 8 {
                Button("More in Quick Search…") { openDirectory(nil) }.buttonStyle(.borderless)
            }
        } label: {
            Text("Available on This Mac · \(total)").font(.caption.weight(.semibold)).monospacedDigit()
        }.disclosureGroupStyle(LegibleDisclosureStyle()).padding(.vertical, 4)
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
                    Label(command, systemImage: "doc.on.doc").foregroundStyle(CitoTokens.foreground(.accent)).lineLimit(1)
                }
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

    private var navigationRail: some View {
        let status = app.statusItemPresentation
        let unread = workspace.unreadCount == nil ? "Unread count unavailable" : "\(status.unreadCount) unread across all Hubs"
        let appHint = MenuStore.appShortcutDisplay
        let shortcut = store.registeredGlobalShortcut == nil ? appHint : "\(appHint) · \(store.globalShortcutDisplay)"
        return VStack(spacing: 4) {
            HStack(spacing: 8) {
                let title = status.badgeText.map { "Inbox (\($0))" } ?? "Inbox"
                Button(action: openInbox) { Label(title, systemImage: "tray").monospacedDigit() }
                    .accessibilityLabel("Inbox, \(unread)").help("Inbox (⌘2) · \(unread)")
                Button { openDirectory(nil) } label: { Label("Quick Search", systemImage: "magnifyingglass") }
                    .keyboardShortcut("k").help("Quick Search · \(shortcut)").frame(maxWidth: .infinity)
                Button(action: openSettings) { Label("Settings", systemImage: "gearshape") }.help("Settings (⌘,)")
            }.controlSize(.small)
            Text(verbatim: shortcut).font(.caption).foregroundStyle(NativeSurfaceTokens.secondary)
        }.padding(.horizontal, 12).padding(.vertical, 8)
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

    var menuSubtitle: some View {
        let repoName = repo ?? cwd.map { ($0 as NSString).lastPathComponent }
        let location = [repoName, branch].compactMap { $0 }.filter { !$0.isEmpty }.map(singleLineDisplayText).joined(separator: "/")
        let rawID = singleLineDisplayText(session_id ?? listener_id)
        let id = rawID.isEmpty ? nil : "#" + String(rawID.prefix(8))
        let full = [location, rawID.isEmpty ? "" : "#" + rawID].filter { !$0.isEmpty }.joined(separator: " · ")
        return HStack(spacing: 4) {
            if !location.isEmpty { Text(verbatim: location).truncationMode(.tail) }
            if let id { Text(verbatim: location.isEmpty ? id : "· \(id)").monospacedDigit().fixedSize() }
        }.lineLimit(1).font(.caption).foregroundStyle(NativeSurfaceTokens.secondary)
            .help(full).accessibilityElement(children: .ignore).accessibilityLabel(full)
    }
}

private extension Candidate { var opaqueSessionID: OpaqueString { .init(wrappedValue: session_id) } }
