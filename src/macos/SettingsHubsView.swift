import SwiftUI

struct MessageSafetyPicker: View {
    @Binding var selection: HubTrust

    var body: some View {
        Picker("Incoming Message Safety", selection: $selection) {
            ForEach(HubTrust.allCases, id: \.self) { Text($0.title).tag($0) }
        }.pickerStyle(.menu).help("Warn Agents adds a warning to incoming messages from unverified senders. Trust All omits the warning.")
    }
}

struct HubReadinessPill: View {
    let hub: Hub

    var body: some View {
        let health = hub.connectionHealth
        let label = hub.readiness == .connected && health == .attention ? "Needs Attention" : hub.readiness.label
        CitoStatusPill(tone: health.tone, text: label).fixedSize(horizontal: false, vertical: true)
    }
}

struct SettingsSharedAddress: Identifiable {
    let title: String
    let endpoint: String
    let invite: String?
    let mcp: String?
    var id: OpaqueString { .init(wrappedValue: endpoint) }

    static func addresses(for host: HostHubSummary) -> [Self] {
        let candidates = [Self(title: "On This Mac", endpoint: host.endpoint_url, invite: host.invite_command, mcp: nonemptyMCPURL(host.mcp_url)),
                          host.lan_url.map { Self(title: "Local Network", endpoint: $0, invite: host.lan_invite_command, mcp: nonemptyMCPURL(host.lan_mcp_url)) },
                          host.tailscale_url.map { Self(title: "Tailscale", endpoint: $0, invite: host.tailscale_invite_command, mcp: nonemptyMCPURL(host.tailscale_mcp_url)) }]
        var seen = Set<OpaqueString>()
        return candidates.compactMap { $0 }.filter { !$0.endpoint.isEmpty && seen.insert($0.id).inserted }
    }
}

@MainActor
struct SettingsHubsView: View {
    private enum Sheet: Identifiable {
        case add, edit(Hub)
        var id: SettingsStore.DiagnosticSheet { if case .add = self { .hubInvite } else { .hubEditor } }
    }

    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    @ObservedObject private var feedback: CopyFeedback
    @State private var sheet: Sheet?
    @State private var sharingOptionsExpanded = false
    @State private var selectedAddress: OpaqueString?
    @State private var managementHub: String?
    @State private var managementExpanded: Bool
    @FocusState private var hostNameFocused: Bool

    init(store: SettingsStore, app: AppStore, managementExpanded: Bool = false) {
        self.store = store
        self.app = app
        self.feedback = app.copyFeedback
        _managementExpanded = State(initialValue: managementExpanded)
    }

    var body: some View {
        CitoSettingsPage {
            SettingsTabDiagnostic(store: store, tab: .hubs)
            CitoSection(title: "Connected Hubs", trailing: {
                HStack(spacing: CitoTokens.Spacing.small) {
                    Button { present(.add) } label: { Label("Add Hub…", systemImage: "plus") }
                        .controlSize(.small).disabled(app.draftEditFenceActive || store.hubSavePending)
                    CitoHelpButton(title: "Connected Hubs",
                                   explanation: "A Hub connects agent sessions and delivers messages to people. Use the built-in Hub for this Mac, or join another Hub to reach sessions there.",
                                   consequence: "Your sessions and Inbox settings are scoped to the Hub you select.")
                }
            }) {
                CitoCard {
                    if store.hubs.isEmpty {
                        CitoEmptyState(icon: "network", title: "No Hubs added", description: "Choose Add Hub to review an invite or enter a Hub URL.")
                    } else if !store.hubs.contains(where: { $0.readiness == .connected }) {
                        Text("Connect an existing Hub below to reach its sessions and Inbox.")
                            .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                    }
                    ForEach(Array(store.hubs.enumerated()), id: \.element.name) { index, hub in
                        if index > 0 { CitoTokens.Hairline().padding(.horizontal, CitoTokens.Spacing.small) }
                        hubRow(hub, index: index)
                    }
                }
                managementDisclosure
            }
            hostName
            sharing
        }
        .sheet(item: $sheet, onDismiss: openManagementRequest) { destination in
            switch destination {
            case .add: SettingsHubEditor(store: store, app: app, original: nil)
            case .edit(let hub): SettingsHubEditor(store: store, app: app, original: hub)
            }
        }
        .onAppear(perform: openManagementRequest)
        .onChange(of: store.hubManagementRequest) { _ in openManagementRequest() }
        .onChange(of: store.hubs) { _ in openManagementRequest() }
        .onChange(of: store.hubSavePending) { if !$0 { openManagementRequest() } }
        .onChange(of: app.draftEditFenceActive) { if !$0 { openManagementRequest() } }
        .onChange(of: store.liveHost?.enabled) { if $0 != true { sharingOptionsExpanded = false } }
        .onChange(of: store.liveHost?.running) { if $0 != true { sharingOptionsExpanded = false } }
    }

    private func openManagementRequest() {
        guard store.isOpen, store.tab == .hubs, let request = store.hubManagementRequest else { return }
        if case .edit(let displayed) = sheet, displayed.name == request.hub {
            store.consumeHubManagementRequest(request)
        } else if sheet == nil && !app.draftEditFenceActive && !store.hubSavePending,
                  let hub = store.hubs.first(where: { $0.name == request.hub }) {
            store.consumeHubManagementRequest(request)
            present(.edit(hub))
        }
    }

    private func present(_ destination: Sheet) {
        guard sheet == nil, !app.draftEditFenceActive, !store.hubSavePending else { return }
        let profile: String = switch destination { case .add: ""; case .edit(let hub): hub.name }
        if app.hasHubProfileDraft(excluding: profile) {
            store.reportDiagnostic("Save or cancel the open Hub profile draft before starting another review.",
                                   operation: .setupSaveHub, owner: store.diagnosticOwner)
            return
        }
        sheet = destination
    }

    private func hubRow(_ hub: Hub, index: Int) -> some View {
        let title = displayName(hub)
        let auth = store.hubAuthState(for: hub.name)
        let quickAuth = hub.readiness.recovery?.hubAction != nil ? hub.readiness.recovery : nil
        let canDisable = !hub.enabled || store.canDisableOrRemove(hub)
        let context: [String?]
        if hub.readiness == .connected, let sessionScope = hub.defaultSessionScope {
            let inbox = store.sharedInbox(for: hub.name)?.scope.flatMap(SessionVisibility.init(rawValue:))
            context = ["Inbox: \(inbox?.title ?? "Unavailable")", "New Sessions: \(sessionScope.title)"]
        } else {
            context = [hub.is_builtin == true ? nil : hub.resolvedEndpoint]
        }
        let subtitle = ([hub.is_default ? "Default" : nil, hub.user] + context)
            .compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
        return VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            SettingsSummaryRow(title: title, subtitle: subtitle.isEmpty ? nil : subtitle, selectableIdentity: true) { } actions: {
                HStack(spacing: CitoTokens.Spacing.small) {
                    HubReadinessPill(hub: hub)
                    if let auth {
                        ProgressView().controlSize(.small).accessibilityHidden(true)
                        Text(auth.statusTitle).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted)).fixedSize()
                        Button("Cancel") { store.cancelHubAuth(auth.hub) }.buttonStyle(CitoGhostActionStyle())
                            .disabled(auth.cancelling)
                    } else if let quickAuth {
                        Button(quickAuth.title) { store.accessHub(hub, action: quickAuth) }.disabled(app.draftEditFenceActive)
                    } else {
                        Button("Manage…") { present(.edit(hub)) }.disabled(app.draftEditFenceActive || store.hubSavePending)
                    }
                    CitoOverflowMenu(label: "Options for \(title)") {
                        if quickAuth != nil || auth != nil {
                            Button("Manage…") { present(.edit(hub)) }.disabled(app.draftEditFenceActive || store.hubSavePending)
                        }
                        if let action = auth?.action ?? (quickAuth == nil ? hub.authenticationAction : nil) {
                            Button(action.title) { store.accessHub(hub, action: action) }.disabled(auth != nil || app.draftEditFenceActive)
                        }
                        Button(hub.enabled ? "Disable" : "Enable") { store.setHubEnabled(hub, enabled: !hub.enabled) }
                            .disabled(!canDisable || app.draftEditFenceActive)
                        if hub.enabled && !hub.is_default { Button("Set as Default") { store.setDefaultHub(hub) }.disabled(app.draftEditFenceActive) }
                        Button("Move Up") { store.moveHub(hub, up: true) }.disabled(index == 0 || app.draftEditFenceActive)
                        Button("Move Down") { store.moveHub(hub, up: false) }.disabled(index + 1 >= store.hubs.count || app.draftEditFenceActive)
                        if hub.is_builtin != true {
                            if store.canCopyHubInvite(hub) {
                                Divider()
                                HubInviteCopyActions(store: store, hub: hub)
                                    .disabled(store.inviteExportPending || app.draftEditFenceActive)
                            }
                            Divider()
                            Button("Remove…", role: .destructive) { store.removeHub(hub) }
                                .disabled(!store.canDisableOrRemove(hub) || app.draftEditFenceActive)
                        }
                    }.help("Options for \(title)")
                }.controlSize(.small)
            }
            if let auth { signInStrip(auth) }
            else if hub.connectionHealth == .attention, let detail = hub.diagnostic, detail != hub.readiness.label {
                CitoBanner(tone: .warning, message: detail)
            }
        }
    }

    private func signInStrip(_ auth: SettingsStore.HubAuthState) -> some View {
        let warning = auth.browserOpenFailed && !auth.cancelling
        let tone: CitoTone = warning ? .warning : .muted
        let message = auth.cancelling ? "Stopping this sign-in attempt…"
            : warning ? "Could not open your browser automatically."
            : auth.browserURL != nil ? "Finish signing in with your browser." : "Preparing sign-in…"
        let status = Label(message, systemImage: warning ? "exclamationmark.triangle" : "info.circle")
            .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(tone))
        return ViewThatFits(in: .horizontal) {
            HStack(spacing: CitoTokens.Spacing.small) {
                status.fixedSize()
                Spacer(minLength: 0)
                signInBrowserActions(auth)
            }
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                status.fixedSize(horizontal: false, vertical: true)
                signInBrowserActions(auth)
            }
        }.padding(CitoTokens.Spacing.small)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(CitoTokens.palette(tone).background, in: RoundedRectangle(cornerRadius: 8))
    }

    @ViewBuilder private func signInBrowserActions(_ auth: SettingsStore.HubAuthState) -> some View {
        if auth.canOpenBrowser, let key = store.hubAuthCopyKey(for: auth) {
            HStack(spacing: CitoTokens.Spacing.small) {
                if !auth.browserOpenFailed {
                    Button("Open Browser") { store.reopenHubAuthBrowser(auth.hub) }.buttonStyle(.bordered)
                }
                let result = feedback.result(for: key)
                Button(result == .copied ? "Copied" : result == .failed ? "Retry Copy" : "Copy Link") {
                    store.copyHubAuthLink(auth.hub)
                }.buttonStyle(CitoGhostActionStyle()).help("Copy sign-in link")
            }.controlSize(.small).fixedSize()
        }
    }

    @ViewBuilder private var managementDisclosure: some View {
        let hubs = store.hubs.filter { $0.supports_remote_management == true || $0.management_policy != nil || $0.activeManagers != nil }
        if let selected = hubs.first(where: { $0.name == managementHub }) ?? hubs.first {
            HStack(alignment: .top, spacing: CitoTokens.Spacing.tiny) {
                CitoDisclosureRow(isExpanded: $managementExpanded) {
                    VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
                        if hubs.count > 1 {
                            Picker("Hub", selection: Binding(get: { selected.name }, set: { managementHub = $0 })) {
                                ForEach(hubs, id: \.name) { Text(displayName($0)).tag($0.name) }
                            }
                        }
                        let hub = app.hub(selected.name) ?? selected
                        SettingsManagementPolicyControl(app: app, hub: hub).id(hub.action_authority)
                        CitoInlineRow(title: "Active Trusted Managers", trailing: {
                            Text(hub.activeManagers ?? "Unavailable").font(CitoTokens.tabular(CitoTokens.body))
                        })
                        if hub.active_grant_count.map({ $0 > 0 }) == true {
                            CitoActionBar {
                                Button("Revoke All…", role: .destructive) { store.reviewGrants(hub) }.disabled(!store.canReviewGrants(hub))
                                    .help("Load and review the active grants before revoking them.")
                            }
                        }
                    }.padding(.top, CitoTokens.Spacing.small)
                } label: { Text("Agent Management") }
                AgentManagementHelp()
            }
        }
    }

    private func displayName(_ hub: Hub) -> String { hub.is_builtin == true ? "This Mac" : hub.name }

    private var hostName: some View {
        CitoCard {
            if let name = store.hostName {
                if name.env_override {
                    CitoInlineRow(title: "This Mac Host Name", subtitle: "Set by the environment", trailing: {
                        Text(verbatim: name.effective).textSelection(.enabled)
                    }).help("Change the CITO_HOST_NAME environment setting to edit the effective name.")
                } else {
                    let dirty = app.drafts[.settingsHostName]?.dirty == true
                    SettingsSummaryRow(title: "This Mac Host Name") { } actions: {
                        HStack(spacing: CitoTokens.Spacing.small) {
                            TextField("This Mac Host Name", text: app.settingsText(.settingsHostName, original: name.configured ?? "", change: store.editHostName),
                                      prompt: CitoTokens.fieldPrompt(name.os_default))
                                .textFieldStyle(.plain).focused($hostNameFocused)
                                .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
                                .citoSearchFieldChrome(focused: hostNameFocused)
                                .onSubmit { if dirty { store.applyHostName() } }
                                .help("Current name: \(name.effective). Leave blank to use the system name (\(name.os_default)).")
                                .frame(idealWidth: 180, maxWidth: 200)
                            Button("Apply", action: store.applyHostName).disabled(!dirty)
                        }
                    }.disabled(app.draftEditFenceActive)
                }
            } else { CitoInlineRow(title: "This Mac Host Name", subtitle: "Unavailable") }
        }
    }

    private var sharing: some View {
        CitoCard {
            if let host = store.liveHost {
                CitoInlineRow(title: "Share This Mac", trailing: {
                    CitoStatusPill(tone: host.error == nil ? (host.running ? .success : .muted) : .warning,
                                   text: host.running ? "Running · :\(host.port)" : "Stopped")
                    Toggle("Share This Mac", isOn: Binding(get: { host.enabled }, set: { store.setHostSharing($0, from: host) }))
                        .toggleStyle(CitoToggleStyle(shape: .slider, showsLabel: false)).disabled(app.draftEditFenceActive || store.sharingPending)
                })
                if host.running { sharingAddresses(host) }
                let diagnostic = store.tabDiagnostic(in: .hubs, operation: .setHostHub)
                if let diagnostic { SettingsDiagnosticBanner(diagnostic: diagnostic) }
                else if let failure = host.action_error { CitoBanner(tone: .danger, message: failure) }
                if let failure = host.error, failure != (diagnostic?.message ?? host.action_error) {
                    CitoBanner(tone: .warning, message: failure)
                }
                CitoDisclosureRow(isExpanded: $sharingOptionsExpanded) {
                    sharingOptions(host).padding(.top, CitoTokens.Spacing.small)
                } label: { Text("Sharing Options") }
            } else { CitoInlineRow(title: "Share This Mac", subtitle: "Unavailable") }
        }
    }

    @ViewBuilder private func sharingAddresses(_ host: HostHubSummary) -> some View {
        let addresses = SettingsSharedAddress.addresses(for: host)
        if let selected = addresses.first(where: { $0.id == selectedAddress }) ?? addresses.first {
            Divider()
            if addresses.count > 1 {
                Picker("Address", selection: Binding(get: { selected.id }, set: { selectedAddress = $0 })) {
                    ForEach(addresses) { Text(verbatim: $0.title).tag($0.id) }
                }.pickerStyle(.menu)
            }
            Text(verbatim: selected.endpoint).font(CitoTokens.meta.monospaced()).textSelection(.enabled)
            if let mcp = selected.mcp {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                    Text("MCP URL").font(CitoTokens.secondary.weight(.medium))
                    CitoCopyableValue(value: mcp, key: .init(endpoint: .url(selected.id), action: .mcpURL), feedback: feedback)
                }.accessibilityElement(children: .contain).accessibilityLabel("MCP URL")
            }
            HStack(spacing: CitoTokens.Spacing.small) {
                if let invite = selected.invite, !invite.isEmpty { secretCopy("Copy Invite", value: invite, endpoint: selected.id, action: .inviteCommand) }
                if host.access == .token, !host.token.isEmpty { secretCopy("Copy Access Token", value: host.token, endpoint: selected.id, action: .field("accessToken")) }
            }
        }
    }

    private func secretCopy(_ title: String, value: String, endpoint: OpaqueString, action: CopyFeedbackKey.Action) -> some View {
        let key = CopyFeedbackKey(endpoint: .url(endpoint), action: action)
        let result = feedback.result(for: key)
        return Button(result == .copied ? "Copied" : result == .failed ? "Copy Failed — Retry" : title) {
            feedback.perform(key) { copyToPasteboard(value) }
        }.help(title).accessibilityLabel(result == .copied ? "\(title): Copied" : result == .failed ? "\(title): Failed, retry" : title)
    }

    private func sharingOptions(_ host: HostHubSummary) -> some View {
        let dirty = app.drafts[.settingsHostPort]?.dirty == true
        return VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            MessageSafetyPicker(selection: Binding(get: { HubTrust(projected: host.trust) }, set: { store.setHostTrust($0, from: host) }))
            Picker("Access", selection: Binding(get: { host.access }, set: { store.setHostAccess($0, from: host) })) {
                Text("No Auth").tag(HostHubSummary.Access.none)
                Text("Token").tag(HostHubSummary.Access.token)
            }.pickerStyle(.menu)
            HStack(spacing: CitoTokens.Spacing.small) {
                TextField("Port", text: app.settingsText(.settingsHostPort, original: String(host.port), change: store.editHostPort))
                    .monospacedDigit().onSubmit { if dirty && !store.sharingPending && !app.draftEditFenceActive { store.applyHostPort() } }
                Button("Apply Port", action: store.applyHostPort).disabled(!dirty)
            }
        }.disabled(app.draftEditFenceActive || store.sharingPending)
    }
}

struct AgentManagementHelp: View {
    var body: some View {
        CitoHelpButton(title: "Agent Management",
                       explanation: "Agent Management controls whether other agents can request changes to your sessions. Incoming Message Safety separately controls warnings on messages from unverified senders.",
                       consequence: "Revoking trusted managers removes saved permissions. Policy changes take effect immediately.")
    }
}

@MainActor
struct SettingsManagementPolicyControl: View {
    @ObservedObject var app: AppStore
    let hub: Hub
    @State private var request: String?

    var body: some View {
        if let policy = hub.management_policy {
            if liveAuthority != nil {
                TimelineView(.periodic(from: .now, by: 1)) { _ in
                    LabeledContent("Agent Management") {
                        CitoSegmentedPicker(label: "Agent Management", options: ManagementPolicy.allCases,
                                            selection: Binding(get: { policy }, set: { setPolicy($0) }),
                                            title: { $0.rawValue.capitalized }).controlSize(.regular)
                    }.disabled(app.draftEditFenceActive || request.map(app.isPending) == true)
                }
            } else {
                CitoInlineRow(title: "Agent Management", trailing: { Text(policy.rawValue.capitalized) })
            }
        }
    }

    private var liveAuthority: ChannelAuthority? {
        guard let live = app.hub(hub.name), live.readiness == .connected, live.can_manage_trust == true,
              live.management_policy == hub.management_policy, let authority = live.action_authority,
              authority.instance != nil, authority == hub.action_authority else { return nil }
        return authority
    }

    private func setPolicy(_ policy: ManagementPolicy) {
        guard !app.draftEditFenceActive, policy != hub.management_policy, let authority = liveAuthority,
              request.map(app.isPending) != true else { return }
        let name = hub.name
        request = app.submit(.init(.managementPolicy, fields: ["hub": name, "expected_authority": authority.wireValue,
                                                               "policy": policy.rawValue]), fence: { [weak app] in
            app?.hub(name).flatMap { $0.action_authority == authority ? ControlFence($0) : nil }
        })
    }
}
