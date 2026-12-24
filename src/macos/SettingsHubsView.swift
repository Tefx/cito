import SwiftUI

struct PromptGuardPicker: View {
    @Binding var selection: HubTrust

    var body: some View {
        LabeledContent("Prompt Guard") {
            Picker("Prompt Guard", selection: $selection) {
                ForEach(HubTrust.allCases, id: \.self) { Text($0.title).tag($0) }
            }.labelsHidden().searchFieldOutline()
        }.help("Protected adds a prompt-injection warning before waking agents. Trusted omits the warning.")
    }
}

@MainActor
struct SettingsHubsView: View {
    private enum Sheet: Identifiable {
        case add, edit(Hub), join
        var id: String {
            switch self { case .add: "add"; case .edit: "edit"; case .join: "join" }
        }
    }

    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    @State private var sheet: Sheet?
    @State private var copied: String?

    var body: some View {
        Form {
            Section("Connected Hubs") {
                ViewThatFits(in: .horizontal) {
                    HStack { add; join }
                    VStack(alignment: .leading) { add; join }
                }.disabled(app.draftEditFenceActive)
                if store.hubs.isEmpty { Text("No Hub profiles are available.").foregroundStyle(NativeSurfaceTokens.secondary) }
                ForEach(Array(store.hubs.enumerated()), id: \.element.name) { index, hub in
                    hubRow(hub, index: index)
                }
            }
            hostName
            sharing
        }.formStyle(.grouped)
            .sheet(item: $sheet) { destination in
                switch destination {
                case .add: SettingsHubEditor(store: store, app: app, original: nil)
                case .edit(let hub): SettingsHubEditor(store: store, app: app, original: hub)
                case .join: SettingsInviteReview(store: store, app: app)
                }
            }
    }

    private var add: some View { Button("Add Hub…") { sheet = .add } }
    private var join: some View { Button("Join Hub…") { sheet = .join } }

    private func hubRow(_ hub: Hub, index: Int) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(hub.name).fontWeight(.semibold)
                if hub.is_default { Text("Default").font(.caption).foregroundStyle(NativeSurfaceTokens.secondary) }
                Spacer()
                Text(hub.readiness.label).font(.callout)
            }
            if !hub.resolvedEndpoint.isEmpty {
                Text(hub.resolvedEndpoint).font(.caption.monospaced()).textSelection(.enabled)
            }
            if let detail = hub.diagnostic { Text(detail).foregroundStyle(NativeSurfaceTokens.secondary) }
            if let user = hub.user, !user.isEmpty {
                LabeledContent("Account") { Text(verbatim: user).foregroundStyle(NativeSurfaceTokens.secondary) }
            }
            HStack {
                Toggle("Enabled", isOn: Binding(get: { hub.enabled }, set: { store.setHubEnabled(hub, enabled: $0) }))
                    .toggleStyle(OutlinedToggleStyle(mark: .checkbox))
                    .disabled(hub.enabled && !store.canDisableOrRemove(hub))
                    .help(hub.enabled && !store.canDisableOrRemove(hub) ? "At least one Hub must stay enabled." : "Enable or disable this Hub")
                Spacer(minLength: 4)
                Button("Edit…") { sheet = .edit(hub) }
                Menu("Options") {
                    if hub.enabled && !hub.is_default { Button("Set as Default") { store.setDefaultHub(hub) } }
                    Button("Move Up") { store.moveHub(hub, up: true) }.disabled(index == 0)
                    Button("Move Down") { store.moveHub(hub, up: false) }.disabled(index + 1 >= store.hubs.count)
                    if hub.is_builtin != true {
                        Divider()
                        Button("Remove…", role: .destructive) { store.removeHub(hub) }.disabled(!store.canDisableOrRemove(hub))
                    }
                }.fixedSize()
            }.disabled(app.draftEditFenceActive)
            if let action = hub.authenticationAction {
                Button(action.title) { store.accessHub(hub, action: action) }.disabled(app.draftEditFenceActive)
            }
            if hub.supports_remote_management == true || hub.management_policy != nil || hub.activeManagers != nil {
                SettingsManagementControls(store: store, app: app, hub: hub)
            }
        }.padding(.vertical, 3)
    }

    private var hostName: some View {
        Section("This Mac Host Name") {
            if let name = store.hostName {
                LabeledContent("Current Name") { Text(verbatim: name.effective).foregroundStyle(NativeSurfaceTokens.secondary) }
                if name.env_override {
                    Text("The environment overrides the host name. Change it there to edit the effective name.")
                        .foregroundStyle(NativeSurfaceTokens.secondary)
                } else {
                    TextField("Override", text: app.settingsText(.settingsHostName, original: name.configured ?? "", change: store.editHostName),
                              prompt: Text(name.os_default)).onSubmit(store.applyHostName)
                        .disabled(app.draftEditFenceActive)
                    Button("Apply Host Name", action: store.applyHostName)
                        .disabled(app.drafts[.settingsHostName]?.dirty != true || app.draftEditFenceActive)
                    Text("Leave blank to use the system name.").foregroundStyle(NativeSurfaceTokens.secondary)
                }
            } else { Text("Host name information is unavailable.").foregroundStyle(NativeSurfaceTokens.secondary) }
        }
    }

    private var sharing: some View {
        Section("Share This Mac as a Hub") {
            if let host = store.liveHost {
                Toggle("Share This Mac", isOn: Binding(get: { host.enabled }, set: { store.setHostSharing($0, from: host) }))
                    .toggleStyle(OutlinedToggleStyle(mark: .checkbox))
                    .disabled(app.draftEditFenceActive || store.sharingPending)
                LabeledContent("Listener") {
                    Text(host.running ? "Running on port \(host.port)" : "Stopped").foregroundStyle(NativeSurfaceTokens.secondary)
                }
                PromptGuardPicker(selection: Binding(get: { HubTrust(projected: host.trust) },
                                                      set: { store.setHostTrust($0, from: host) }))
                    .disabled(app.draftEditFenceActive || store.sharingPending)
                LabeledContent("Access") {
                    Picker("Access", selection: Binding(get: { host.access }, set: { store.setHostAccess($0, from: host) })) {
                        Text("No Auth").tag(HostHubSummary.Access.none)
                        Text("Token").tag(HostHubSummary.Access.token)
                    }.labelsHidden().searchFieldOutline()
                }.disabled(app.draftEditFenceActive || store.sharingPending)
                if host.running {
                    ForEach(sharingAddresses(host), id: \.endpoint) { address in
                        VStack(alignment: .leading, spacing: 4) {
                            Text(address.endpoint).font(.caption.monospaced()).textSelection(.enabled)
                            if let invite = address.invite, !invite.isEmpty { copyButton("Copy Invite", value: invite) }
                            if let mcp = address.mcp, !mcp.isEmpty { copyButton("Copy MCP URL", value: mcp) }
                        }
                    }
                    if !host.token.isEmpty && host.access == .token {
                        copyButton("Copy Access Token", value: host.token)
                    }
                }
                TextField("Port", text: app.settingsText(.settingsHostPort, original: String(host.port), change: store.editHostPort))
                    .disabled(app.draftEditFenceActive).onSubmit(store.applyHostPort)
                Button("Apply Port", action: store.applyHostPort)
                    .disabled(app.drafts[.settingsHostPort]?.dirty != true || app.draftEditFenceActive || store.sharingPending)
                if let error = store.portError ?? host.action_error ?? host.error { Text(error).textSelection(.enabled) }
            } else { Text("Hub sharing information is unavailable.").foregroundStyle(NativeSurfaceTokens.secondary) }
        }
    }

    private struct SharedAddress {
        let endpoint: String
        let invite: String?
        let mcp: String?
    }

    private func sharingAddresses(_ host: HostHubSummary) -> [SharedAddress] {
        let addresses = [SharedAddress(endpoint: host.endpoint_url, invite: host.invite_command, mcp: host.mcp_url),
                         host.lan_url.map { SharedAddress(endpoint: $0, invite: host.lan_invite_command, mcp: host.lan_mcp_url) },
                         host.tailscale_url.map { SharedAddress(endpoint: $0, invite: host.tailscale_invite_command, mcp: host.tailscale_mcp_url) }]
        var seen = Set<String>()
        return addresses.compactMap { $0 }.filter { !$0.endpoint.isEmpty && seen.insert($0.endpoint).inserted }
    }

    private func copyButton(_ label: String, value: String) -> some View {
        // Store only the affordance identity, not the credential or invite payload.
        Button(label) { if copyToPasteboard(value) { copied = label } }
            .help(copied == label ? "Copied to the clipboard" : label)
    }
}

@MainActor
private struct SettingsManagementControls: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    let hub: Hub
    @State private var request: String?

    var body: some View {
        if let policy = hub.management_policy {
            TimelineView(.periodic(from: .now, by: 1)) { _ in
                Picker("Management Policy", selection: Binding(get: { policy }, set: { setPolicy($0) })) {
                    ForEach(ManagementPolicy.allCases, id: \.self) { Text($0.rawValue.capitalized).tag($0) }
                }.disabled(liveAuthority == nil || app.draftEditFenceActive || request.map(app.isPending) == true)
            }
        }
        LabeledContent("Active Trusted Managers") {
            Text(hub.activeManagers ?? "Unavailable").foregroundStyle(NativeSurfaceTokens.secondary)
        }
        if hub.active_grant_count.map({ $0 > 0 }) == true {
            Button("Revoke All…", role: .destructive) { store.reviewGrants(hub) }
                .disabled(!store.canReviewGrants(hub))
                .help("Load and review the active grants before revoking them.")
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
