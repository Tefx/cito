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
    private enum Field: String, CaseIterable { case name, url, auth, trust, user, token, issuer, clientID, port }
    private var profile: HubFormProfile? { original?.formProfile }
    private var builtIn: Bool { original?.is_builtin == true }
    private var endpoint: String { binding(.url).wrappedValue.trimmedWhitespace }
    private var auth: HubFormAuthMode { HubFormAuthMode(rawValue: binding(.auth).wrappedValue) ?? .auto }
    private var name: String { binding(.name).wrappedValue.trimmedWhitespace }
    private var token: String { binding(.token).wrappedValue }
    private var redirectPort: String { binding(.port).wrappedValue.trimmedWhitespace }
    private var previewTarget: SettingsStore.HubNameTarget? {
        !builtIn && name.isEmpty && validEndpoint ? .init(endpoint, original: original) : nil
    }

    var body: some View {
        let proposal = previewTarget.flatMap(store.hubNameProposal(for:))
        VStack(spacing: 0) {
            Form {
                Section(original == nil ? "Add Hub" : "Edit Hub") {
                    if builtIn {
                        LabeledContent("Name", value: name)
                        LabeledContent("Hub URL", value: original?.resolvedEndpoint ?? "Local")
                        TextField("Username (optional)", text: binding(.user))
                        Text("Changing the username switches your inbox and listeners on this Hub.")
                            .foregroundStyle(NativeSurfaceTokens.secondary)
                    } else {
                        TextField("Name (optional)", text: binding(.name))
                        TextField("Hub URL", text: binding(.url),
                                  prompt: Text(verbatim: "https://hub.example.com").foregroundColor(NativeSurfaceTokens.secondary))
                    }
                    if let proposal {
                        LabeledContent(proposal.revised ? "Updated name" : "Suggested name") {
                            Text(verbatim: singleLineDisplayText(proposal.name.wrappedValue))
                                .foregroundStyle(NativeSurfaceTokens.secondary).textSelection(.enabled)
                        }
                        if proposal.revised {
                            Text("The Hub name changed during discovery. Review the updated name before saving.")
                                .foregroundStyle(NativeSurfaceTokens.secondary)
                        }
                    } else if let previewTarget {
                        if store.hubNamePreviewUnavailable(for: previewTarget) {
                            Text("Could not suggest a name. Enter a name or check again.").foregroundStyle(NativeSurfaceTokens.secondary)
                            Button("Check Again") { store.previewHubName(for: previewTarget) }
                        } else {
                            ProgressView("Checking the suggested Hub name…").controlSize(.small)
                        }
                    }
                    if !builtIn {
                        Picker("Access", selection: binding(.auth)) {
                            Text("Automatic").tag(HubFormAuthMode.auto.rawValue)
                            Text("No Authentication").tag(HubFormAuthMode.none.rawValue)
                            Text("Shared Access Token").tag(HubFormAuthMode.token.rawValue)
                            Text("OpenID Connect").tag(HubFormAuthMode.oidc.rawValue)
                        }
                        PromptGuardPicker(selection: Binding(get: { HubTrust(projected: binding(.trust).wrappedValue) },
                                                              set: { binding(.trust).wrappedValue = $0.rawValue }))
                            .disabled(!validEndpoint)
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
                if saveRequested {
                    if store.hubSavePending { ProgressView("Saving Hub…").controlSize(.small) }
                    else if let error = store.error { Text(error).textSelection(.enabled) }
                    else { Text(savedProfile ? "Hub profile saved." : "Check Connected Hubs for the saved profile.") }
                } else if !isCurrent {
                    Text("This profile changed. Close and reopen it before saving.")
                }
            }.formStyle(.grouped)
            Divider()
            HStack {
                Spacer()
                Button(saveRequested ? "Done" : "Cancel", action: close).keyboardShortcut(.cancelAction)
                    .disabled(saveRequested && store.hubSavePending)
                if !saveRequested {
                    Button(proposal?.revised == true ? "Confirm and Save Hub" : "Save Hub") { save(reviewedName: proposal?.name) }
                        .keyboardShortcut(proposal?.revised == true ? nil : .defaultAction)
                        .disabled(!valid || (name.isEmpty && proposal == nil) || store.hubSavePending || app.draftEditFenceActive || !isCurrent)
                } else if store.error != nil {
                    Button("Edit and Retry") { submitted = nil }
                        .disabled(app.draftEditFenceActive || !isCurrent)
                }
            }.padding(12)
        }.frame(width: 480, height: 410)
            .background(Color(nsColor: .windowBackgroundColor))
            .onChange(of: app.confirmation?.id) { _ in if app.restartIsOffered { dismiss() } }
            .task(id: saveRequested ? nil : previewTarget) {
                guard !saveRequested, let previewTarget, store.hubNameProposal(for: previewTarget) == nil else { return }
                do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
                guard !Task.isCancelled else { return }
                store.previewHubName(for: previewTarget)
            }
            .onChange(of: proposal) { if $0?.revised == true { submitted = nil } }
            .onDisappear(perform: store.clearHubNamePreview)
    }

    private func initial(_ field: Field) -> String {
        switch field {
        case .name: profile?.name ?? ""
        case .url: profile?.url ?? ""
        case .auth: profile?.auth.rawValue ?? HubFormAuthMode.auto.rawValue
        case .trust: (profile?.matches(url: endpoint, endpoint: nil) == true ? profile?.trust : nil)?.rawValue ?? HubTrust.untrusted.rawValue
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
            if destinationChanged || (field == .name && !text.trimmedWhitespace.isEmpty) { store.clearHubNamePreview() }
            if destinationChanged { app.discard(.settingsHubField(key(.trust))) }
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
        guard builtIn || validEndpoint else { return false }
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

    private func save(reviewedName: OpaqueString?) {
        guard valid, isCurrent, !app.draftEditFenceActive else { return }
        let access = auth
        let submission = HubSubmission(name: name.isEmpty ? (reviewedName?.wrappedValue ?? "") : name,
                                       endpoint: endpoint, hasDrafts: hasDrafts)
        let choice = app.drafts[.settingsHubField(key(.trust))].map {
            SettingsStore.PromptGuardChoice(trust: HubTrust(projected: $0.text.wrappedValue), url: endpoint)
        }
        guard store.saveHub(original: original, name: name, url: endpoint, auth: access, reviewedName: reviewedName,
                      promptGuard: choice, user: builtIn || access == .token ? binding(.user).wrappedValue : nil,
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
    private var reviewed: SettingsStore.InviteReview? { didRequest ? store.invite : nil }
    @State private var joining = false
    @State private var clipboardEmpty = false

    var body: some View {
        VStack(spacing: 0) {
            Form {
                Section("Join Hub") {
                    Text("Copy an invite or Hub URL and review it here before connecting. Reviewing does not change your Hub profiles.")
                    Button("Review Clipboard Invite") {
                        let raw = NSPasteboard.general.string(forType: .string) ?? ""
                        didRequest = false
                        clipboardEmpty = raw.trimmedWhitespace.isEmpty
                        guard !clipboardEmpty else { return }
                        store.reviewInvite(raw)
                        didRequest = true
                    }.disabled(app.draftEditFenceActive || joining || hasHubDraft)
                    if clipboardEmpty { Text("The clipboard does not contain an invite.") }
                    if hasHubDraft { Text("Finish your Hub profile draft before reviewing another invite.") }
                    if let error = store.error, didRequest {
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
                if let review = reviewed {
                    Button(review.revisedName == nil ? "Join Hub" : "Confirm and Join Hub") {
                        joining = store.joinInvite(review)
                    }.keyboardShortcut(review.revisedName == nil ? .defaultAction : nil)
                        .disabled(!review.canJoin || joining || app.draftEditFenceActive)
                }
            }.padding(12)
        }.frame(width: 480, height: 410)
            .background(Color(nsColor: .windowBackgroundColor))
            .onChange(of: store.error) { if $0 != nil { joining = false } }
            .onChange(of: store.invite) { invite in
                guard joining, !store.hubSavePending else { return }
                if invite == nil && store.error == nil { dismiss() }
                else { joining = false }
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
            if let name = review.name {
                LabeledContent(review.revisedName == nil ? "Hub" : "Updated name", value: singleLineDisplayText(name.wrappedValue))
            }
            Toggle("Set as default Hub on this Mac", isOn: $store.joinDefault)
                .toggleStyle(OutlinedToggleStyle(mark: .checkbox))
                .disabled(review.config.review?.enabled != true || joining || app.draftEditFenceActive)
            if let endpoint = review.config.endpoint { LabeledContent("Endpoint", value: endpoint) }
            if let access = review.config.authenticationMode { LabeledContent("Access", value: access) }
            PromptGuardPicker(selection: $store.joinTrust)
                .disabled(!review.canJoin || joining || app.draftEditFenceActive)
            if let issuer = review.config.oidcIssuerURL { LabeledContent("Issuer", value: issuer) }
            if let client = review.config.oidcClientID { LabeledContent("Client ID", value: client) }
            if let account = review.config.user { LabeledContent("Account", value: account) }
            if review.usesInviteToken { Text("This invite contains a token for the reviewed endpoint. The token is not displayed.") }
            if review.config.review?.rejoin == true { Text("This invite reconnects an existing profile.") }
            Text("To join a different endpoint, copy and review its URL separately.").foregroundStyle(NativeSurfaceTokens.secondary)
        }
    }
}
