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
    @State private var reviewingDisconnect = false

    var body: some View {
        CitoSettingsPage {
            SettingsTabDiagnostic(store: store, tab: .apps)
            shortcutCard
            if store.activeFirstSignalGuideApp != nil, let guide = store.firstSignalStep { firstSignal(guide) }
            CitoSection(title: "Agent Apps") {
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
        Text(store.shortcut.title).font(CitoTokens.tabular(CitoTokens.body)).foregroundStyle(NativeSurfaceTokens.secondary)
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
        let meta = app.menu.harnesses.first { $0.id == row.id }
        let state = store.appPresentationState(row)
        let (status, tone) = presentation(row, state: state)
        let detail = row.detail.trimmedWhitespace
        let hasDetail = !detail.isEmpty && !detail.localizedCaseInsensitiveContains(status)
            && !detail.localizedCaseInsensitiveContains("Connected")
        let subtitle = [state == .healthy && hasDetail ? detail : nil, row.surfaces ?? meta?.surfaces]
            .compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
        return VStack(alignment: .leading, spacing: 0) {
            SettingsSummaryRow(title: row.display_name, subtitle: subtitle.isEmpty ? nil : subtitle,
                               metadata: row.tier == "experimental" ? "Experimental" : nil) {
                CitoEntityIcon(iconPath: meta?.icon_path, title: row.display_name, tint: meta?.tint, systemImage: meta?.sf_symbol, size: 20)
            } actions: {
                appActions(row, state: state, status: status, tone: tone)
            }.frame(minHeight: 50)
            if state == .repairNeeded {
                CitoBanner(tone: tone, message: hasDetail ? detail : "Repair Cito’s integration, then check the app again.")
                    .padding(.bottom, CitoTokens.Spacing.small)
            } else if state == .reloadNeeded {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                    Text(hasDetail ? detail : "Reload the app to finish connecting.").font(CitoTokens.secondary)
                    if let command = meta?.reload_command, !command.isEmpty {
                        CitoCopyableValue(value: command, key: .init(endpoint: .signal(.init(wrappedValue: row.id)), action: .field("reloadCommand")),
                                          feedback: app.copyFeedback)
                    }
                }.padding(.bottom, CitoTokens.Spacing.small)
            }
            if showsSeparator { Divider().padding(.horizontal, CitoTokens.Spacing.small) }
        }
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
                    Button("Disconnect All Apps…", role: .destructive) { reviewingDisconnect = true }
                        .buttonStyle(CitoGhostActionStyle(tone: .danger)).disabled(app.draftEditFenceActive)
                        .confirmationDialog("Disconnect all Agent Apps?", isPresented: $reviewingDisconnect, titleVisibility: .visible) {
                            Button("Disconnect Apps") { confirmDisconnect(purge: false) }
                            Button("Disconnect & Delete Data", role: .destructive) { confirmDisconnect(purge: true) }
                            Button("Cancel", role: .cancel) {}
                        } message: {
                            Text("Keep local history and the login preference, or permanently delete local data and reset preferences.")
                        }
                }
            }
        }
    }

    private func confirmDisconnect(purge: Bool) {
        let owner = store.diagnosticOwner
        guard store.isOpen, !app.draftEditFenceActive, !disconnectPending else { return }
        app.enqueue(.init(surface: .settings, title: "Disconnect all Agent Apps?",
                          detail: purge ? "Stop local listeners, remove all Agent App integrations, and permanently delete local history, Inbox data, and saved credentials. Cito resets its local preferences."
                                        : "Stop local agent listeners and remove their integrations. Cito keeps local history, Inbox data, and the Start Cito at Login preference.",
                          acceptTitle: purge ? "Disconnect & Delete Data" : "Disconnect Apps", defaultAction: .cancel, destructive: true,
                          isCurrent: { store.isOpen && store.diagnosticOwner == owner && !app.draftEditFenceActive && !disconnectPending },
                          complete: { accepted in
            if accepted { disconnectRequest = app.submit(.init(.setupDisconnectAll, fields: ["purge_data": purge])) }
        }))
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
private struct RemoteMCPCopyStyle: PrimitiveButtonStyle {
    @ObservedObject var feedback: CopyFeedback
    let key: CopyFeedbackKey

    func makeBody(configuration: Configuration) -> some View {
        Button(feedback.result(for: key) == .copied ? "Copied" : "Copy URL") { configuration.trigger() }
            .buttonStyle(.bordered)
    }
}
