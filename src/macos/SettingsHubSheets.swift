import SwiftUI

extension View {
    func settingsSheetChrome() -> some View {
        background(CitoTokens.surfaceBackground)
    }
}

struct SettingsSheetContent<Content: View>: View {
    @ViewBuilder let content: () -> Content

    var body: some View {
        CitoFittedHeightLayout(maxHeight: 440) {
            CitoFittedHeightLayout.flexible(ScrollView {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.medium, content: content)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(CitoTokens.Spacing.medium)
            })
        }
    }
}

@MainActor
struct SettingsHubEditor: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    let original: Hub?
    var reviewRequested = false
    @Environment(\.dismiss) private var dismiss
    @FocusState private var inviteFocused: Bool
    @FocusState private var focusedField: Field?
    @State private var tokenEndpoint: OpaqueString?
    @State private var submitted: Submission?
    @State private var diagnosticOwner: SettingsStore.DiagnosticOwner?
    @State private var manualSetup = false
    @State private var manualSetDefault = false
    @State private var manualOIDC = false
    @State private var inviteInput = ""
    @State private var pendingReview: OpaqueString?
    @State private var clipboardEmpty = false

    private enum Submission {
        case profile(name: String, endpoint: String, hadDrafts: Bool)
        case invite
    }

    private enum Field: String, CaseIterable { case name, url, auth, trust, user, token, issuer, clientID, port, defaultSessionScope }
    private var adding: Bool { original == nil }
    private var saveRequested: Bool { submitted != nil }
    private var profile: HubFormProfile? { original?.formProfile }
    private var builtIn: Bool { original?.is_builtin == true }
    private var endpoint: String { binding(.url).wrappedValue.trimmedWhitespace }
    private var auth: HubFormAuthMode { HubFormAuthMode(rawValue: binding(.auth).wrappedValue) ?? .auto }
    private var name: String { binding(.name).wrappedValue.trimmedWhitespace }
    private var token: String { binding(.token).wrappedValue }
    private var redirectPort: String { binding(.port).wrappedValue.trimmedWhitespace }
    private var canEdit: Bool { !app.draftEditFenceActive && !store.hubSavePending && !saveRequested }
    private var canReview: Bool { adding && !manualSetup && canEdit && !app.hasHubProfileDraft }
    private var diagnostic: SettingsStore.Diagnostic? { diagnosticOwner.flatMap { store.sheetDiagnostic(for: $0) } }
    private var saveDiagnostic: SettingsStore.Diagnostic? {
        diagnosticOwner.flatMap { store.sheetDiagnostic(for: $0, operation: .setupSaveHub) }
    }
    private var target: SettingsStore.HubNameTarget { .init(endpoint, original: original, auth: auth) }
    private var sameSpelling: Bool { profile?.url.utf8.elementsEqual(endpoint.utf8) == true }
    private var previewTarget: SettingsStore.HubNameTarget? {
        guard (!adding || manualSetup), !builtIn, validEndpoint else { return nil }
        return name.isEmpty || auth == .auto || (!adding && !sameSpelling) ? target : nil
    }
    private var reviewedAccess: HubFormAuthMode { store.manualAccess(for: target) }
    private var sameEndpoint: Bool { sameSpelling || store.hubNameProposal(for: target)?.sameEndpoint == true }

    init(store: SettingsStore, app: AppStore, original: Hub?, reviewRequested: Bool = false) {
        self.store = store
        self.app = app
        self.original = original
        self.reviewRequested = reviewRequested
        _manualSetup = State(initialValue: original == nil && app.hasHubProfileDraft && !app.hasHubProfileDraft(excluding: ""))
    }

    var body: some View {
        let proposal = name.isEmpty ? previewTarget.flatMap(store.hubNameProposal(for:)) : nil
        VStack(spacing: 0) {
            HStack(spacing: CitoTokens.Spacing.small) {
                Text(original.map { $0.is_builtin == true ? "Manage Hub — This Mac" : "Manage \(singleLineDisplayText($0.name))" } ?? "Add Hub")
                    .font(CitoTokens.title).accessibilityAddTraits(.isHeader)
                    .lineLimit(1).help(original?.name ?? "Add Hub")
                Spacer(minLength: 0)
                if let original, let live = app.hub(original.name), ControlFence(live) == ControlFence(original) {
                    HubReadinessPill(hub: live).fixedSize()
                }
            }.padding([.top, .horizontal], CitoTokens.Spacing.medium)
            SettingsSheetContent {
                if adding {
                    if !manualSetup {
                        inviteField
                        if let review = store.invite { reviewSection(review) }
                    }
                    CitoDisclosureRow(isExpanded: Binding(get: { manualSetup }, set: { selectManualSetup($0) })) {
                        profileFields(proposal).padding(.top, CitoTokens.Spacing.small)
                    } label: { Text("Manual setup…") }
                    .disabled(!canEdit)
                    if !manualSetup && hasDrafts {
                        CitoBanner(tone: .muted, message: "Finish or clear the manual setup draft before reviewing an invite.",
                                   secondary: .init(title: "Clear Manual Draft") {
                            discardFields()
                            queueReview(inviteInput)
                        }).disabled(!canEdit)
                    }
                } else { profileFields(proposal).disabled(!canEdit || !isCurrent) }
                if let diagnostic, diagnostic.operation != .exportHubInvite { SettingsDiagnosticBanner(diagnostic: diagnostic) }
                if let saveDiagnostic, diagnostic?.operation == .exportHubInvite { SettingsDiagnosticBanner(diagnostic: saveDiagnostic) }
                if saveRequested, store.hubSavePending {
                    ProgressView(adding ? "Adding Hub…" : "Saving Hub…").controlSize(.small)
                } else if saveRequested, saveDiagnostic == nil {
                    Text(savedProfile ? "Hub profile saved." : "Check Connected Hubs to confirm the current profile.")
                } else if !isCurrent && !saveRequested {
                    CitoBanner(tone: .warning, message: "This profile changed. Close and reopen it before saving.")
                }
            }
            CitoTokens.Hairline()
            footer(proposal)
        }.frame(width: 480).fixedSize(horizontal: false, vertical: true)
            .settingsSheetChrome()
            .interactiveDismissDisabled(hasDrafts || store.hubSavePending)
            .onAppear {
                diagnosticOwner = store.openDiagnosticSheet(adding ? .hubInvite : .hubEditor)
                if adding && !reviewRequested {
                    store.clearInviteReview()
                    if !manualSetup { inviteFocused = true }
                }
            }
            .task(id: pendingReview) {
                guard let queued = pendingReview else { return }
                do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
                guard !Task.isCancelled, pendingReview == queued else { return }
                reviewNow()
            }
            .task(id: saveRequested ? nil : previewTarget) {
                guard !saveRequested, let previewTarget, store.hubNameProposal(for: previewTarget) == nil else { return }
                do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
                guard !Task.isCancelled else { return }
                store.previewHubName(for: previewTarget)
            }
            .onChange(of: proposal) { if $0?.revised == true { submitted = nil } }
            .onChange(of: store.hubSavePending) { pending in
                guard !pending, adding, let submitted else { return }
                if diagnostic == nil, store.invite == nil { dismiss() }
                else if case .invite = submitted { self.submitted = nil }
            }
            .onChange(of: app.confirmation?.id) { _ in if app.restartIsOffered { dismiss() } }
            .onDisappear {
                guard let diagnosticOwner, store.diagnosticOwner == diagnosticOwner else { return }
                store.clearHubNamePreview()
                store.dismissDiagnosticSheet(diagnosticOwner)
            }
    }

    private var inviteField: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            Text("Invite or Hub URL").font(CitoTokens.body.weight(.semibold))
            HStack(spacing: CitoTokens.Spacing.small) {
                SecureField("Invite or Hub URL", text: Binding(get: { inviteInput }, set: { queueReview($0) }),
                            prompt: CitoTokens.fieldPrompt("https://hub.example.com"))
                    .textFieldStyle(.plain).focused($inviteFocused)
                    .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
                    .citoSearchFieldChrome(focused: inviteFocused)
                    .help("Invites can contain access tokens, so this field hides what you enter.")
                    .onSubmit(reviewNow).disabled(!canReview)
                Button("Paste") {
                    guard canReview else { return }
                    let raw = NSPasteboard.general.string(forType: .string) ?? ""
                    clipboardEmpty = raw.trimmedWhitespace.isEmpty
                    if !clipboardEmpty { queueReview(raw); reviewNow() }
                }.disabled(!canReview)
            }
            Text("Enter a cito setup command, JSON invite, or Hub URL.")
                .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                .fixedSize(horizontal: false, vertical: true)
            if clipboardEmpty { CitoBanner(tone: .warning, message: "The clipboard does not contain an invite or Hub URL.") }
            if pendingReview != nil || store.inviteReviewPending {
                ProgressView("Reviewing Hub…").controlSize(.small)
            } else if !manualSetup, store.invite == nil, diagnostic?.kind == .error, !inviteInput.trimmedWhitespace.isEmpty {
                Button("Review Again", action: reviewNow).disabled(!canReview)
            }
        }
    }

    private func queueReview(_ raw: String) {
        guard canReview else { return }
        clipboardEmpty = false
        if !inviteInput.utf8.elementsEqual(raw.utf8) { store.clearInviteReview() }
        inviteInput = raw
        if let diagnosticOwner { store.reportDiagnostic(nil, operation: .setupSaveHub, owner: diagnosticOwner) }
        pendingReview = raw.trimmedWhitespace.isEmpty ? nil : .init(wrappedValue: raw)
    }

    private func reviewNow() {
        pendingReview = nil
        guard canReview, !inviteInput.trimmedWhitespace.isEmpty else { return }
        if store.invite == nil, let diagnosticOwner {
            store.reportDiagnostic(nil, operation: .setupSaveHub, owner: diagnosticOwner)
        }
        store.reviewInvite(inviteInput)
    }

    private func selectManualSetup(_ expanded: Bool) {
        guard canEdit else { return }
        manualSetup = expanded
        pendingReview = nil
        clipboardEmpty = false
        store.clearInviteReview()
        store.clearHubNamePreview()
        if let diagnosticOwner { store.reportDiagnostic(nil, operation: .setupSaveHub, owner: diagnosticOwner) }
        if !expanded { queueReview(inviteInput) }
    }

    private func reviewSection(_ review: SettingsStore.InviteReview) -> some View {
        let config = review.config
        return VStack(alignment: .leading, spacing: CitoTokens.Spacing.medium) {
            CitoCard {
                let isURL = SettingsStore.validInviteURL(inviteInput.trimmedWhitespace)
                Label(isURL ? "Hub URL reviewed" : "Invite detected", systemImage: "checkmark")
                    .font(CitoTokens.secondary.weight(.semibold)).foregroundStyle(CitoTokens.foreground(.success))
                Grid(alignment: .leading, horizontalSpacing: CitoTokens.Spacing.medium, verticalSpacing: CitoTokens.Spacing.tiny) {
                    if let name = review.name { reviewFact(review.revisedName == nil ? "Hub" : "Updated name", name.wrappedValue) }
                    if let endpoint = config.endpoint { reviewFact("Endpoint", endpoint, monospaced: true) }
                    if let mode = config.authenticationMode {
                        let access = HubFormAuthMode(rawValue: mode).map(accessTitle) ?? mode
                        reviewFact("Access", access)
                    }
                    if let issuer = config.oidcIssuerURL { reviewFact("Issuer", issuer) }
                    if let account = config.user { reviewFact("Account", account) }
                }.frame(maxWidth: .infinity, alignment: .leading)
                if review.usesInviteToken { Text("This invite includes an access token. It stays bound to the reviewed endpoint.").font(CitoTokens.secondary) }
                if review.isRejoin { Text("This will reconnect an existing Hub profile.").font(CitoTokens.secondary) }
                if review.revisedName != nil { Text("The Hub name changed during discovery. Confirm the updated name before adding it.").font(CitoTokens.secondary) }
            }
            if review.showsTokenField {
                LabeledContent("Access Token") {
                    editableField(.token, SecureField("Access Token", text: Binding(get: { review.token }, set: {
                        store.editInviteToken($0, for: review)
                    }), prompt: Text(review.canKeepToken ? "Leave blank to keep saved token" : "Enter a token for this URL")))
                    .labelsHidden()
                }
                .disabled(!canReview)
                .task(id: OpaqueString(wrappedValue: review.token)) {
                    guard !review.token.trimmedWhitespace.isEmpty else { return }
                    do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
                    store.reviewInviteToken(review)
                }
            }
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                MessageSafetyPicker(selection: $store.joinTrust)
                Text(Self.messageSafetyDescription(for: store.joinTrust))
                    .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
            }.disabled(!review.canJoin || !canReview)
            if let enabled = store.joinAutoListen {
                autoListenControl(enabled, set: store.setJoinAutoListen).disabled(!review.canJoin || !canReview)
            } else {
                accessUnavailable(retry: store.retryInviteReview).disabled(!canReview)
            }
            defaultHubCheckbox($store.joinDefault)
                .disabled(config.review?.enabled != true || !review.canJoin || !canReview)
        }
    }

    static func messageSafetyDescription(for trust: HubTrust) -> String {
        switch trust {
        case .untrusted: "Warns agents about messages from unverified senders."
        case .trusted: "Omits warnings on incoming messages from unverified senders."
        }
    }

    private func reviewFact(_ label: String, _ value: String, monospaced: Bool = false) -> some View {
        GridRow(alignment: .firstTextBaseline) {
            Text(verbatim: label).foregroundStyle(CitoTokens.foreground(.muted)).fixedSize()
            Text(verbatim: singleLineDisplayText(value)).font(monospaced ? CitoTokens.opaqueValue : CitoTokens.body)
                .lineLimit(1).truncationMode(.middle).help(value)
        }.accessibilityElement(children: .combine)
    }

    private func footer(_ proposal: SettingsStore.HubNameProposal?) -> some View {
        let usingReview = adding && !manualSetup
        let confirmName = usingReview ? store.invite?.revisedName != nil : proposal?.revised == true
        let ready = usingReview ? canReview && pendingReview == nil && store.canSubmitInvite :
            canEdit && isCurrent && valid && (builtIn || !name.isEmpty || proposal != nil)
        return VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            if let owner = diagnosticOwner, let export = store.sheetDiagnostic(for: owner, operation: .exportHubInvite) {
                SettingsDiagnosticBanner(diagnostic: export)
            }
            HStack(spacing: CitoTokens.Spacing.small) {
                if let original, store.canCopyHubInvite(original) {
                    inviteCopyControl(original)
                }
                Spacer(minLength: 0)
                saveActions(proposal, usingReview: usingReview, confirmName: confirmName, ready: ready)
            }
        }.padding(CitoTokens.Spacing.medium)
    }

    @ViewBuilder private func saveActions(_ proposal: SettingsStore.HubNameProposal?, usingReview: Bool,
                                         confirmName: Bool, ready: Bool) -> some View {
        Button(saveRequested && !adding ? "Done" : "Cancel", action: close).keyboardShortcut(.cancelAction)
            .disabled(store.hubSavePending)
        if !saveRequested {
            Button(adding ? (confirmName ? "Confirm and Add Hub" : "Add Hub") : (confirmName ? "Confirm and Save Hub" : "Save Hub")) {
                guard ready else { return }
                if usingReview {
                    if let review = store.invite, store.joinInvite(review) { submitted = .invite }
                } else { save(reviewedName: proposal?.name) }
            }.buttonStyle(CitoPrimaryActionStyle()).keyboardShortcut(confirmName ? nil : .defaultAction)
                .disabled(!ready)
        } else if saveDiagnostic?.kind == .error, !store.hubSavePending {
            Button("Edit and Retry") { submitted = nil }
                .buttonStyle(CitoPrimaryActionStyle()).disabled(app.draftEditFenceActive || !isCurrent)
        }
    }

    private func inviteCopyControl(_ hub: Hub) -> some View {
        Group {
            if store.canCopyHubInviteWithToken(hub) {
                Menu { HubInviteCopyActions(store: store, hub: hub) } label: { Label("Copy Invite…", systemImage: "link") }
            } else {
                Button { store.copyHubInvite(hub) } label: { Label("Copy Invite…", systemImage: "link") }
            }
        }.controlSize(.small).disabled(store.inviteExportPending || app.draftEditFenceActive || store.hubSavePending)
    }

    private func autoListenControl(_ enabled: Bool, set: @escaping (Bool) -> Void) -> some View {
        Toggle("Auto-listen on this Mac", isOn: Binding(get: { enabled }, set: { set($0) })).toggleStyle(CitoToggleStyle(shape: .checkbox))
    }

    private func accessUnavailable(retry: @escaping () -> Void) -> some View {
        HStack {
            Text("Could not determine Hub access.").foregroundStyle(CitoTokens.foreground(.muted))
            Button("Check Again", action: retry)
        }
    }

    private func defaultHubCheckbox(_ choice: Binding<Bool>) -> some View {
        Toggle("Set as default Hub on this Mac", isOn: choice).toggleStyle(CitoToggleStyle(shape: .checkbox))
    }

    private func profileFields(_ proposal: SettingsStore.HubNameProposal?) -> some View {
        Grid(alignment: .leading, horizontalSpacing: CitoTokens.Spacing.medium, verticalSpacing: CitoTokens.Spacing.small) {
            if builtIn {
                hubField("Name") { Text(verbatim: name) }
                hubField("Location") { Text("Built-in Hub on this Mac") }
                hubField("Username (optional)") { editableField(.user, TextField("Username", text: binding(.user))) }
                Text("Changing the username switches your inbox and listeners on this Hub.")
                    .foregroundStyle(CitoTokens.foreground(.muted))
            } else {
                hubField("Name (optional)") { editableField(.name, TextField("Name", text: binding(.name))) }
                hubField("Hub URL") {
                    editableField(.url, TextField("Hub URL", text: binding(.url), prompt: CitoTokens.fieldPrompt("https://hub.example.com")))
                }
                if let proposal {
                    hubField(proposal.revised ? "Updated name" : "Suggested name") {
                        Text(verbatim: singleLineDisplayText(proposal.name.wrappedValue))
                            .foregroundStyle(CitoTokens.foreground(.muted)).textSelection(.enabled)
                    }
                    if proposal.revised {
                        Text("The Hub name changed during discovery. Review the updated name before saving.")
                            .foregroundStyle(CitoTokens.foreground(.muted))
                    }
                } else if name.isEmpty, auth != .auto, let previewTarget {
                    if store.hubNamePreviewUnavailable(for: previewTarget) {
                        Text("Could not suggest a name. Enter a name or check again.").foregroundStyle(CitoTokens.foreground(.muted))
                        Button("Check Again") { store.previewHubName(for: previewTarget) }
                    } else {
                        ProgressView("Checking the suggested Hub name…").controlSize(.small)
                    }
                }
                hubField("Access") {
                    Picker("Access", selection: binding(.auth)) {
                        ForEach([HubFormAuthMode.auto, .none, .token, .oidc], id: \.rawValue) { mode in
                            Text(accessTitle(mode)).tag(mode.rawValue)
                        }
                    }.pickerStyle(.menu)
                }
                hubField("Incoming Message Safety") {
                    MessageSafetyPicker(selection: Binding(get: { store.promptGuard(original: original, url: endpoint) },
                                                           set: { binding(.trust).wrappedValue = $0.rawValue }))
                        .disabled(!validEndpoint)
                }
                if auth == .auto {
                    if reviewedAccess != .auto {
                        hubField("Detected access") { Text(accessTitle(reviewedAccess)) }
                    } else if let previewTarget {
                        if store.hubNamePreviewUnavailable(for: previewTarget) || store.hubNameProposal(for: previewTarget) != nil {
                            accessUnavailable { store.previewHubName(for: previewTarget) }
                        } else {
                            ProgressView("Checking Hub access…").controlSize(.small)
                        }
                    }
                }
                switch reviewedAccess {
                case .token:
                    if auth == .token { hubField("User") { editableField(.user, TextField("User", text: binding(.user))) } }
                    hubField("Access Token") {
                        editableField(.token, SecureField("Access Token", text: binding(.token),
                                                          prompt: Text(canKeepToken ? "Leave blank to keep saved token" : "Enter a token for this URL")))
                            .disabled(!validEndpoint)
                    }
                    if !token.isEmpty, tokenEndpoint != OpaqueString(wrappedValue: endpoint) {
                        Text("Re-enter the access token for the current URL.").font(CitoTokens.secondary)
                    }
                    Text("Cito does not transfer saved tokens to a different Hub. Enter a new token when changing destinations.")
                        .foregroundStyle(CitoTokens.foreground(.muted))
                case .oidc where auth == .oidc:
                    if let original { teamVisibility(original) }
                    oidcOptions
                case .auto, .none, .oidc: EmptyView()
                }
                if adding {
                    if let enabled = store.manualAutoListen(for: target) {
                        autoListenControl(enabled) { [target] in store.setManualAutoListen($0, for: target) }
                    }
                    defaultHubCheckbox($manualSetDefault)
                }
            }
        }
    }

    private func teamVisibility(_ hub: Hub) -> some View {
        let live = store.managedInbox(for: hub)
        let scope = store.sharedInbox(for: hub.name)?.scope.flatMap(SessionVisibility.init(rawValue:))
        let draft = binding(.defaultSessionScope)
        let inboxHint = if live != nil { "Applies immediately" }
        else if !isCurrent || hub.readiness != .connected || hub.human_can_set_scope != true {
            "Reconnect this Hub to change Inbox visibility."
        } else { "Save or undo access changes to edit Inbox visibility." }
        return CitoCard(fillsRow: true) {
            Text("Team Visibility").font(CitoTokens.body.weight(.semibold)).accessibilityAddTraits(.isHeader)
            CitoInlineRow(title: "Human Inbox", subtitle: inboxHint, trailing: {
                CitoSegmentedPicker(label: "Human Inbox", options: SessionVisibility.allCases.map(Optional.some),
                                    selection: Binding(get: { scope }, set: { if let scope = $0 { store.updateManagedInbox(for: hub, scope: scope) } }),
                                    title: { $0?.title ?? "" }).disabled(live == nil)
            })
            CitoInlineRow(title: "New Agent Sessions", subtitle: "Saves with Save Hub", trailing: {
                CitoSegmentedPicker(label: "New Agent Sessions", options: SessionVisibility.allCases,
                                    selection: Binding(get: { SessionVisibility(rawValue: draft.wrappedValue) ?? .onlyMe },
                                                       set: { draft.wrappedValue = $0.rawValue }), title: \.title)
            })
            CitoTokens.Hairline()
            Text("Controls whether teammates on this Hub can find or start new chats with your Inbox or newly listening local sessions. Peers you message can still reply in-thread for up to 7 days.")
                .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func accessTitle(_ mode: HubFormAuthMode) -> String {
        switch mode {
        case .auto: "Automatic"
        case .none: "No Authentication"
        case .token: "Shared Access Token"
        case .oidc: "Team Sign-In"
        }
    }

    private func hubField<Value: View>(_ label: String, @ViewBuilder value: () -> Value) -> some View {
        GridRow(alignment: .firstTextBaseline) {
            Text(verbatim: label).fixedSize()
            value().labelsHidden()
        }
    }

    private func editableField<Input: View>(_ field: Field, _ input: Input) -> some View {
        input.textFieldStyle(.plain).focused($focusedField, equals: field)
            .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
            .citoSearchFieldChrome(focused: focusedField == field)
    }

    private var oidcOptions: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            Text("Cito discovers sign-in settings from the Hub. Use an override only if your administrator provides one.")
                .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
            CitoDisclosureRow(isExpanded: $manualOIDC) {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
                    LabeledContent("Issuer URL") {
                        editableField(.issuer, TextField("Issuer URL", text: binding(.issuer), prompt: CitoTokens.fieldPrompt("https://id.example.com")))
                            .labelsHidden()
                    }
                    LabeledContent("Client ID") { editableField(.clientID, TextField("Client ID", text: binding(.clientID))).labelsHidden() }
                    LabeledContent("Redirect Port") {
                        editableField(.port, TextField("Redirect Port", text: binding(.port), prompt: Text("Optional")))
                            .labelsHidden().monospacedDigit()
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
        case .issuer: sameEndpoint ? profile?.issuer ?? "" : ""
        case .clientID: sameEndpoint ? profile?.clientId ?? "" : ""
        case .port: sameEndpoint ? profile?.redirectPort ?? "" : ""
        case .defaultSessionScope: (original?.defaultSessionScope ?? .onlyMe).rawValue
        }
    }

    private func key(_ field: Field) -> SettingsStore.HubField { .init(name: original?.name ?? "", key: field.rawValue) }

    private func binding(_ field: Field) -> Binding<String> {
        let value = initial(field)
        return app.settingsText(.settingsHubField(key(field)), original: value) { text in
            guard canEdit else { return }
            let destinationChanged = field == .url && !endpoint.utf8.elementsEqual(text.trimmedWhitespace.utf8)
            if destinationChanged || field == .auth {
                tokenEndpoint = nil
                app.discard(.settingsHubField(key(.token)))
            }
            if destinationChanged {
                for override in [Field.issuer, .clientID, .port] { app.discard(.settingsHubField(key(override))) }
            }
            if field == .token { tokenEndpoint = .init(wrappedValue: endpoint) }
            store.editHub(key(field), text: text, original: value)
        }
    }

    private var validEndpoint: Bool { SettingsStore.validInviteURL(endpoint) }

    private var canKeepToken: Bool {
        original?.has_saved_token == true && sameEndpoint
    }

    private var valid: Bool {
        if builtIn { return true }
        guard validEndpoint, reviewedAccess != .auto else { return false }
        if adding && store.manualAutoListen(for: target) == nil { return false }
        if reviewedAccess == .token {
            if token.trimmedWhitespace.isEmpty { return canKeepToken }
            return tokenEndpoint == OpaqueString(wrappedValue: endpoint)
        }
        if auth == .oidc && !redirectPort.isEmpty { return Int(redirectPort).map { (0...65535).contains($0) } == true }
        return true
    }

    private var isCurrent: Bool {
        guard let original else { return !app.hasHubProfileDraft(excluding: "") }
        return store.hubs.contains { $0.name == original.name && ControlFence($0) == ControlFence(original) }
    }

    private var savedProfile: Bool {
        guard case .profile(let name, let endpoint, let hadDrafts) = submitted, hadDrafts, !hasDrafts else { return false }
        return store.hubs.contains { (name.isEmpty || $0.name == name) &&
            (builtIn || $0.formProfile.url.utf8.elementsEqual(endpoint.utf8)) }
    }

    private var hasDrafts: Bool {
        Field.allCases.contains { app.drafts[.settingsHubField(key($0))]?.dirty == true }
    }

    private func save(reviewedName: OpaqueString?) {
        guard valid, isCurrent, canEdit else { return }
        let access = auth
        let submission = Submission.profile(name: name.isEmpty ? (reviewedName?.wrappedValue ?? "") : name,
                                            endpoint: endpoint, hadDrafts: hasDrafts)
        guard store.saveHub(original: original, name: name, url: endpoint, auth: access, reviewedName: reviewedName,
                            user: builtIn || access == .token ? binding(.user).wrappedValue : nil,
                            token: token, tokenURL: tokenEndpoint?.wrappedValue,
                            issuer: access == .oidc ? binding(.issuer).wrappedValue : nil,
                            clientID: access == .oidc ? binding(.clientID).wrappedValue : nil,
                            redirectPort: access == .oidc ? Int(redirectPort) : nil,
                            defaultSessionScope: access == .oidc && !adding && !builtIn
                                ? SessionVisibility(rawValue: binding(.defaultSessionScope).wrappedValue) : nil,
                            setDefault: adding ? manualSetDefault : nil) else { return }
        submitted = submission
    }

    private func discardFields() {
        for field in Field.allCases { app.discard(.settingsHubField(key(field))) }
        tokenEndpoint = nil
        store.clearHubNamePreview()
        manualSetDefault = false
    }

    private func close() {
        if !app.draftEditFenceActive { discardFields() }
        dismiss()
    }
}

@MainActor
struct HubInviteCopyActions: View {
    @ObservedObject var store: SettingsStore
    let hub: Hub

    var body: some View {
        Button("Copy Invite…") { store.copyHubInvite(hub) }
        if store.canCopyHubInviteWithToken(hub) {
            Button("Copy with Access Token…") { store.copyHubInvite(hub, includeToken: true) }
                .help("Copy an invite containing the saved shared token after confirming.")
        }
    }
}
