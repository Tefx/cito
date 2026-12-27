import SwiftUI

extension View {
    func settingsSheetChrome() -> some View {
        let shape = RoundedRectangle(cornerRadius: CitoTokens.Radius.editorial, style: .continuous)
        return background(Color(nsColor: CitoPalette.canvas), in: shape)
            .overlay { shape.strokeBorder(Color(nsColor: CitoPalette.sheetBorder)).allowsHitTesting(false).accessibilityHidden(true) }
    }
}

struct SettingsSheetContent<Content: View>: View {
    @ViewBuilder let content: () -> Content

    var body: some View {
        ViewThatFits(in: .vertical) {
            fields.fixedSize(horizontal: false, vertical: true)
            ScrollView { fields }
        }.frame(maxHeight: 440)
    }

    private var fields: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.medium, content: content)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(CitoTokens.Spacing.medium)
    }
}

@MainActor
struct SettingsHubEditor: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    let original: Hub?
    @Environment(\.dismiss) private var dismiss
    @State private var tokenEndpoint: OpaqueString?
    @State private var submitted: HubSubmission?
    @State private var diagnosticOwner: SettingsStore.DiagnosticOwner?
    @State private var manualOIDC = false

    private var diagnostic: SettingsStore.Diagnostic? {
        diagnosticOwner.flatMap { store.sheetDiagnostic(for: $0, operation: .setupSaveHub) }
    }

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
            SettingsSheetContent {
                CitoSection(title: builtIn ? "Manage Hub — This Mac" : (original == nil ? "Add Hub by URL" : "Manage Hub")) {
                    Grid(alignment: .leading, horizontalSpacing: CitoTokens.Spacing.medium, verticalSpacing: CitoTokens.Spacing.small) {
                        if builtIn {
                            hubField("Name") { Text(verbatim: name) }
                            hubField("Location") { Text("Built-in Hub on this Mac") }
                            hubField("Username (optional)") { TextField("Username", text: binding(.user)) }
                            Text("Changing the username switches your inbox and listeners on this Hub.")
                                .foregroundStyle(NativeSurfaceTokens.secondary)
                        } else {
                            hubField("Name (optional)") { TextField("Name", text: binding(.name)) }
                            hubField("Hub URL") {
                                TextField("Hub URL", text: binding(.url), prompt: Text(verbatim: "https://hub.example.com"))
                            }
                            if let proposal {
                                hubField(proposal.revised ? "Updated name" : "Suggested name") {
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
                            hubField("Access") {
                                Picker("Access", selection: binding(.auth)) {
                                    Text("Automatic").tag(HubFormAuthMode.auto.rawValue)
                                    Text("No Auth").tag(HubFormAuthMode.none.rawValue)
                                    Text("Shared Access Token").tag(HubFormAuthMode.token.rawValue)
                                    Text("Team Sign-In").tag(HubFormAuthMode.oidc.rawValue)
                                }.pickerStyle(.menu)
                            }
                            hubField("Prompt Guard") {
                                PromptGuardPicker(selection: Binding(get: { store.promptGuard(original: original, url: endpoint) },
                                                                      set: { binding(.trust).wrappedValue = $0.rawValue }))
                                    .disabled(!validEndpoint)
                            }
                            switch auth {
                            case .token:
                                hubField("User") { TextField("User", text: binding(.user)) }
                                hubField("Access Token") {
                                    SecureField("Access Token", text: binding(.token), prompt: Text(canKeepToken ? "Leave blank to keep saved token" : "Enter a token for this URL"))
                                        .disabled(!validEndpoint)
                                }
                                if !token.isEmpty, tokenEndpoint != OpaqueString(wrappedValue: endpoint) {
                                    Text("Re-enter the access token for the current URL.").font(CitoTokens.secondary)
                                }
                                Text("If the Hub URL changes, enter its token again. Cito does not transfer tokens to a different URL.")
                                    .foregroundStyle(NativeSurfaceTokens.secondary)
                            case .oidc: oidcOptions
                            case .auto, .none: EmptyView()
                            }
                        }
                    }
                }.disabled(app.draftEditFenceActive || saveRequested)
                managementPolicy.disabled(app.draftEditFenceActive || saveRequested)
                if let diagnostic { SettingsDiagnosticBanner(diagnostic: diagnostic) }
                if saveRequested, store.hubSavePending {
                    ProgressView("Saving Hub…").controlSize(.small)
                } else if saveRequested, diagnostic == nil {
                    Text(savedProfile ? "Hub profile saved." : "Check Connected Hubs for the saved profile.")
                } else if !isCurrent && !saveRequested {
                    CitoBanner(tone: .warning, message: "This profile changed. Close and reopen it before saving.")
                }
            }
            Divider()
            HStack(spacing: CitoTokens.Spacing.small) {
                if !saveRequested {
                    Text("Save Hub saves only the profile fields.")
                        .font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
                }
                Spacer(minLength: 0)
                Button(saveRequested ? "Done" : "Cancel", action: close).keyboardShortcut(.cancelAction)
                    .disabled(saveRequested && store.hubSavePending)
                if !saveRequested {
                    Button(proposal?.revised == true ? "Confirm and Save Hub" : "Save Hub") { save(reviewedName: proposal?.name) }
                        .buttonStyle(CitoPrimaryActionStyle()).keyboardShortcut(proposal?.revised == true ? nil : .defaultAction)
                        .disabled(!valid || (name.isEmpty && proposal == nil) || store.hubSavePending || app.draftEditFenceActive || !isCurrent)
                } else if diagnostic?.kind == .error, !store.hubSavePending {
                    Button("Edit and Retry") { submitted = nil }
                        .buttonStyle(CitoPrimaryActionStyle()).disabled(app.draftEditFenceActive || !isCurrent)
                }
            }.padding(CitoTokens.Spacing.medium)
        }.frame(width: 480).fixedSize(horizontal: false, vertical: true)
            .settingsSheetChrome()
            .interactiveDismissDisabled(hasDrafts || store.hubSavePending)
            .onAppear { diagnosticOwner = store.openDiagnosticSheet(.hubEditor) }
            .onChange(of: app.confirmation?.id) { _ in if app.restartIsOffered { dismiss() } }
            .task(id: saveRequested ? nil : previewTarget) {
                guard !saveRequested, let previewTarget, store.hubNameProposal(for: previewTarget) == nil else { return }
                do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
                guard !Task.isCancelled else { return }
                store.previewHubName(for: previewTarget)
            }
            .onChange(of: proposal) { if $0?.revised == true { submitted = nil } }
            .onDisappear {
                store.clearHubNamePreview()
                if let diagnosticOwner { store.dismissDiagnosticSheet(diagnosticOwner) }
            }
    }

    private func hubField<Value: View>(_ label: String, @ViewBuilder value: () -> Value) -> some View {
        GridRow(alignment: .firstTextBaseline) {
            Text(verbatim: label).fixedSize()
            value().labelsHidden()
        }
    }

    @ViewBuilder private var managementPolicy: some View {
        if let original, let live = app.hub(original.name), ControlFence(live) == ControlFence(original),
           builtIn || HubFormProfile.sameDestination(original.formProfile.url, endpoint) {
            if live.management_policy != nil || live.active_grant_count != nil {
                CitoCard {
                    HStack(spacing: CitoTokens.Spacing.tiny) {
                        if live.management_policy != nil {
                            SettingsManagementPolicyControl(app: app, hub: live)
                        } else {
                            Text("Agent Management").font(CitoTokens.body.weight(.medium))
                            Spacer(minLength: 0)
                        }
                        AgentManagementHelp()
                    }
                    if live.management_policy != nil {
                        Text("Applies immediately; Cancel doesn’t undo policy changes.")
                            .font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
                    }
                    if live.active_grant_count.map({ $0 > 0 }) == true {
                        Button("Revoke All…", role: .destructive) {
                            guard !hasDrafts, store.canReviewGrants(live) else { return }
                            // The Settings window presents the reviewed-grants confirmation as its next sheet.
                            dismiss()
                            store.reviewGrants(live)
                        }.disabled(hasDrafts || !store.canReviewGrants(live))
                            .help(hasDrafts ? "Save or cancel the Hub profile draft before reviewing grants."
                                  : "Close Manage Hub and review active manager grants before revoking them.")
                    }
                }
            }
        } else if let policy = original?.management_policy {
            HStack(spacing: CitoTokens.Spacing.tiny) {
                LabeledContent("Agent Management", value: policy.rawValue.capitalized)
                AgentManagementHelp()
            }
        }
    }

    private var oidcOptions: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            Text("Cito discovers sign-in settings from the Hub. Use an override only if your administrator provides one.")
                .font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
            CitoDisclosureRow(isExpanded: $manualOIDC) {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
                    LabeledContent("Issuer URL") {
                        TextField("Issuer URL", text: binding(.issuer), prompt: Text(verbatim: "https://id.example.com")).labelsHidden()
                    }
                    LabeledContent("Client ID") { TextField("Client ID", text: binding(.clientID)).labelsHidden() }
                    LabeledContent("Redirect Port") {
                        TextField("Redirect Port", text: binding(.port), prompt: Text("Optional")).labelsHidden().monospacedDigit()
                    }
                }.padding(.top, CitoTokens.Spacing.small)
            } label: { Text("Manual OIDC Override") }
        }
    }

    private func initial(_ field: Field) -> String {
        switch field {
        case .name: profile?.name ?? ""
        case .url: profile?.url ?? ""
        case .auth: profile?.auth.rawValue ?? HubFormAuthMode.auto.rawValue
        case .trust: store.promptGuard(original: original, url: endpoint).rawValue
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
        guard store.saveHub(original: original, name: name, url: endpoint, auth: access, reviewedName: reviewedName,
                      user: builtIn || access == .token ? binding(.user).wrappedValue : nil,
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
    @State private var didRequest: Bool
    private var reviewed: SettingsStore.InviteReview? { didRequest ? store.invite : nil }
    @State private var joining = false
    @State private var clipboardEmpty = false
    @State private var diagnosticOwner: SettingsStore.DiagnosticOwner?

    init(store: SettingsStore, app: AppStore, reviewRequested: Bool = false) {
        self.store = store
        self.app = app
        _didRequest = State(initialValue: reviewRequested)
    }

    private var diagnostic: SettingsStore.Diagnostic? {
        diagnosticOwner.flatMap { store.sheetDiagnostic(for: $0) }
    }

    var body: some View {
        VStack(spacing: 0) {
            SettingsSheetContent {
                CitoSection(title: "Join from Invite") {
                    Text("Copy an invite or Hub URL and review it here before connecting. Reviewing does not change your Hub profiles.")
                    Button("Review Clipboard Invite") {
                        let raw = NSPasteboard.general.string(forType: .string) ?? ""
                        didRequest = false
                        clipboardEmpty = raw.trimmedWhitespace.isEmpty
                        guard !clipboardEmpty else { return }
                        store.reviewInvite(raw)
                        didRequest = true
                    }.disabled(app.draftEditFenceActive || joining || app.hasHubProfileDraft)
                    if clipboardEmpty { CitoBanner(tone: .warning, message: "The clipboard does not contain an invite.") }
                    if app.hasHubProfileDraft { Text("Finish your Hub profile draft before reviewing another invite.") }
                    if let diagnostic, didRequest { SettingsDiagnosticBanner(diagnostic: diagnostic) }
                }
                if let review = reviewed { reviewSection(review) }
                if joining { ProgressView("Joining Hub…").controlSize(.small) }
                else if reviewed == nil && didRequest && diagnostic == nil { ProgressView("Reviewing invite…").controlSize(.small) }
            }
            Divider()
            HStack {
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction).disabled(joining)
                if let review = reviewed {
                    Button(review.revisedName == nil ? "Join Hub" : "Confirm and Join Hub") {
                        joining = store.joinInvite(review)
                    }.buttonStyle(CitoPrimaryActionStyle()).keyboardShortcut(review.revisedName == nil ? .defaultAction : nil)
                        .disabled(!review.canJoin || joining || app.draftEditFenceActive)
                }
            }.padding(CitoTokens.Spacing.medium)
        }.frame(width: 480).fixedSize(horizontal: false, vertical: true)
            .settingsSheetChrome()
            .interactiveDismissDisabled(joining)
            .onAppear { diagnosticOwner = store.openDiagnosticSheet(.hubInvite) }
            .onDisappear { if let diagnosticOwner { store.dismissDiagnosticSheet(diagnosticOwner) } }
            .onChange(of: store.hubSavePending) { pending in
                guard joining, !pending else { return }
                if store.invite == nil && diagnostic == nil { dismiss() }
                else { joining = false }
            }
            .onChange(of: app.confirmation?.id) { _ in if app.restartIsOffered { dismiss() } }
    }

    private func reviewSection(_ review: SettingsStore.InviteReview) -> some View {
        CitoSection(title: "Invite Review") {
            if let name = review.name {
                reviewFact(review.revisedName == nil ? "Hub" : "Updated name", singleLineDisplayText(name.wrappedValue))
            }
            Toggle("Set as default Hub on this Mac", isOn: $store.joinDefault)
                .toggleStyle(.checkbox)
                .disabled(review.config.review?.enabled != true || joining || app.draftEditFenceActive)
            if let endpoint = review.config.endpoint { reviewFact("Endpoint", endpoint) }
            if let access = review.config.authenticationMode { reviewFact("Access", access) }
            PromptGuardPicker(selection: $store.joinTrust)
                .disabled(!review.canJoin || joining || app.draftEditFenceActive)
            if let issuer = review.config.oidcIssuerURL { reviewFact("Issuer", issuer) }
            if let client = review.config.oidcClientID { reviewFact("Client ID", client) }
            if let account = review.config.user { reviewFact("Account", account) }
            if review.usesInviteToken { Text("This invite contains a token for the reviewed endpoint. The token is not displayed.") }
            if review.config.review?.rejoin == true { Text("This invite reconnects an existing profile.") }
            Text("To join a different endpoint, copy and review its URL separately.").foregroundStyle(NativeSurfaceTokens.secondary)
        }
    }

    private func reviewFact(_ label: String, _ value: String) -> some View {
        LabeledContent(label) { Text(verbatim: value).foregroundStyle(NativeSurfaceTokens.secondary) }
    }
}
