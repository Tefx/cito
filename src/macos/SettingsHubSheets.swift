import SwiftUI

@MainActor
struct SettingsHubEditor: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    let original: Hub?
    @Environment(\.dismiss) private var dismiss
    @State private var tokenEndpoint: OpaqueString?
    @State private var submitted: HubSubmission?

    private struct HubSubmission {
        let name: String
        let endpoint: String
        let hasDrafts: Bool
    }

    private var saveRequested: Bool { submitted != nil }
    private enum Field: String, CaseIterable { case name, url, auth, user, token, issuer, clientID, port }
    private var profile: HubFormProfile? { original?.formProfile }
    private var builtIn: Bool { original?.is_builtin == true }
    private var endpoint: String { binding(.url).wrappedValue.trimmedWhitespace }
    private var auth: HubFormAuthMode { HubFormAuthMode(rawValue: binding(.auth).wrappedValue) ?? .auto }
    private var name: String { binding(.name).wrappedValue.trimmedWhitespace }
    private var token: String { binding(.token).wrappedValue }
    private var redirectPort: String { binding(.port).wrappedValue.trimmedWhitespace }
    private var previewEndpoint: OpaqueString? {
        original == nil && name.isEmpty && validEndpoint && !saveRequested
            ? .init(wrappedValue: endpoint) : nil
    }

    var body: some View {
        VStack(spacing: 0) {
            Form {
                Section(original == nil ? "Add Hub" : "Edit Hub") {
                    TextField(original == nil ? "Name (optional)" : "Name", text: binding(.name))
                    if builtIn { LabeledContent("Hub URL", value: original?.resolvedEndpoint ?? "Local") }
                    else {
                        TextField("Hub URL", text: binding(.url),
                                  prompt: Text(verbatim: "https://hub.example.com").foregroundColor(NativeSurfaceTokens.secondary))
                    }
                    if let previewEndpoint {
                        if let proposed = store.suggestedHubName(for: previewEndpoint.wrappedValue) {
                            LabeledContent("Suggested name") {
                                Text(verbatim: singleLineDisplayText(proposed))
                                    .foregroundStyle(NativeSurfaceTokens.secondary).textSelection(.enabled)
                            }
                        } else {
                            Text("Leave the name blank to let Cito name this Hub from its URL.").foregroundStyle(NativeSurfaceTokens.secondary)
                        }
                    }
                    if !builtIn {
                        Picker("Access", selection: binding(.auth)) {
                            Text("Automatic").tag(HubFormAuthMode.auto.rawValue)
                            Text("No Authentication").tag(HubFormAuthMode.none.rawValue)
                            Text("Shared Access Token").tag(HubFormAuthMode.token.rawValue)
                            Text("OpenID Connect").tag(HubFormAuthMode.oidc.rawValue)
                        }
                        switch auth {
                        case .token:
                            TextField("User", text: binding(.user))
                            SecureField("Access Token", text: binding(.token), prompt: Text(canKeepToken ? "Leave blank to keep saved token" : "Enter a token for this URL"))
                                .disabled(!validEndpoint)
                            Text("If the Hub URL changes, enter its token again. Cito does not transfer tokens to a different URL.")
                                .foregroundStyle(NativeSurfaceTokens.secondary)
                        case .oidc:
                            TextField("Issuer URL", text: binding(.issuer), prompt: Text(verbatim: "https://id.example.com").foregroundColor(NativeSurfaceTokens.secondary))
                            TextField("Client ID", text: binding(.clientID))
                            TextField("Redirect Port", text: binding(.port), prompt: Text("Optional"))
                        case .auto, .none: EmptyView()
                        }
                    }
                }.disabled(app.draftEditFenceActive || saveRequested)
                if let error = store.error, saveRequested { Text(error).textSelection(.enabled) }
                if saveRequested && store.error == nil {
                    Text(savedProfile ? "Hub profile saved." : "Check Connected Hubs for the saved profile.")
                } else if !isCurrent {
                    Text("This profile changed. Close and reopen it before saving.")
                }
            }.formStyle(.grouped)
            Divider()
            HStack {
                Spacer()
                Button(saveRequested ? "Done" : "Cancel", action: close).keyboardShortcut(.cancelAction)
                if !saveRequested {
                    Button("Save Hub", action: save).keyboardShortcut(.defaultAction)
                        .disabled(!valid || app.draftEditFenceActive || !isCurrent)
                } else if store.error != nil {
                    Button("Edit and Retry") { submitted = nil }
                        .disabled(app.draftEditFenceActive || !isCurrent)
                }
            }.padding(12)
        }.frame(width: 480, height: 410)
            .background(Color(nsColor: .windowBackgroundColor))
            .onChange(of: app.confirmation?.id) { _ in if app.restartIsOffered { dismiss() } }
            .task(id: previewEndpoint) {
                guard let previewEndpoint else { store.clearHubNamePreview(); return }
                guard store.suggestedHubName(for: previewEndpoint.wrappedValue) == nil else { return }
                do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
                guard !Task.isCancelled else { return }
                store.previewHubName(for: previewEndpoint.wrappedValue)
            }
            .onDisappear(perform: store.clearHubNamePreview)
    }

    private func initial(_ field: Field) -> String {
        switch field {
        case .name: profile?.name ?? ""
        case .url: profile?.url ?? ""
        case .auth: profile?.auth.rawValue ?? HubFormAuthMode.auto.rawValue
        case .user: profile?.user ?? ""
        case .token: ""
        case .issuer: profile?.issuer ?? ""
        case .clientID: profile?.clientId ?? ""
        case .port: profile?.redirectPort ?? ""
        }
    }

    private func key(_ field: Field) -> SettingsStore.HubField { .init(name: original?.name ?? "", key: field.rawValue) }

    private func binding(_ field: Field) -> Binding<String> {
        let value = initial(field)
        return app.settingsText(.settingsHubField(key(field)), original: value) { text in
            guard !app.draftEditFenceActive else { return }
            let destinationChanged = field == .url && !endpoint.utf8.elementsEqual(text.trimmedWhitespace.utf8)
            if destinationChanged || field == .auth {
                tokenEndpoint = nil
                app.discard(.settingsHubField(key(.token)))
            }
            if field == .token { tokenEndpoint = .init(wrappedValue: endpoint) }
            store.editHub(key(field), text: text, original: value)
        }
    }

    private var validEndpoint: Bool { SettingsStore.validInviteURL(endpoint) }

    private var canKeepToken: Bool {
        original?.has_saved_token == true && profile?.url.utf8.elementsEqual(endpoint.utf8) == true
    }

    private var valid: Bool {
        guard original == nil || !name.isEmpty, builtIn || validEndpoint else { return false }
        if auth == .token {
            if token.trimmedWhitespace.isEmpty { return canKeepToken }
            return tokenEndpoint == OpaqueString(wrappedValue: endpoint)
        }
        if auth == .oidc && !redirectPort.isEmpty { return Int(redirectPort).map { (0...65535).contains($0) } == true }
        return true
    }

    private var isCurrent: Bool {
        guard let original else { return true }
        return store.hubs.contains { $0.name == original.name && ControlFence($0) == ControlFence(original) }
    }

    private var savedProfile: Bool {
        guard let submitted, submitted.hasDrafts, !hasDrafts else { return false }
        return store.hubs.contains { (submitted.name.isEmpty || $0.name == submitted.name) &&
            (builtIn || $0.formProfile.url.utf8.elementsEqual(submitted.endpoint.utf8)) }
    }

    private var hasDrafts: Bool {
        Field.allCases.contains { app.drafts[.settingsHubField(key($0))]?.dirty == true }
    }

    private func save() {
        guard valid, isCurrent, !app.draftEditFenceActive else { return }
        let access = auth
        let submission = HubSubmission(name: name, endpoint: endpoint, hasDrafts: hasDrafts)
        guard store.saveHub(original: original, name: name, url: endpoint, auth: access,
                      user: access == .token ? binding(.user).wrappedValue : nil,
                      token: access == .token ? token : nil, tokenURL: tokenEndpoint?.wrappedValue,
                      issuer: access == .oidc ? binding(.issuer).wrappedValue : nil,
                      clientID: access == .oidc ? binding(.clientID).wrappedValue : nil,
                      redirectPort: access == .oidc ? Int(redirectPort) : nil) else { return }
        submitted = submission
    }

    private func close() {
        guard !app.draftEditFenceActive else { dismiss(); return }
        for field in Field.allCases { app.discard(.settingsHubField(key(field))) }
        dismiss()
    }
}

@MainActor
struct SettingsInviteReview: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    @Environment(\.dismiss) private var dismiss
    @State private var didRequest = false
    @State private var reviewed: SettingsStore.InviteReview?
    @State private var previousError: String?
    @State private var joining = false
    @State private var clipboardEmpty = false

    var body: some View {
        VStack(spacing: 0) {
            Form {
                Section("Join Hub") {
                    Text("Copy an invite or Hub URL and review it here before connecting. Reviewing does not change your Hub profiles.")
                    Button("Review Clipboard Invite") {
                        let raw = NSPasteboard.general.string(forType: .string) ?? ""
                        reviewed = nil
                        didRequest = false
                        clipboardEmpty = raw.trimmedWhitespace.isEmpty
                        guard !clipboardEmpty else { return }
                        previousError = store.error
                        store.reviewInvite(raw)
                        didRequest = true
                    }.disabled(app.draftEditFenceActive || joining || hasHubDraft)
                    if clipboardEmpty { Text("The clipboard does not contain an invite.") }
                    if hasHubDraft { Text("Finish your Hub profile draft before reviewing another invite.") }
                    if let error = store.error, didRequest, error != previousError || reviewed == nil {
                        Text(error).textSelection(.enabled)
                    }
                }
                if let review = reviewed { reviewSection(review) }
                else if didRequest && !joining && store.error == nil { ProgressView("Reviewing invite…") }
            }.formStyle(.grouped)
            Divider()
            HStack {
                Spacer()
                Button(joining ? "Done" : "Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                if let review = reviewed, review == store.invite {
                    Button("Join Hub") {
                        previousError = store.error
                        store.joinInvite(review)
                        joining = true
                    }.keyboardShortcut(.defaultAction).disabled(!review.canJoin || joining || app.draftEditFenceActive)
                }
            }.padding(12)
        }.frame(width: 480, height: 410)
            .background(Color(nsColor: .windowBackgroundColor))
            .onChange(of: store.error) { if $0 != nil { joining = false } }
            .onChange(of: store.invite) { invite in
                if joining && invite == nil { dismiss() }
                else if didRequest { reviewed = invite }
            }
            .onChange(of: app.confirmation?.id) { _ in if app.restartIsOffered { dismiss() } }
    }

    private var hasHubDraft: Bool {
        app.drafts.contains { editor, draft in
            if case .settingsHubField = editor { return draft.dirty }
            return false
        }
    }

    private func reviewSection(_ review: SettingsStore.InviteReview) -> some View {
        Section("Invite Review") {
            if let name = review.config.resolved_name ?? review.config.name { LabeledContent("Hub", value: name) }
            if let endpoint = review.config.endpoint { LabeledContent("Endpoint", value: endpoint) }
            if let access = review.config.authenticationMode { LabeledContent("Access", value: access) }
            if let issuer = review.config.oidcIssuerURL { LabeledContent("Issuer", value: issuer) }
            if let client = review.config.oidcClientID { LabeledContent("Client ID", value: client) }
            if let account = review.config.user { LabeledContent("Account", value: account) }
            if review.usesInviteToken { Text("This invite contains a token for the reviewed endpoint. The token is not displayed.") }
            if review.config.review?.rejoin == true { Text("This invite reconnects an existing profile.") }
            Text("To join a different endpoint, copy and review its URL separately.").foregroundStyle(NativeSurfaceTokens.secondary)
        }
    }
}
