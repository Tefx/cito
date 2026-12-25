import SwiftUI

struct PromptGuardPicker: View {
    @Binding var selection: HubTrust

    var body: some View {
        Picker("Prompt Guard", selection: $selection) {
            ForEach(HubTrust.allCases, id: \.self) { Text($0.title).tag($0) }
        }.pickerStyle(.menu).help("Protected adds a prompt-injection warning before waking agents. Trusted omits the warning.")
    }
}

struct HubReadinessPill: View {
    let readiness: HubReadiness

    var body: some View {
        let tone: CitoTone = switch readiness {
        case .connected: .success
        case .connecting: .accent
        case .disabled: .muted
        default: .warning
        }
        CitoStatusPill(tone: tone, text: readiness.label).fixedSize(horizontal: false, vertical: true)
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
        case add, edit(Hub), join
        var id: SettingsStore.DiagnosticSheet { if case .join = self { .hubInvite } else { .hubEditor } }
    }

    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    @ObservedObject private var feedback: CopyFeedback
    @Binding var requestedEditor: Hub?
    @State private var sheet: Sheet?
    @State private var sharingOptionsOpen = false
    @State private var selectedAddress: OpaqueString?
    @State private var managementHub: String?
    @State private var managementExpanded: Bool

    init(store: SettingsStore, app: AppStore, requestedEditor: Binding<Hub?> = .constant(nil), managementExpanded: Bool = false) {
        self.store = store
        self.app = app
        self.feedback = app.copyFeedback
        _requestedEditor = requestedEditor
        _managementExpanded = State(initialValue: managementExpanded)
    }

    var body: some View {
        CitoSettingsPage {
            SettingsTabDiagnostic(store: store, tab: .hubs)
            CitoSection(title: "Connected Hubs", trailing: {
                HStack(spacing: CitoTokens.Spacing.small) {
                    Button("Add Hub…") { present(.add) }
                    Button("Join Hub…") { present(.join) }
                }.controlSize(.small).disabled(app.draftEditFenceActive || store.hubSavePending)
            }) {
                if store.hubs.isEmpty {
                    CitoEmptyState(icon: "network", title: "No Hub profiles", description: "Add a Hub or review an invite to connect.")
                }
                ForEach(Array(store.hubs.enumerated()), id: \.element.name) { index, hub in hubRow(hub, index: index) }
                managementDisclosure
            }
            hostName
            sharing
        }
        .sheet(item: $sheet) { destination in
            switch destination {
            case .add: SettingsHubEditor(store: store, app: app, original: nil)
            case .edit(let hub): SettingsHubEditor(store: store, app: app, original: hub)
            case .join: SettingsInviteReview(store: store, app: app)
            }
        }
        .onAppear(perform: openRequestedEditor)
        .onChange(of: requestedEditor) { _ in openRequestedEditor() }
        .onChange(of: store.liveHost?.enabled) { if $0 == false { sharingOptionsOpen = false } }
    }

    private func openRequestedEditor() {
        guard let hub = requestedEditor else { return }
        requestedEditor = nil
        present(.edit(hub))
    }

    private func present(_ destination: Sheet) {
        guard sheet == nil, !app.draftEditFenceActive, !store.hubSavePending else { return }
        let profile: String? = switch destination { case .add: ""; case .edit(let hub): hub.name; case .join: nil }
        if app.hasHubProfileDraft(excluding: profile) {
            store.reportDiagnostic("Save or cancel the open Hub profile draft before starting another review.",
                                   operation: .setupSaveHub, owner: store.diagnosticOwner)
            return
        }
        sheet = destination
    }

    private func hubRow(_ hub: Hub, index: Int) -> some View {
        let title = displayName(hub)
        let quickAuth = hub.readiness.recovery?.hubAction != nil ? hub.readiness.recovery : nil
        let canDisable = !hub.enabled || store.canDisableOrRemove(hub)
        let mcpURL = hub.enabled && hub.readiness == .connected ? hub.advertisedMCPURL : nil
        let copyKey = mcpURL.map { CopyFeedbackKey(endpoint: .url(.init(wrappedValue: $0)), action: .mcpURL) }
        return CitoCard {
            SettingsSummaryRow(title: title, subtitle: hub.user.flatMap { $0.isEmpty ? nil : $0 }) { } actions: {
                HStack(spacing: CitoTokens.Spacing.small) {
                    if hub.is_default { CitoStatusPill(tone: .muted, text: "Default") }
                    HubReadinessPill(readiness: hub.readiness)
                    if let quickAuth {
                        Button(quickAuth.title) { store.accessHub(hub, action: quickAuth) }.disabled(app.draftEditFenceActive)
                    } else {
                        Button("Edit…") { present(.edit(hub)) }.disabled(app.draftEditFenceActive || store.hubSavePending)
                    }
                    CitoOverflowMenu(label: "Options for \(title)") {
                        if quickAuth != nil { Button("Edit Hub…") { present(.edit(hub)) }.disabled(app.draftEditFenceActive || store.hubSavePending) }
                        else if let action = hub.authenticationAction {
                            Button(action.title) { store.accessHub(hub, action: action) }.disabled(app.draftEditFenceActive)
                        }
                        if hub.enabled && !hub.is_default { Button("Set as Default") { store.setDefaultHub(hub) }.disabled(app.draftEditFenceActive) }
                        Button("Move Up") { store.moveHub(hub, up: true) }.disabled(index == 0 || app.draftEditFenceActive)
                        Button("Move Down") { store.moveHub(hub, up: false) }.disabled(index + 1 >= store.hubs.count || app.draftEditFenceActive)
                        if let mcpURL, let copyKey {
                            Button(feedback.result(for: copyKey) == .copied ? "Copied" : "Copy MCP URL") {
                                feedback.perform(copyKey) { copyToPasteboard(mcpURL) }
                            }
                        }
                        if hub.is_builtin != true {
                            Divider()
                            Button("Remove…", role: .destructive) { store.removeHub(hub) }
                                .disabled(!store.canDisableOrRemove(hub) || app.draftEditFenceActive)
                        }
                    }.help("Options for \(title)")
                }.controlSize(.small)
            }
            HStack(spacing: CitoTokens.Spacing.small) {
                Text(verbatim: hub.is_builtin == true ? "Built-in Hub on this Mac" : hub.resolvedEndpoint)
                    .font(CitoTokens.meta.monospaced()).textSelection(.enabled)
                Spacer(minLength: 0)
                if let copyKey, feedback.result(for: copyKey) == .copied { CitoStatusPill(tone: .success, text: "Copied") }
                Toggle("Enabled", isOn: Binding(get: { hub.enabled }, set: { store.setHubEnabled(hub, enabled: $0) }))
                    .toggleStyle(.switch).controlSize(.small).fixedSize()
                    .disabled(!canDisable || app.draftEditFenceActive)
                    .help(!canDisable ? "At least one Hub must stay enabled." : "Enable or disable this Hub")
            }
            if let mcpURL, let copyKey, feedback.result(for: copyKey) == .failed {
                CitoBanner(tone: .warning, message: "Could not copy the MCP URL automatically. Select and copy it below.")
                Text(verbatim: mcpURL).font(CitoTokens.meta.monospaced()).textSelection(.enabled)
            }
            if let detail = hub.diagnostic, detail != hub.readiness.label {
                CitoBanner(tone: .warning, message: detail)
            }
        }
    }

    @ViewBuilder private var managementDisclosure: some View {
        let hubs = store.hubs.filter { $0.supports_remote_management == true || $0.management_policy != nil || $0.activeManagers != nil }
        if let selected = hubs.first(where: { $0.name == managementHub }) ?? hubs.first {
            DisclosureGroup("Agent Management", isExpanded: $managementExpanded) {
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
            }.disclosureGroupStyle(LegibleDisclosureStyle())
        }
    }

    private func displayName(_ hub: Hub) -> String { hub.is_builtin == true ? "This Mac" : hub.name }

    private var hostName: some View {
        CitoSection(title: "This Mac Host Name") {
            CitoCard {
                if let name = store.hostName {
                    if name.env_override {
                        CitoInlineRow(title: name.effective, subtitle: "Set by the environment")
                            .help("Change the CITO_HOST_NAME environment setting to edit the effective name.")
                    } else {
                        let dirty = app.drafts[.settingsHostName]?.dirty == true
                        HStack(spacing: CitoTokens.Spacing.small) {
                            if dirty || name.effective != (name.configured ?? name.os_default) {
                                Text(verbatim: name.effective).lineLimit(1).help("Current name: \(name.effective)")
                            }
                            TextField("Host Name", text: app.settingsText(.settingsHostName, original: name.configured ?? "", change: store.editHostName),
                                      prompt: Text(verbatim: name.os_default)).labelsHidden().onSubmit(store.applyHostName)
                                .help("Current name: \(name.effective). Leave blank to use the system name (\(name.os_default)).")
                            Button("Apply", action: store.applyHostName).disabled(!dirty)
                        }.disabled(app.draftEditFenceActive)
                    }
                } else { CitoInlineRow(title: "Host name information is unavailable.") }
            }
        }
    }

    private var sharing: some View {
        CitoSection(title: "Share This Mac as a Hub") {
            CitoCard {
                if let host = store.liveHost {
                    CitoInlineRow(title: "Share This Mac", trailing: {
                        CitoStatusPill(tone: host.error == nil ? (host.running ? .success : .muted) : .warning,
                                       text: host.running ? "Running · :\(host.port)" : "Stopped")
                        Toggle("Share This Mac", isOn: Binding(get: { host.enabled }, set: { store.setHostSharing($0, from: host) }))
                            .labelsHidden().toggleStyle(.switch).disabled(app.draftEditFenceActive || store.sharingPending)
                    })
                    if host.running { sharingAddresses(host) }
                    let diagnostic = store.tabDiagnostic(in: .hubs, operation: .setHostHub)
                    if let diagnostic { SettingsDiagnosticBanner(diagnostic: diagnostic) }
                    else if let failure = host.action_error { CitoBanner(tone: .danger, message: failure) }
                    if let failure = host.error, failure != (diagnostic?.message ?? host.action_error) {
                        CitoBanner(tone: .warning, message: failure)
                    }
                    DisclosureGroup("Sharing Options", isExpanded: $sharingOptionsOpen) {
                        sharingOptions(host).padding(.top, CitoTokens.Spacing.small)
                    }.disclosureGroupStyle(LegibleDisclosureStyle())
                } else { CitoInlineRow(title: "Hub sharing information is unavailable.") }
            }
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
            PromptGuardPicker(selection: Binding(get: { HubTrust(projected: host.trust) }, set: { store.setHostTrust($0, from: host) }))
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

@MainActor
struct SettingsManagementPolicyControl: View {
    @ObservedObject var app: AppStore
    let hub: Hub
    @State private var request: String?

    var body: some View {
        if let policy = hub.management_policy {
            if liveAuthority != nil {
                TimelineView(.periodic(from: .now, by: 1)) { _ in
                    Picker("Agent Management", selection: Binding(get: { policy }, set: { setPolicy($0) })) {
                        ForEach(ManagementPolicy.allCases, id: \.self) { Text($0.rawValue.capitalized).tag($0) }
                    }.pickerStyle(.segmented)
                        .disabled(app.draftEditFenceActive || request.map(app.isPending) == true)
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
