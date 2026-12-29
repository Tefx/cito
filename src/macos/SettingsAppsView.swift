import SwiftUI

@MainActor
struct SettingsAppsView: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    @Binding var disconnectRequest: String?
    @State private var recording = false
    @State private var recordingError: String?
    @State private var remoteSelection: Endpoint.ID?
    @State private var setupInstructionsOpen = false
    @State private var disconnectOwner: SettingsStore.DiagnosticOwner?

    var body: some View {
        CitoSettingsPage {
            if let steps = store.gettingStartedSteps { gettingStarted(steps) }
            CitoSection(title: "Agent Apps") {
                SettingsTabDiagnostic(store: store, tab: .apps)
                if let guide = store.firstSignalStep { firstSignal(guide) }
                CitoCard {
                    if store.payload == nil {
                        ProgressView("Loading agent apps…")
                    } else if store.apps.isEmpty {
                        CitoEmptyState(icon: "square.grid.2x2", title: "No agent apps found", description: "Install and open a supported app on this Mac, or connect a cloud app using Remote MCP below.")
                    } else {
                        VStack(alignment: .leading, spacing: 0) {
                            ForEach(store.apps, id: \.id) { row in
                                appRow(row, showsSeparator: row.id != store.apps.last?.id)
                            }
                        }
                    }
                }
            }
            if store.payload != nil || !store.hubs.isEmpty { remoteMCP }
            shortcutCard
            disconnectControl
        }
        .onChange(of: app.draftEditFenceActive) { if $0 { recording = false } }
    }

    private var shortcutCard: some View {
        CitoCard {
            ViewThatFits(in: .horizontal) {
                HStack(spacing: CitoTokens.Spacing.small) {
                    Text("Global Search Shortcut").font(CitoTokens.body.weight(.medium)).fixedSize()
                    Spacer(minLength: 0)
                    shortcutValue.fixedSize()
                    shortcutActions.fixedSize()
                }
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
                    CitoInlineRow(title: "Global Search Shortcut", trailing: { shortcutValue })
                    shortcutActions
                }
            }
            if recording {
                Text("Press the new shortcut, or press Escape to cancel.").font(CitoTokens.secondary)
                ShortcutRecorderView(isRecording: true, onRecord: record, onCancel: { recording = false })
                    .frame(height: 1)
            }
            if let recordingError { CitoBanner(tone: .warning, message: recordingError) }
        }
    }

    private var shortcutValue: some View {
        Text(store.shortcut.title).font(CitoTokens.tabular(CitoTokens.body)).foregroundStyle(CitoTokens.foreground(.muted))
    }

    private var shortcutActions: some View {
        HStack(spacing: CitoTokens.Spacing.small) {
            Button(recording ? "Cancel Recording" : "Record…") {
                recording.toggle()
                recordingError = nil
            }
            if !recording {
                if store.shortcut != .disabled { Button("Turn Off") { setShortcut(.disabled) } }
                if store.shortcut != .default { Button("Restore Default") { setShortcut(.default) } }
            }
        }.disabled(store.shortcutChanging || app.draftEditFenceActive).controlSize(.small)
    }

    private func appRow(_ row: AppSetupItem, showsSeparator: Bool) -> some View {
        let meta = app.menu.harness(row.id)
        let command = meta?.reload_command.flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 }
        let state = store.appPresentationState(row)
        let (status, tone) = presentation(row, state: state)
        let detail = row.detail.trimmedWhitespace
        let hasDetail = !detail.isEmpty && !detail.localizedCaseInsensitiveContains(status)
            && !detail.localizedCaseInsensitiveContains("Connected")
        let subtitle = [state == .healthy && hasDetail ? detail : nil, state == .reloadNeeded ? nil : (row.surfaces ?? meta?.surfaces)]
            .compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
        return VStack(alignment: .leading, spacing: 0) {
            SettingsSummaryRow(title: row.display_name, subtitle: subtitle.isEmpty ? nil : subtitle,
                               metadata: row.tier == "experimental" ? "Experimental" : nil, detail: {
                if state == .reloadNeeded { reloadInstruction(for: row, command: command) }
            }) {
                CitoEntityIcon(iconPath: meta?.icon_path, title: row.display_name, tint: meta?.tint, systemImage: meta?.sf_symbol, size: 20)
            } actions: {
                appActions(row, state: state, status: status, tone: tone)
            }.frame(minHeight: 50)
            if state == .repairNeeded {
                CitoBanner(tone: tone, message: hasDetail ? detail : "Repair Cito’s integration, then check the app again.")
                    .padding(.bottom, CitoTokens.Spacing.small)
            }
            if showsSeparator { CitoTokens.Hairline().padding(.horizontal, CitoTokens.Spacing.small) }
        }
    }

    private func reloadInstruction(for row: AppSetupItem, command: String?) -> some View {
        HStack(spacing: CitoTokens.Spacing.tiny) {
            if let command {
                Text("Run \(Text(verbatim: command).font(CitoTokens.secondary.monospaced())) in \(row.display_name) to finish")
                ReloadCommandCopyButton(command: command, endpoint: .signal(.init(wrappedValue: row.id)), feedback: app.copyFeedback)
            } else {
                Text("Restart \(row.display_name) to finish")
            }
        }.font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.warning))
    }

    private func appActions(_ row: AppSetupItem, state: AppPresentationState, status: String, tone: CitoTone) -> some View {
        HStack(spacing: CitoTokens.Spacing.small) {
            if state == .checking { ProgressView().controlSize(.small).accessibilityHidden(true) }
            CitoStatusPill(tone: tone, text: status).fixedSize()
            if let title = state.primaryActionTitle {
                Group {
                    if state == .repairNeeded {
                        Button(title) { store.configureApp(row) }.buttonStyle(CitoPrimaryActionStyle())
                    } else {
                        Button(title) { store.configureApp(row) }.buttonStyle(.bordered)
                    }
                }.disabled(app.draftEditFenceActive || disconnectPending)
            }
            if state.showsActionsMenu { appMenu(row, state: state) }
        }.controlSize(.small)
    }

    private func appMenu(_ row: AppSetupItem, state: AppPresentationState) -> some View {
        CitoOverflowMenu(label: "Actions for \(row.display_name)") {
            if state != .repairNeeded { Button("Check & Repair") { store.configureApp(row) } }
            if row.isConfigured {
                Button("First Signal Guide…") { store.openFirstSignalGuide(for: row.id) }
                    .help("Find a listening session and send it a test message.")
            }
            Divider()
            Button("Disconnect…", role: .destructive) {
                app.enqueue(.init(surface: .settings, title: "Disconnect \(row.display_name)?",
                                  detail: "Remove Cito’s integration from this app.", acceptTitle: "Disconnect",
                                  defaultAction: .cancel, destructive: true,
                                  isCurrent: { store.isOpen && store.apps.contains(row) && !app.draftEditFenceActive && !disconnectPending },
                                  complete: { if $0 { store.configureApp(row, remove: true) } }))
            }
        }.help("Actions for \(row.display_name)").disabled(app.draftEditFenceActive || disconnectPending)
    }

    private func presentation(_ row: AppSetupItem, state: AppPresentationState) -> (String, CitoTone) {
        switch state {
        case .unconfigured: ("Not Connected", .muted)
        case .checking: ("Checking…", .muted)
        case .healthy: ("Connected", .success)
        case .reloadNeeded: ("Reload Needed", .warning)
        case .repairNeeded: row.status == "error" ? ("Inspection Failed", .danger) : ("Repair Needed", .warning)
        }
    }

    private func gettingStarted(_ steps: [SettingsStore.GettingStartedStep]) -> some View {
        let current = steps.first { !$0.complete }?.id
        let ready = steps.filter(\.complete).count
        return CitoCard(fillsRow: true) {
            HStack(spacing: CitoTokens.Spacing.small) {
                Text("Getting Started").font(CitoTokens.body.weight(.semibold)).accessibilityAddTraits(.isHeader)
                Text("\(ready) of \(steps.count) ready").font(CitoTokens.tabular())
                    .foregroundStyle(CitoTokens.foreground(.muted))
                Spacer(minLength: 0)
                Button(action: store.dismissGettingStarted) { Image(systemName: "xmark") }
                    .buttonStyle(CitoGhostActionStyle()).accessibilityLabel("Dismiss Getting Started").help("Dismiss")
            }
            ForEach(Array(steps.enumerated()), id: \.element.id) { index, step in
                let isCurrent = step.id == current
                let tone: CitoTone = step.complete ? .success : isCurrent ? .accent : .muted
                HStack(alignment: .top, spacing: CitoTokens.Spacing.small) {
                    Text("\(index + 1)").font(CitoTokens.tabular().weight(.semibold)).frame(width: 22, height: 22)
                        .foregroundStyle(CitoTokens.foreground(tone)).background(CitoTokens.background(tone), in: Circle())
                        .overlay { Circle().strokeBorder(CitoTokens.border(tone), lineWidth: CitoTokens.strokeWidth) }
                    VStack(alignment: .leading, spacing: 2) {
                        Text(verbatim: step.title).font(CitoTokens.body.weight(.medium))
                        if !step.complete {
                            Text(gettingStartedHint(step.id)).font(CitoTokens.secondary)
                                .foregroundStyle(CitoTokens.foreground(.muted)).fixedSize(horizontal: false, vertical: true)
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading)
                    if step.complete || isCurrent {
                        CitoStatusPill(tone: tone, text: step.complete ? "Ready" : "Current").fixedSize()
                    }
                }.padding(CitoTokens.Spacing.small)
                    .background(isCurrent ? CitoTokens.background(.accent) : .clear,
                                in: RoundedRectangle(cornerRadius: CitoTokens.Radius.field))
                    .accessibilityElement(children: .combine)
            }
        }
    }

    private func gettingStartedHint(_ step: SettingsStore.GettingStartedStep.ID) -> String {
        switch step {
        case .connectApp: "Choose Set Up on an installed app below."
        case .listen: "In Cito’s menu, turn on Auto or choose Listen for a session."
        case .sendOrJoin: "Open Quick Search to send a message, or join a Hub in Hubs & Network."
        }
    }

    private func firstSignal(_ step: SettingsStore.FirstSignalStep) -> some View {
        CitoCard {
            CitoInlineRow(title: "First Signal Guide", trailing: {
                Button(action: store.dismissFirstSignalGuide) { Image(systemName: "xmark") }
                    .buttonStyle(.borderless).accessibilityLabel("Dismiss First Signal Guide").help("Dismiss")
            })
            Group {
                switch step {
                case .setup(let name): Text("Set up \(name) below to get started.")
                case .listen(let name, let hub):
                    Text(hub.map { "Open a session in \(name), then select \($0) in Cito’s menu and choose Listen under Available on This Mac." }
                         ?? "Enable the local Hub, then open a session in \(name) and choose Listen under Available on This Mac.")
                case .test(let hub):
                    Text("A session is listening on \(hub). Open Quick Search and send it a message to test delivery.")
                }
            }.font(CitoTokens.secondary)
        }
    }

    private struct Endpoint: Identifiable {
        enum ID: Hashable { case hub(String), sharedMac }
        let id: ID
        let label: String
        let url: String
    }

    private var remoteMCP: some View {
        var endpoints = store.hubs.compactMap { hub -> Endpoint? in
            guard hub.readiness == .connected, let url = hub.advertisedMCPURL else { return nil }
            return Endpoint(id: .hub(hub.name), label: hub.name, url: url)
        }
        if let host = store.liveHost, host.running,
           let url = SettingsSharedAddress.addresses(for: host).reversed().compactMap(\.mcp).first,
           !endpoints.contains(where: { $0.url == url }) {
            endpoints.append(.init(id: .sharedMac, label: "This Mac (Shared)", url: url))
        }
        let choices = endpoints
        let selected: Endpoint?
        if let preferred = choices.first(where: { $0.id == remoteSelection }) { selected = preferred }
        else if let defaultChoice = choices.first(where: { $0.id == app.defaultHub.map { .hub($0.name) } }) { selected = defaultChoice }
        else { selected = choices.first }
        return CitoSection(title: NodePlacement.remoteMCPTitle, trailing: {
            CitoHelpButton(title: NodePlacement.remoteMCPTitle,
                           explanation: "Use a Hub’s Remote MCP URL to connect an agent app that runs in the cloud or on another device. Apps on this Mac can use the local setup above.",
                           consequence: "The selected Hub and the account used to connect determine which sessions the app can reach.")
        }) {
            CitoCard {
                if let selected {
                    Picker("Hub", selection: Binding(get: { selected.id }, set: { remoteSelection = $0 })) {
                        ForEach(choices) { Text(verbatim: $0.label).tag($0.id) }
                    }.pickerStyle(.menu)
                    let key = CopyFeedbackKey(endpoint: .url(.init(wrappedValue: selected.url)), action: .mcpURL)
                    CitoCopyableValue(value: selected.url, key: key, feedback: app.copyFeedback)
                        .buttonStyle(RemoteMCPCopyStyle(feedback: app.copyFeedback, key: key))
                        .accessibilityElement(children: .contain).accessibilityLabel("MCP URL")
                    CitoDisclosureRow(isExpanded: $setupInstructionsOpen) {
                        Text("Add this URL as a remote MCP server in your agent app. Use the account or credentials required by the selected Hub.")
                            .font(CitoTokens.secondary).padding(.top, CitoTokens.Spacing.tiny)
                    } label: { Text("Setup instructions") }
                } else {
                    CitoEmptyState(icon: "network", title: "No remote MCP URL", description: "Connect a Hub that advertises MCP access, or share this Mac.",
                                   action: .init(title: "Hubs & Network") { store.open(tab: .hubs) })
                }
            }
        }
    }

    private var disconnectPending: Bool { disconnectRequest.map(app.isPending) == true }

    @ViewBuilder private var disconnectControl: some View {
        if store.payload != nil || disconnectRequest != nil {
            TimelineView(.periodic(from: .now, by: 1)) { _ in
                if disconnectPending {
                    ProgressView("Disconnecting…").controlSize(.small)
                } else if store.payload != nil {
                    Button("Disconnect All Apps…", role: .destructive) { disconnectOwner = store.diagnosticOwner }
                        .buttonStyle(CitoGhostActionStyle(tone: .danger)).disabled(app.draftEditFenceActive)
                        .confirmationDialog("Disconnect all Agent Apps?", isPresented: Binding(get: { disconnectOwner != nil }, set: {
                            if !$0 { disconnectOwner = nil }
                        }), titleVisibility: .visible, presenting: disconnectOwner) { owner in
                            Button("Disconnect Apps") { disconnect(purge: false, owner: owner) }
                            Button("Disconnect & Delete Data", role: .destructive) { disconnect(purge: true, owner: owner) }
                            Button("Cancel", role: .cancel) {}
                        } message: { _ in
                            Text("Both choices stop local listeners and remove all Agent App integrations. Disconnect Apps keeps local history and your login preference. Disconnect & Delete Data permanently deletes local history, Inbox data and saved credentials, and resets local preferences.")
                        }
                }
            }
        }
    }

    private func disconnect(purge: Bool, owner: SettingsStore.DiagnosticOwner) {
        guard store.isOpen, store.tab == .apps, store.diagnosticOwner == owner,
              !app.draftEditFenceActive, !disconnectPending else { return }
        disconnectRequest = app.submit(.init(.setupDisconnectAll, fields: ["purge_data": purge]))
    }

    private func setShortcut(_ preference: GlobalHotKey.Preference) {
        recording = false
        recordingError = nil
        store.setShortcut(preference)
    }

    private func record(_ result: Result<GlobalHotKey.Binding, GlobalHotKey.Binding.Rejection>) {
        switch result {
        case .success(let binding): setShortcut(.custom(binding))
        case .failure(let reason): recordingError = reason.rawValue
        }
    }
}

@MainActor
struct ReloadCommandCopyButton: View {
    let command: String
    let endpoint: CopyFeedbackKey.Endpoint
    @ObservedObject var feedback: CopyFeedback

    var body: some View {
        let key = CopyFeedbackKey(endpoint: endpoint, action: .field(command))
        let result = feedback.result(for: key)
        let title = switch result {
        case .copied: "Copied \(command)"
        case .failed: "Could not copy \(command). Try again"
        case nil: "Copy \(command)"
        }
        Button {
            feedback.perform(key) { copyToPasteboard(command) }
        } label: {
            Image(systemName: result == .copied ? "checkmark" : result == .failed ? "exclamationmark.circle" : "doc.on.doc")
        }.buttonStyle(CitoGhostActionStyle(tone: .warning))
            .fixedSize().accessibilityLabel(title).help(title)
    }
}

@MainActor
private struct RemoteMCPCopyStyle: PrimitiveButtonStyle {
    @ObservedObject var feedback: CopyFeedback
    let key: CopyFeedbackKey

    func makeBody(configuration: Configuration) -> some View {
        Button(feedback.result(for: key) == .copied ? "Copied" : "Copy URL") { configuration.trigger() }
            .buttonStyle(.bordered)
    }
}
