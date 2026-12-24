import SwiftUI

@MainActor
struct MenuPopoverView: View {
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
        // The backing is not a text color or a substitute for the dark content surface.
        let darkBacking = colorScheme == .dark && !reduceTransparency
        Group {
            if let app = store.app {
                MenuPopoverContent(store: store, app: app, workspace: app.workspace,
                                   openDirectory: openDirectory, openInbox: openInbox, openSettings: openSettings, quit: quit)
            } else {
                Text("Waiting for Cito…").frame(maxWidth: .infinity, minHeight: 40)
            }
        }
        .background {
            if !reduceTransparency { Rectangle().fill(NativeSurfaceTokens.material) }
        }
        .background(NativeSurfaceTokens.opaqueSurface)
        .padding(darkBacking ? 1 / scale : 0)
        .background { if darkBacking { NativeSurfaceTokens.darkVibrancyOnWhite } }
        .frame(width: 360)
        .fixedSize(horizontal: true, vertical: true)
    }
}

@MainActor
private struct MenuPopoverContent: View {
    @ObservedObject var store: MenuStore
    @ObservedObject var app: AppStore
    @ObservedObject var workspace: WorkspaceStore
    let openDirectory: (MenuStore.DirectoryDevice?) -> Void
    let openInbox: () -> Void
    let openSettings: () -> Void
    let quit: () -> Void
    @Environment(\.displayScale) private var scale
    @FocusState private var renameFocused: Bool
    @State private var copyFeedback: SessionRowID?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            separator
            ForEach(Array(store.alertStrips.enumerated()), id: \.offset) { _, strip in
                alertStrip(strip).padding(.horizontal, 12).padding(.vertical, 7)
                separator
            }
            VStack(alignment: .leading, spacing: 3) {
                if store.currentHub == nil { Text("Waiting for an enabled Hub…").foregroundStyle(NativeSurfaceTokens.secondary) }
                ForEach(store.devices) { device in
                    deviceRow(device)
                    if store.expandedDevices.contains(device.id) {
                        ForEach(device.sessions, id: \.menuRowID) { sessionRow($0, device: device) }
                    }
                }
                if store.currentHub != nil { available }
            }.padding(.horizontal, 12).padding(.vertical, 6)
            if let update = app.update, app.candidate != nil || update.progress == .staged {
                separator
                Button {
                    navigate(.updates)
                } label: {
                    Label(update.progress == .staged ? "Update staged…" : "Update available: \(app.candidate?.versionLabel ?? "")",
                          systemImage: "arrow.down.circle")
                }.buttonStyle(.plain).padding(.horizontal, 12).frame(height: 30)
            }
            separator
            footer
        }
        .foregroundStyle(.primary)
        .frame(maxWidth: .infinity, alignment: .leading)
        .onChange(of: store.selectedHub) { _ in copyFeedback = nil }
    }

    private var separator: some View {
        Rectangle().fill(Color(nsColor: .separatorColor)).frame(height: 1 / scale)
            .accessibilityHidden(true)
    }

    private var header: some View {
        HStack(spacing: 8) {
            Circle().fill(store.currentHub?.readiness == .connected ? Color(nsColor: CitoPalette.connectedMark) : NativeSurfaceTokens.secondary)
                .frame(width: 7, height: 7).accessibilityLabel(store.currentHub?.readiness.label ?? "Waiting for a Hub")
            Text("Cito").font(.headline)
            let hubs = app.hubs.filter(\.enabled)
            if hubs.count > 1 {
                Menu {
                    ForEach(hubs, id: \.name) { hub in
                        Button { store.selectHub(hub.name) } label: {
                            if hub.name == store.currentHub?.name { Label(hub.name, systemImage: "checkmark") }
                            else { Text(hub.name) }
                        }
                    }
                } label: { Text(store.currentHub?.name ?? "Hub").lineLimit(1) }
                .menuStyle(.borderlessButton).fixedSize(horizontal: false, vertical: true)
                .accessibilityLabel("Hub: \(store.currentHub?.name ?? "None")")
            } else if let hub = store.currentHub {
                Text(hub.name).lineLimit(1).help(hub.name)
            }
            Spacer(minLength: 2)
            Text("\(store.currentHub?.fleet_active_count ?? store.activeSessionCount) online").monospacedDigit().font(.caption).fixedSize()
            if let hub = store.currentHub {
                options("Hub Options") {
                    if hub.this_mac_human?.state == .attached { Text("This Mac Inbox: Attached ✓") }
                    if let paused = hub.human_paused, inboxRequest(hub, paused: !paused) != nil {
                        Button(paused ? "Resume Inbox" : "Pause Inbox") { setInbox(hub, paused: !paused) }
                            .disabled(app.draftEditFenceActive)
                    }
                    if hub.this_mac_human?.can_detach == true {
                        Button("Detach This Mac…", role: .destructive) { changeAttachment(hub, attach: false) }
                            .disabled(app.draftEditFenceActive)
                    }
                    Button("Channels…") { navigate(.channels, hub: hub.name) }
                    if let action = hub.authenticationAction { Button(action.title) { access(hub, action: action) } }
                    Button("Hub Settings…") { navigate(.hubs, hub: hub.name) }
                }
            }
        }.padding(.horizontal, 12).frame(height: 40)
    }

    @ViewBuilder private func alertStrip(_ strip: MenuStore.AlertStrip) -> some View {
        HStack(spacing: 7) {
            Image(systemName: "exclamationmark.circle").foregroundStyle(.primary).accessibilityHidden(true)
            switch strip {
            case .pendingApprovals(let approvals):
                let approval = store.selectedApproval(in: approvals)
                if approvals.count > 1 || approval == nil {
                    Menu {
                        ForEach(approvals, id: \.id) { request in
                            Button {
                                store.chooseApproval(request.id)
                            } label: {
                                if approval?.id == request.id { Label(approvalLabel(request), systemImage: "checkmark") }
                                else { Text(verbatim: approvalLabel(request)) }
                            }
                        }
                    } label: {
                        let title = approval.map { singleLineDisplayText($0.requester_title ?? $0.hub) }
                        Text(verbatim: title ?? (approvals.count == 1 ? "Choose request" : "Choose among \(approvals.count) requests"))
                            .lineLimit(1)
                    }.accessibilityLabel("Approval request").help(approval.map(approvalLabel) ?? "Choose an approval request")
                } else {
                    Text("Approval pending").font(.callout.weight(.medium))
                }
                Spacer(minLength: 0)
                Button("Review") { if let approval { store.review(approval) } }
                    .disabled(approval == nil).help("Review the selected request and its consequence")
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
                if let name = names.first {
                    let title = names.count == 1
                        ? (app.hub(name)?.readiness.requiresAuthentication == true ? "\(name) needs sign-in" : "\(name) needs attention")
                        : "\(names.count) other Hubs need attention"
                    Button(title) { store.selectHub(name) }.help(names.joined(separator: ", "))
                }
                Spacer(minLength: 0)
            }
        }.controlSize(.small)
    }

    private func approvalLabel(_ approval: ManagementApproval) -> String {
        [approval.hub, approval.requester_title ?? "", approval.settlement.approval_id]
            .map(singleLineDisplayText).filter { !$0.isEmpty }.joined(separator: " · ")
    }

    private func deviceRow(_ device: MenuStore.Device) -> some View {
        let opened = store.expandedDevices.contains(device.id)
        return HStack(spacing: 8) {
            Button {
                if NSEvent.modifierFlags.contains(.option) { store.toggleAllDevices() }
                else { store.toggleDevice(device.id) }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: opened ? "chevron.down" : "chevron.right").font(.caption2).frame(width: 10)
                        .opacity(device.sessions.isEmpty ? 0 : 1)
                    Text(device.title).lineLimit(1)
                    Text("· \(device.sessions.count)").monospacedDigit().fixedSize()
                }.font(.callout.weight(.semibold)).contentShape(Rectangle())
            }.buttonStyle(.plain)
                .disabled(!store.canToggleAllDevices)
                .accessibilityValue(device.sessions.isEmpty ? "No sessions" : "\(device.sessions.count) sessions, \(opened ? "expanded" : "collapsed")")
                .help("\(device.title) · \(device.online ? "Online" : "Offline") · Option-click to expand or collapse all")
            Spacer(minLength: 0)
            if let enabled = device.autoListen {
                Toggle(isOn: Binding(get: { enabled }, set: { store.setAutoListen(device, enabled: $0) })) { Text("Auto") }
                    .toggleStyle(OutlinedToggleStyle(mark: .switch)).controlSize(.mini).fixedSize()
                    .accessibilityLabel("Auto Listen on \(device.title)")
                    .disabled(!device.canManage || app.draftEditFenceActive || (device.id != .thisMac && !device.online))
            }
            if let id = device.hostID {
                let stop = store.stopSnapshot(host: id.wrappedValue)
                options("Options for \(device.title)") {
                    Button("Filter in Quick Search…") {
                        if let filter = store.directoryDevice(device) { openDirectory(filter) }
                    }
                    if let stop {
                        Button("Stop All…", role: .destructive) { app.stopDevice(stop) }.disabled(app.draftEditFenceActive)
                    } else if device.id == .thisMac {
                        Text("Stop All unavailable: the daemon cannot protect a reviewed session list.")
                    }
                }
            }
        }.frame(minHeight: 28)
    }

    private func sessionRow(_ row: FleetEntry, device: MenuStore.Device) -> some View {
        let meta = store.harnesses.first { $0.id == row.harness }
        let title = singleLineDisplayText((row.use_app_title == true ? meta?.display_name : row.display_title) ?? row.title ?? meta?.display_name ?? "Session")
        let canSee = row.can_set_scope && store.currentHub?.supportsSessionVisibility == true
        let editing = store.renaming?.menuRowID == row.menuRowID
        let copied = copyFeedback == row.menuRowID
        return HStack(spacing: 7) {
            MenuPopoverIcon(meta: meta)
            VStack(alignment: .leading, spacing: 2) {
                if editing {
                    TextField("Conversation title", text: Binding(get: { app.drafts[.rename]?.text.wrappedValue ?? "" }, set: { store.editRename($0) }))
                        .focused($renameFocused).onAppear { renameFocused = true }
                        .onSubmit(store.submitRename).onExitCommand(perform: store.cancelRename)
                        .disabled(app.draftEditFenceActive)
                } else {
                    HStack(spacing: 3) {
                        Text(title).font(.callout.weight(.medium)).lineLimit(1)
                        if device.autoListen == true && row.listen_mode == "manual" {
                            Image(systemName: "pin.fill").font(.caption2).accessibilityLabel("Pinned")
                        }
                        if row.availability != "ACTIVE" {
                            Image(systemName: "pause.circle").font(.caption2).accessibilityLabel("Offline")
                        }
                    }.help(title)
                }
                row.menuSubtitle(includeHost: device.id != .thisMac)
            }.frame(maxWidth: .infinity, alignment: .leading)
            if editing {
                Button("Cancel", action: store.cancelRename)
                Button("Save", action: store.submitRename).disabled(app.drafts[.rename]?.dirty != true)
            } else {
                Button {
                    let revision = workspace.clipboardRevision()
                    store.perform(.copyAddress, on: row)
                    if revision != workspace.clipboardRevision() { copyFeedback = row.menuRowID }
                } label: { Label(copied ? "Copied" : "Copy", systemImage: copied ? "checkmark" : "doc.on.doc") }
                    .disabled(row.display_address.isEmpty).help(row.display_address)
                if row.can_message || row.can_rename || row.can_pin || row.can_stop || canSee {
                    options("Actions for \(title)") {
                        if row.can_message { Button("Message…") { store.perform(.message, on: row); if workspace.draft != nil { openDirectory(nil) } }.disabled(app.draftEditFenceActive) }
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
                        if row.can_stop { Button("Stop", role: .destructive) { store.perform(.attachment(.stop), on: row) }.disabled(app.draftEditFenceActive) }
                    }
                }
            }
        }.controlSize(.small).padding(.leading, 14).frame(minHeight: 32)
    }

    private var available: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button {
                store.toggleAvailable()
            } label: {
                Label("AVAILABLE ON THIS MAC", systemImage: store.availableExpanded ? "chevron.down" : "chevron.right")
                    .font(.caption.weight(.semibold)).foregroundStyle(Color.primary.opacity(0.88))
            }.buttonStyle(.plain).accessibilityValue(store.availableExpanded ? "Expanded" : "Collapsed")
            if store.availableExpanded {
                if store.available.isEmpty {
                    Text("No sessions available to listen on this Mac.").font(.caption).foregroundStyle(NativeSurfaceTokens.secondary)
                    HStack {
                        Button("Refresh", action: store.refreshAvailable)
                        Button("Agent Apps…") { navigate(.apps) }
                    }.controlSize(.small)
                }
                ForEach(store.available, id: \.menuCandidateID) { row in
                    let meta = store.harnesses.first { $0.id == row.harness }
                    let title = singleLineDisplayText(row.title.isEmpty ? meta?.display_name ?? "Session" : row.title)
                    HStack {
                        MenuPopoverIcon(meta: meta)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(title).lineLimit(1).help(title)
                            if row.needs_reload == true { Text(row.reload_hint ?? "Reload the app to listen.").font(.caption).foregroundStyle(NativeSurfaceTokens.secondary) }
                            else { Text(row.cwd).font(.caption).foregroundStyle(NativeSurfaceTokens.secondary).lineLimit(1).help(row.cwd) }
                        }
                        Spacer(minLength: 0)
                        if let hub = store.currentHub {
                            Button { listen(row, on: hub) } label: { Label("Listen", systemImage: "plus") }
                                .disabled(!canListen(row, on: hub))
                        }
                    }.controlSize(.small).padding(.leading, 14)
                }
            }
        }.padding(.vertical, 4)
    }

    private var footer: some View {
        let count = workspace.unreadCount ?? 0
        let unread = workspace.unreadCount.map { "\($0) unread across all Hubs" } ?? "Unread count unavailable"
        return HStack(spacing: 6) {
            Button { openDirectory(nil) } label: { Label("Quick Search", systemImage: "magnifyingglass") }
                .keyboardShortcut("k").help("Quick Search (⌘K)")
            Text("⌘K").font(.caption).foregroundStyle(NativeSurfaceTokens.secondary).accessibilityHidden(true)
            Spacer(minLength: 0)
            Button(action: openInbox) {
                HStack(spacing: 3) {
                    if count > 0 { Circle().fill(Color.accentColor).frame(width: 5, height: 5) }
                    Label(count > 0 ? "Inbox (\(count > 99 ? "99+" : String(count)))" : "Inbox", systemImage: "tray")
                        .monospacedDigit()
                }
            }.accessibilityLabel("Inbox, \(unread)").help("Inbox (⌘2) · \(unread)")
            Button(action: openSettings) { Image(systemName: "gearshape").accessibilityLabel("Settings") }.help("Settings (⌘,)")
            Button("Quit", action: quit).help("Quit Cito (⌘Q)")
        }.controlSize(.small).padding(.horizontal, 12).frame(height: 38)
    }

    private func options<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        Menu(content: content) { Image(systemName: "ellipsis").frame(minWidth: 15) }
            .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
            .accessibilityLabel(title).help(title)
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

private struct MenuPopoverIcon: View {
    let meta: HarnessMeta?
    var body: some View {
        Group {
            if let path = meta?.icon_path, let image = NSImage(contentsOfFile: path) {
                Image(nsImage: image).resizable().scaledToFit()
            } else { Image(systemName: meta?.sf_symbol ?? "terminal").font(.caption) }
        }.frame(width: 17, height: 17).accessibilityHidden(true)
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

    func menuSubtitle(includeHost: Bool) -> some View {
        let repoName = repo ?? cwd.map { ($0 as NSString).lastPathComponent }
        let location = [repoName, branch].compactMap { $0 }.filter { !$0.isEmpty }.map(singleLineDisplayText).joined(separator: "/")
        let host = singleLineDisplayText(host_name.split(separator: ".").first.map(String.init) ?? "")
        let rawID = singleLineDisplayText(session_id ?? listener_id)
        let id = rawID.isEmpty ? nil : "#" + String(rawID.prefix(8))
        let full = [location, host, rawID.isEmpty ? "" : "#" + rawID].filter { !$0.isEmpty }.joined(separator: " · ")
        let context = [location, includeHost ? host : ""].filter { !$0.isEmpty }.joined(separator: " · ")
        let detail = [context, id ?? ""].filter { !$0.isEmpty }.joined(separator: " · ")
        return ViewThatFits(in: .horizontal) {
            Text(verbatim: detail).fixedSize(horizontal: true, vertical: false)
            HStack(spacing: 3) {
                Text(verbatim: context).truncationMode(.tail)
                if let id { Text(verbatim: id).monospacedDigit().fixedSize() }
            }
        }.lineLimit(1).font(.caption).foregroundStyle(NativeSurfaceTokens.secondary)
            .help(full).accessibilityElement(children: .ignore).accessibilityLabel(full)
    }
}

private struct MenuCandidateID: Hashable {
    let harness: String
    let session: OpaqueString
}

private extension Candidate {
    var menuCandidateID: MenuCandidateID { .init(harness: harness, session: .init(wrappedValue: session_id)) }
}
