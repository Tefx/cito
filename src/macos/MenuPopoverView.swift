import SwiftUI

@MainActor
struct MenuPopoverView: View {
    static let width: CGFloat = 360
    @ObservedObject var store: MenuStore
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    let openDirectory: (MenuStore.DirectoryDevice?) -> Void
    let openInbox: () -> Void
    let openSettings: () -> Void
    let quit: () -> Void
    var openHowCitoWorks: () -> Void = {}

    var body: some View {
        Group {
            if let app = store.app {
                MenuPopoverContent(store: store, app: app, workspace: app.workspace, settings: app.settings, feedback: app.copyFeedback,
                                   openDirectory: openDirectory, openInbox: openInbox, openSettings: openSettings, quit: quit,
                                   openHowCitoWorks: openHowCitoWorks)
            } else { Text("Waiting for Cito…").frame(maxWidth: .infinity, minHeight: 40) }
        }
        .background { if !reduceTransparency { Rectangle().fill(CitoTokens.surfaceMaterial) } }
        .background(CitoTokens.surfaceBackground)
        .frame(width: Self.width)
    }
}

@MainActor
private struct MenuPopoverContent: View {
    @ObservedObject var store: MenuStore
    @ObservedObject var app: AppStore
    @ObservedObject var workspace: WorkspaceStore
    @ObservedObject var settings: SettingsStore
    @ObservedObject var feedback: CopyFeedback
    let openDirectory: (MenuStore.DirectoryDevice?) -> Void
    let openInbox: () -> Void
    let openSettings: () -> Void
    let quit: () -> Void
    let openHowCitoWorks: () -> Void
    @FocusState private var renameFocused: Bool
    @FocusState private var deviceRenameFocused: Bool
    @State private var revealCloud = false
    @State private var messageFailure: String?

    var body: some View {
        CitoFittedHeightLayout {
            header
            Divider()
            if let guide = store.inboxVisibilityGuide {
                inboxVisibilityStrip(guide)
                    .padding(.horizontal, CitoTokens.Spacing.medium).padding(.top, CitoTokens.Spacing.small)
            }
            ForEach(Array(store.alertStrips.enumerated()), id: \.offset) { _, strip in
                alertStrip(strip).frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, CitoTokens.Spacing.medium).padding(.top, CitoTokens.Spacing.tiny)
            }
            if let messageFailure {
                CitoBanner(tone: .warning, message: messageFailure,
                           secondary: .init(title: "Dismiss", perform: { self.messageFailure = nil }))
                    .padding(.horizontal, CitoTokens.Spacing.medium).padding(.top, CitoTokens.Spacing.tiny)
            }
            CitoFittedHeightLayout.flexible(
                ScrollViewReader { proxy in
                    ScrollView { fleet }
                        .onChange(of: revealCloud) { requested in
                            guard requested else { return }
                            proxy.scrollTo(MenuStore.DeviceID.cloudRemoteMCP, anchor: .top)
                            revealCloud = false
                        }
                        .onChange(of: deviceRenameFocused) { focused in
                            if focused, let key = store.deviceRename?.key { proxy.scrollTo(key) }
                        }
                }
            )
            Divider()
            footer
        }
        .onChange(of: store.currentHub?.name) { _ in messageFailure = nil }
    }

    private var fleet: some View {
        let devices = store.displayedDevices
        let nameCounts = Dictionary(grouping: store.devices) { $0.title.lowercased() }.mapValues(\.count)
        let labels = devices.flatMap { device in
            device.sessions.map { row in
                SessionPresentation.fleetLabel(row, harnessDisplayName: store.harness(row.harness)?.display_name)
            }
        }
        let disambiguations = SessionPresentation.disambiguations(labels)
        let descriptions = Dictionary(zip(devices.flatMap(\.sessions).map(\.menuRowID), zip(labels, disambiguations)),
                                      uniquingKeysWith: { first, _ in first })
        let visibleSessions = devices.lazy.filter { store.expandedDevices.contains($0.id) }.flatMap(\.sessions)
        return VStack(alignment: .leading, spacing: 10) {
            if let edit = store.sessionRename, !visibleSessions.contains(where: store.isEditingSession) {
                CitoBanner(tone: .warning, message: edit.feedback ?? (edit.saving ? "Saving conversation title…" :
                    "The conversation with your rename draft is not in this view."),
                           secondary: store.canCancelRename ? .init(title: "Discard Draft", perform: store.cancelRename) : nil)
            }
            if let edit = store.deviceRename, !devices.contains(where: store.isEditingDevice) {
                CitoBanner(tone: .warning, message: edit.failure?.message ?? "The device with your rename draft is not in this view.",
                           secondary: store.canCancelDeviceRename ? .init(title: "Discard Draft", perform: store.cancelDeviceRename) : nil)
            }
            let filter = store.deviceFilterMenu
            if store.devices.count > 1 || store.cloudRemoteMCP != nil {
                deviceFilter(filter)
            }
            ForEach(devices) { device in
                let expanded = store.expandedDevices.contains(device.id)
                let edit = store.isEditingDevice(device) ? store.deviceRename : nil
                CitoCollapsibleCard(isExpanded: expanded || edit != nil, bottomInset: 0) {
                    deviceHeader(device, title: deviceTitle(device, nameCounts: nameCounts), opened: expanded)
                } content: {
                    if let edit { deviceRenameEditor(edit).id(edit.key) }
                    if expanded {
                        ForEach(device.sessions, id: \.menuRowID) { row in
                            if let (label, detail) = descriptions[row.menuRowID] {
                                sessionRow(row, title: label.title, detail: detail, device: device,
                                           showsSeparator: row.menuRowID != device.sessions.last?.menuRowID)
                            }
                        }
                    }
                }
                .id(device.id)
            }
            if let hub = store.currentHub, store.includesSessions(on: .thisMac) {
                available(on: hub)
            } else if store.currentHub == nil {
                Text("Waiting for an enabled Hub…").foregroundStyle(CitoTokens.foreground(.muted))
            }
        }.padding(.horizontal, CitoTokens.Spacing.medium).padding(.vertical, CitoTokens.Spacing.tiny)
    }

    private func deviceFilter(_ filter: CitoFilterMenuModel<MenuStore.DeviceID?>) -> some View {
        let selected = store.selectedDevice
        let title = filter.sections.lazy.flatMap(\.choices).first { $0.id == selected }?.title ?? filter.reset.title
        return CitoFilterMenu(title: title, accessibilityTitle: "Filter devices", isActive: selected != nil, showsActiveBackground: true) {
            deviceFilterChoice(filter.reset)
            if filter.showsResetDivider { Divider() }
            ForEach(Array(filter.sections.enumerated()), id: \.offset) { index, section in
                if index > 0 { Divider() }
                if let title = section.title { Text(verbatim: title) }
                ForEach(section.choices) { deviceFilterChoice($0) }
            }
            if let cloud = store.cloudRemoteMCP {
                Divider()
                // The store's filter choices are physical devices. Reveal the hosted group
                // in All Devices rather than presenting Cloud as a selectable computer.
                Button("Show \(cloud.title)") {
                    store.selectDevice(filter.reset.id)
                    if !store.expandedDevices.contains(cloud.id) { store.toggleDevice(cloud.id) }
                    revealCloud = true
                }
            }
        }.help("Filter devices · \(store.displayedActiveCount) online")
    }

    private func deviceFilterChoice(_ choice: CitoFilterMenuModel<MenuStore.DeviceID?>.Choice) -> some View {
        Button { store.selectDevice(choice.id) } label: {
            if store.selectedDevice == choice.id { Label(choice.title, systemImage: "checkmark") }
            else { Text(verbatim: choice.title) }
        }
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
            CitoOverflowMenu(label: "Cito Options") {
                if let hub = current {
                    if hub.this_mac_human?.state == .attached { Text("This Mac Inbox: Attached ✓") }
                    if let paused = hub.human_paused, inboxRequest(hub, paused: !paused) != nil {
                        Button(paused ? "Resume Inbox" : "Pause Inbox") { setInbox(hub, paused: !paused) }
                            .disabled(app.draftEditFenceActive)
                    }
                    if let inbox = store.inboxVisibilityControl {
                        Menu("Inbox Visibility") {
                            ForEach(SessionVisibility.allCases, id: \.self) { scope in
                                Button { store.setInboxVisibility(scope, from: inbox) } label: {
                                    if inbox.scope == scope.rawValue { Label(scope.title, systemImage: "checkmark") }
                                    else { Text(scope.title) }
                                }
                            }
                        }.disabled(app.draftEditFenceActive)
                    }
                    Button("Channels…") { navigate(.channels, hub: hub.name) }
                    if settings.hubAuthState(for: hub.name) != nil { Button("Signing In…") {}.disabled(true) }
                    else if let action = hub.authenticationAction { Button(action.title) { access(hub, action: action) } }
                    Button("Hub Settings…") { navigate(.hubs, hub: hub.name) }
                    if hub.this_mac_human?.can_detach == true {
                        Divider()
                        Button("Detach This Mac…", role: .destructive) { changeAttachment(hub, attach: false) }
                            .disabled(app.draftEditFenceActive)
                    }
                    Divider()
                }
                Button(HowCitoWorksView.menuTitle, action: openHowCitoWorks)
            }.help("Cito Options")
            Spacer(minLength: 0)
            Button { openDirectory(nil) } label: { Label("Search", systemImage: "magnifyingglass") }
                .buttonStyle(CitoGhostActionStyle()).fixedSize().keyboardShortcut("k").help("Quick Search · \(shortcut)")
            Button(action: openSettings) { Label("Settings", systemImage: "gearshape").labelStyle(.iconOnly) }
                .buttonStyle(CitoGhostActionStyle()).fixedSize().help("Settings (⌘,)")
        }.controlSize(.small).padding(.horizontal, CitoTokens.Spacing.large).frame(height: 40)
    }

    private func inboxVisibilityStrip(_ guide: MenuStore.InboxVisibilityGuide) -> some View {
        let palette = CitoTokens.palette(.warning)
        let shape = RoundedRectangle(cornerRadius: CitoTokens.Radius.card)
        return VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            HStack(alignment: .firstTextBaseline, spacing: CitoTokens.Spacing.small) {
                Image(systemName: "lock").accessibilityHidden(true)
                Text(verbatim: guide.message).frame(maxWidth: .infinity, alignment: .leading)
                    .fixedSize(horizontal: false, vertical: true)
                Button { store.dismissInboxVisibilityGuide(guide) } label: { Image(systemName: "xmark") }
                    .buttonStyle(CitoGhostActionStyle()).accessibilityLabel("Dismiss Inbox visibility guide").help("Dismiss")
            }.foregroundStyle(palette.foreground)
            HStack(spacing: CitoTokens.Spacing.small) {
                Button("Share Inbox") { store.shareInbox(guide) }.buttonStyle(.bordered)
                    .disabled(guide.inbox == nil || app.draftEditFenceActive)
                Button("Visibility…") { store.manageInboxVisibility(guide) }.buttonStyle(CitoGhostActionStyle())
                    .disabled(app.draftEditFenceActive)
            }
        }.font(CitoTokens.secondary).controlSize(.small).padding(CitoTokens.Spacing.small)
            .background(palette.background, in: shape)
            .overlay { shape.strokeBorder(palette.border, lineWidth: CitoTokens.strokeWidth).allowsHitTesting(false) }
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
                    if let auth = settings.hubAuthState(for: hub.name) {
                        Button("Signing In…") { access(hub, action: auth.action) }
                    } else if let recovery = attention.readiness?.recovery {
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
        let headline = approval.map(store.approvalHeadline(for:))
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
                    CitoActionBar(verticalPadding: 0, leading: {
                        Button("Deny", role: .destructive) { if let approval { store.deny(approval) } }
                            .buttonStyle(CitoGhostActionStyle(tone: .danger)).disabled(!canDecide)
                    }, trailing: {
                        HStack(spacing: CitoTokens.Spacing.tiny) {
                            if headline?.canApproveDirectly == false {
                                Button("Review") { if let approval { store.review(approval) } }
                                    .buttonStyle(CitoGhostActionStyle())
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
        [singleLineDisplayText(approval.hub), ApprovalHeadline.requester(approval.requester_title)].compactMap { $0 }.joined(separator: " · ")
    }

    private func deviceTitle(_ device: MenuStore.Device, nameCounts: [String: Int]) -> String {
        guard let id = device.hostID else { return device.title }
        return deviceTitleWithSuffix(device.title, id: id, collides: nameCounts[device.title.lowercased(), default: 0] > 1)
    }

    private func deviceHeader(_ device: MenuStore.Device, title: String, opened: Bool) -> some View {
        let hasRows = store.includesSessions(on: device.id) && !device.sessions.isEmpty
        let label = HStack(spacing: 6) {
            if hasRows {
                disclosureChevron(expanded: opened)
            }
            Text(verbatim: title).lineLimit(1).truncationMode(.middle).layoutPriority(1)
            Text("· \(device.sessions.count)").font(CitoTokens.tabular()).fixedSize()
        }.font(CitoTokens.deviceHeader)
            .foregroundStyle(hasRows ? Color.primary : CitoTokens.foreground(.muted))
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading).contentShape(Rectangle())
            .accessibilityLabel("\(title), \(device.sessions.count) sessions")
        return HStack(spacing: 8) {
            if hasRows {
                Button { store.toggleDevice(device.id, all: NSEvent.modifierFlags.contains(.option)) } label: { label }
                    .buttonStyle(.plain).accessibilityValue(opened ? "Expanded" : "Collapsed")
                    .help("Option-click to expand or collapse all")
            } else { label }
            if device.id != .cloudRemoteMCP { deviceControls(device, title: title) }
        }
    }

    private func deviceControls(_ device: MenuStore.Device, title: String) -> some View {
        Group {
            autoControl(device, title: title)
            CitoOverflowMenu(label: "Options for \(title)") {
                Text(verbatim: title)
                Button("Copy Device Name") { _ = workspace.copyText(device.name?.displayName ?? title) }
                if device.supportsRename {
                    Button("Rename Device…") { store.beginDeviceRename(device) }
                        .disabled(!store.canBeginDeviceRename(device))
                }
                if device.hostID != nil {
                    Button("Filter in Quick Search…") {
                        if let filter = store.directoryDevice(device) { openDirectory(filter) }
                    }
                    if device.id == .thisMac, let stop = store.localStopReview {
                        Divider()
                        Button("Stop All…", role: .destructive) { store.requestLocalStop(stop) }
                            .disabled(app.draftEditFenceActive)
                    } else if let id = device.hostID, let stop = store.stopSnapshot(host: id.wrappedValue) {
                        Divider()
                        Button("Stop All…", role: .destructive) { app.stopDevice(stop) }
                            .disabled(app.draftEditFenceActive)
                    }
                }
            }.help("Device Options")
        }
    }

    private func disclosureChevron(expanded: Bool) -> some View {
        Image(systemName: expanded ? "chevron.down" : "chevron.right")
            .font(.caption2.weight(.semibold)).frame(width: 10)
            .foregroundStyle(CitoTokens.foreground(.muted)).accessibilityHidden(true)
    }

    private func deviceRenameEditor(_ edit: MenuStore.DeviceRename) -> some View {
        let placeholder = edit.reportedName.map(singleLineDisplayText) ?? "Device name"
        return VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
            HStack(spacing: CitoTokens.Spacing.small) {
                TextField("Device name", text: Binding(get: { app.drafts[.deviceRename]?.text.wrappedValue ?? "" },
                                                       set: { store.editDeviceRename($0) }), prompt: CitoTokens.fieldPrompt(placeholder))
                    .textFieldStyle(.roundedBorder).focused($deviceRenameFocused)
                    .disabled(app.draftEditFenceActive)
                    .onAppear { deviceRenameFocused = true }
                    .onSubmit(submitDeviceRename)
                    .accessibilityLabel("Device name")
                Button("Cancel", action: store.cancelDeviceRename).disabled(!store.canCancelDeviceRename)
                Button("Save", action: submitDeviceRename).disabled(!store.canSubmitDeviceRename)
            }
            if let failure = edit.failure {
                CitoBanner(tone: .warning, message: failure.message)
            } else {
                Text(edit.pending == nil ? "Leave blank to use the device’s own name." : "Saving device name…")
                    .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
            }
        }
        .controlSize(.small).padding(.bottom, CitoTokens.Spacing.small)
        .onExitCommand(perform: store.cancelDeviceRename)
    }

    private func submitDeviceRename() {
        guard (NSApp.keyWindow?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true else { return }
        store.submitDeviceRename()
    }

    @ViewBuilder private func autoControl(_ device: MenuStore.Device, title: String) -> some View {
        let canToggle = device.canManage && (device.id == .thisMac || device.online) && !app.draftEditFenceActive
        if let reported = device.autoListen {
            Toggle("Auto", isOn: Binding(get: { reported }, set: { store.setAutoListen(device, enabled: $0) }))
                .toggleStyle(CitoToggleStyle(shape: .slider)).font(CitoTokens.meta.weight(.medium)).fixedSize()
                .accessibilityLabel("Auto Listen on \(title)")
                .help(canToggle ? "Automatically listen to new local sessions on this device. Turn off to choose sessions manually."
                      : "Auto Listen cannot be changed on this device.")
                .disabled(!canToggle)
        }
        switch device.autoApplication {
        case .reported: EmptyView()
        case .pending(let desired, _):
            let status = desired.map { $0 ? "Turning Auto on…" : "Turning Auto off…" } ?? "Applying Auto change…"
            Image(systemName: "clock").foregroundStyle(CitoTokens.foreground(.warning))
                .accessibilityLabel(status).help(status)
        case .failed(let error):
            let status = "Auto change failed: \(singleLineDisplayText(error))"
            Image(systemName: "exclamationmark.circle").foregroundStyle(CitoTokens.foreground(.warning))
                .accessibilityLabel(status).help(status)
        }
    }

    @ViewBuilder private func sessionRow(_ row: FleetEntry, title: String, detail: String?, device: MenuStore.Device, showsSeparator: Bool) -> some View {
        let meta = store.harness(row.harness)
        let canSee = row.can_set_scope && store.currentHub?.supportsSessionVisibility == true
        if store.isEditingSession(row), let edit = store.sessionRename {
            sessionRenameEditor(edit, row: row, meta: meta).id(edit.id)
        } else {
            let location = workspaceLocation(repo: row.repo, branch: row.branch, cwd: row.cwd)
            let branchInLocation = !location.isEmpty && row.branch.map(singleLineDisplayText) == detail && row.branch != nil
            let context = [branchInLocation ? nil : detail, location == detail || location.isEmpty ? nil : location]
                .compactMap { $0 }
            HStack(spacing: CitoTokens.Spacing.small) {
                entityIcon(meta)
                VStack(alignment: .leading, spacing: 1) {
                    Text(verbatim: title).font(CitoTokens.sessionTitle).lineLimit(1)
                    if !context.isEmpty {
                        Text(verbatim: context.joined(separator: " · ")).font(CitoTokens.secondary)
                            .foregroundStyle(CitoTokens.foreground(.muted)).lineLimit(1)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
                    .help(([title] + context).joined(separator: " · "))
                HStack(spacing: CitoTokens.Spacing.tiny) {
                    if device.autoListen == true && row.listen_mode == "manual" {
                        Image(systemName: "pin.fill").accessibilityLabel("Pinned")
                            .help("This session keeps listening when Auto is off.")
                    }
                    if row.availability != "ACTIVE" {
                        Image(systemName: "pause.circle").accessibilityLabel("Paused or offline").help("Paused or offline")
                    }
                    if store.showsOnlyMeIndicator(for: row) {
                        let detail = "Only Me — teammates can’t find this session or start new chats (peers you message can still reply in-thread)."
                        Image(systemName: "lock").accessibilityLabel(detail).help(detail)
                    }
                    copyButton(row)
                    Group {
                        if !row.display_address.isEmpty || row.can_message || row.can_rename || row.can_pin || row.can_stop || canSee {
                            sessionActions(row, title: title, canSee: canSee)
                        } else { Color.clear.accessibilityHidden(true) }
                    }.frame(width: 22, height: 26)
                }.font(CitoTokens.meta).foregroundStyle(CitoTokens.foreground(.muted)).fixedSize()
            }.frame(height: 38).controlSize(.small)
                .overlay(alignment: .bottomLeading) {
                    if showsSeparator {
                        CitoTokens.Hairline()
                            .padding(.leading, 18 + CitoTokens.Spacing.small).allowsHitTesting(false).accessibilityHidden(true)
                    }
                }
        }
    }

    private func sessionRenameEditor(_ edit: MenuStore.SessionRename, row: FleetEntry, meta: HarnessMeta?) -> some View {
        let current = { store.sessionRename?.id == edit.id && store.isEditingSession(row) }
        let cancel = { if current() { store.cancelRename() } }
        let save = {
            guard current(), (NSApp.keyWindow?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true else { return }
            store.submitRename()
        }
        return VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
            HStack(spacing: CitoTokens.Spacing.small) {
                entityIcon(meta)
                TextField("Conversation title", text: Binding(get: { current() ? store.sessionRenameText : "" },
                    set: { if current() { store.editRename($0) } }), prompt: CitoTokens.fieldPrompt("Conversation title"))
                    .focused($renameFocused).onAppear { renameFocused = true }
                    .onSubmit(save).onExitCommand(perform: cancel)
                    .disabled(app.draftEditFenceActive)
                Button("Cancel", action: cancel).disabled(!store.canCancelRename)
                Button("Save", action: save).disabled(!store.canSubmitRename(row))
            }.controlSize(.small).frame(height: 38)
            if edit.saving {
                Text("Saving conversation title…").font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                    .padding(.bottom, CitoTokens.Spacing.tiny)
            } else if let message = store.renameFeedback(for: row) {
                CitoBanner(tone: .warning, message: message).padding(.bottom, CitoTokens.Spacing.tiny)
            }
        }
    }

    private func copyButton(_ row: FleetEntry) -> some View {
        SessionAddressCopyButton(style: .icon, key: WorkspaceStore.addressCopyKey(row.routeID), feedback: feedback) {
            store.perform(.copyAddress, on: row)
        }.disabled(row.display_address.isEmpty)
    }

    private func sessionActions(_ row: FleetEntry, title: String, canSee: Bool) -> some View {
        let authority = store.currentHub.map { ControlFence($0) }
        return CitoOverflowMenu(label: "Actions for \(title)") {
            if row.can_message { Button("Message…") { message(row, authority: authority) }.disabled(app.draftEditFenceActive) }
            if !row.display_address.isEmpty { Button("Copy Address") { store.perform(.copyAddress, on: row) } }
            if row.can_rename {
                Button("Rename…") {
                    guard store.currentHub.map({ ControlFence($0) }) == authority else { return }
                    store.beginRename(row)
                }.disabled(!store.canBeginRename(row))
            }
            if row.can_pin {
                let pinned = row.listen_mode == "manual"
                Button(pinned ? "Unpin" : "Pin") { store.perform(.attachment(pinned ? .unpin : .pin), on: row) }
                    .disabled(app.draftEditFenceActive)
                    .help(pinned ? "Return this session to automatic listening rules." : "Keep this session listening even when Auto is off.")
            }
            if canSee && !row.is_local && row.scope_generation?.isEmpty != false {
                // Fleet does not always carry the generation required for a
                // reviewed remote visibility change. Directory does.
                Button("Visibility in Quick Search…") { openDirectory(nil) }
            } else if canSee {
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

    private struct ReloadGroup: Hashable {
        let harness: String
        let command: OpaqueString?
    }

    private func reloadNotice(on hub: Hub, total: Int) -> some View {
        let candidates = store.available.filter { $0.needs_reload == true }
        let groups = Dictionary(grouping: candidates) { candidate in
            ReloadGroup(harness: candidate.harness, command: store.reloadCommand(candidate).map(OpaqueString.init(wrappedValue:)))
        }
        let ordered = groups.keys.sorted {
            if $0.harness != $1.harness { return $0.harness < $1.harness }
            return ($0.command?.wrappedValue ?? "").utf8.lexicographicallyPrecedes(($1.command?.wrappedValue ?? "").utf8)
        }
        let palette = CitoTokens.palette(.warning)
        let shape = RoundedRectangle(cornerRadius: CitoTokens.Radius.field)
        return VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            ForEach(ordered, id: \.self) { group in
                let count = groups[group]?.count ?? 0
                let sessions = count == 1 ? "1 session needs" : "\(count) sessions need"
                let name = store.harness(group.harness)?.display_name
                HStack(spacing: CitoTokens.Spacing.small) {
                    Image(systemName: "exclamationmark.triangle").accessibilityHidden(true)
                    if let command = group.command?.wrappedValue {
                        let code = Text(verbatim: command).font(CitoTokens.secondary.monospaced())
                        if let name { Text("\(sessions) \(code) in \(name)") }
                        else { Text("\(sessions) \(code) in its agent app") }
                        Spacer(minLength: 0)
                        ReloadCommandCopyButton(command: command, endpoint: .channel(hub: hub.name, id: group.harness), feedback: feedback)
                    } else {
                        Text(name.map { "Restart \($0) to connect its sessions." } ?? "Restart the agent app to connect its sessions.")
                    }
                }
            }
            if total > candidates.count {
                let count = total - candidates.count
                Label(count == 1 ? "1 session needs an app restart or reload." : "\(count) sessions need an app restart or reload.",
                      systemImage: "exclamationmark.triangle")
            }
        }
        .font(CitoTokens.tabular(CitoTokens.secondary)).foregroundStyle(palette.foreground)
        .frame(maxWidth: .infinity, alignment: .leading).padding(CitoTokens.Spacing.small)
        .background(palette.background, in: shape)
        .overlay { shape.strokeBorder(palette.border, lineWidth: CitoTokens.strokeWidth).allowsHitTesting(false) }
    }

    private func available(on hub: Hub) -> some View {
        let groups = store.localDiscoveryGroups
        let total = groups.reduce(0) { $0 + $1.total }
        let reloads = store.reloadCount
        let reloadTitle = reloads == 1 ? "1 needs attention" : "\(reloads) need attention"
        // Allocate the eight preview slots round-robin, then display by app.
        let slots = (0..<8).lazy.flatMap { index in groups.filter { $0.preview.indices.contains(index) }.map(\.id) }
        let shown = Dictionary(grouping: slots.prefix(8), by: { $0 })
        return CitoCollapsibleCard(isExpanded: store.availableExpanded) {
            Button(action: store.toggleAvailable) {
                HStack(spacing: 6) {
                    let quiet = total == 0 && !store.availableExpanded
                    disclosureChevron(expanded: store.availableExpanded)
                    Text("Available on This Mac").font(CitoTokens.deviceHeader)
                        .foregroundStyle(quiet ? CitoTokens.foreground(.muted) : Color.primary)
                    Text("· \(total)").font(CitoTokens.tabular()).foregroundStyle(CitoTokens.foreground(.muted))
                    Spacer(minLength: 0)
                    if !store.availableExpanded, reloads > 0 {
                        CitoStatusPill(tone: .warning, text: reloadTitle).fixedSize()
                    }
                }.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading).contentShape(Rectangle())
            }.buttonStyle(.plain)
                .accessibilityLabel("Available on This Mac, \(total) sessions")
                .accessibilityValue(store.availableExpanded ? "Expanded" : "Collapsed")
                .help("Show local sessions that aren’t listening on this Hub yet. Choose Listen to make a session reachable.")
        } content: {
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
                if let hint = store.availableAutoListenHint {
                    Text(verbatim: hint).font(CitoTokens.meta).foregroundStyle(CitoTokens.foreground(.muted))
                        .lineLimit(1).minimumScaleFactor(0.85).help(hint)
                }
                if reloads > 0 { reloadNotice(on: hub, total: reloads) }
                if total == 0 {
                    Text(reloads > 0 ? "Refresh after reconnecting the app." : "Open a session in a connected agent app, then refresh.")
                        .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                        .fixedSize(horizontal: false, vertical: true)
                    HStack(spacing: CitoTokens.Spacing.small) {
                        Button("Refresh", action: store.refreshAvailable)
                        Button("Agent Apps…") { navigate(.apps) }
                    }.controlSize(.small)
                }
                ForEach(groups) { group in
                    if let count = shown[group.id]?.count {
                        let meta = store.harness(group.id)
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
                    Button("More in Quick Search…") { openDirectory(nil) }
                        .buttonStyle(.borderless)
                        .foregroundStyle(CitoTokens.foreground(.muted))
                }
            }
        }
    }

    private func candidateRow(_ row: Candidate, meta: HarnessMeta?, hub: Hub) -> some View {
        let title = SessionPresentation.sessionTitle(raw: row.title, appName: meta?.display_name,
                                                     harness: row.harness, id: row.session_id, custom: row.custom_title)
        let detail = workspaceLocation(repo: nil, branch: row.branch, cwd: row.cwd)
        return HStack(spacing: CitoTokens.Spacing.small) {
            entityIcon(meta)
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                Text(verbatim: title).font(CitoTokens.sessionTitle).lineLimit(1).help(title)
                if !detail.isEmpty {
                    Text(verbatim: detail).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted)).lineLimit(1).help(detail)
                }
            }
            Spacer(minLength: 0)
            Button { listen(row, on: hub) } label: { Label("Listen", systemImage: "plus") }
                .disabled(!canListen(row, on: hub)).fixedSize()
        }.controlSize(.small).frame(minHeight: 38)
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
            .padding(.horizontal, CitoTokens.Spacing.large)
    }

    private func message(_ row: FleetEntry, authority: ControlFence?) {
        switch store.openMessage(row, authority: authority) {
        case .opened:
            messageFailure = nil
            openDirectory(nil)
        case .refused:
            messageFailure = "Could not start a new message. If you have a draft in Directory, finish or close it before trying again."
        case .unavailable:
            messageFailure = "This conversation is no longer available for messaging."
        }
    }

    private func navigate(_ tab: SettingsStore.Tab, hub: String? = nil) {
        openSettings()
        app.settings.open(tab: tab, hub: hub)
    }

    private func access(_ hub: Hub, action: HubReadiness.Recovery) {
        if let auth = settings.hubAuthState(for: hub.name), !auth.canOpenBrowser || auth.browserOpenFailed {
            navigate(.hubs, hub: hub.name)
        } else if action.hubAction != nil { settings.accessHub(hub, action: action) }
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
            (row.endpoint_pid != nil || store.harness(row.harness)?.pid_bound == false)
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

private extension Candidate { var opaqueSessionID: OpaqueString { .init(wrappedValue: session_id) } }
