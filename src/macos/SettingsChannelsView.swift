import SwiftUI

@MainActor
struct SettingsChannelsView: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    let openHubSettings: (Hub, Bool) -> Void

    private var selectedHub: Hub? { app.hubs.first { $0.name == store.selectedChannelHub } }

    var body: some View {
        let enabledHubs = app.hubs.filter(\.enabled)
        CitoSettingsPage {
            if enabledHubs.count > 1 {
                Picker("Hub", selection: Binding(get: {
                    enabledHubs.first { $0.name == store.selectedChannelHub }?.name
                }, set: { if let name = $0 { store.selectChannelHub(name) } })) {
                    if selectedHub?.enabled != true { Text("Choose a Hub").tag(String?.none) }
                    ForEach(enabledHubs, id: \.name) { Text(verbatim: $0.name).tag(Optional($0.name)) }
                }.pickerStyle(.menu).controlSize(.small)
            }
            SettingsTabDiagnostic(store: store, tab: .channels)
            CitoSection(title: "Inbox & This Mac", trailing: {
                CitoHelpButton(title: "Inbox & This Mac",
                               explanation: "The Shared Inbox belongs to the selected Hub. This Mac can receive its messages alongside your personal destinations.",
                               consequence: "Detaching this Mac stops delivery here without pausing the Shared Inbox or changing other destinations.")
            }) {
                CitoCard {
                    sharedInbox
                    Divider().padding(.horizontal, CitoTokens.Spacing.small)
                    thisMacAttachment
                }
            }
            inventoryStatus
            channelSection("Personal Destinations", scope: .personal)
            channelSection("Hub Services", scope: .service)
        }
    }

    private var sharedInbox: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            if let hub = selectedHub, let auth = store.hubAuthState(for: hub.name) {
                SettingsSummaryRow(title: "Shared Inbox") { } actions: {
                    HStack(spacing: CitoTokens.Spacing.small) {
                        HubReadinessPill(hub: hub)
                        Button(auth.statusTitle) {}.disabled(true)
                        Button("Cancel") { store.cancelHubAuth(auth.hub) }.buttonStyle(CitoGhostActionStyle())
                            .disabled(auth.cancelling)
                    }.controlSize(.small)
                }
            } else if let inbox = store.sharedInbox {
                SettingsSummaryRow(title: "Shared Inbox") { } actions: {
                    HStack(spacing: CitoTokens.Spacing.small) {
                        CitoStatusPill(tone: inbox.paused == true ? .warning : inbox.paused == nil ? .muted : .success,
                                       text: inbox.paused.map { $0 ? "Paused" : "Active" } ?? "Unavailable")
                        let visibility = inbox.scope.flatMap(SessionVisibility.init(rawValue:))
                        if inbox.canSetScope, selectedHub?.auth_mode == "oidc", let current = visibility {
                            Picker(SessionVisibility.label, selection: Binding(get: { current }, set: { store.updateInbox(inbox, scope: $0.rawValue) })) {
                                ForEach(SessionVisibility.allCases, id: \.self) { Text($0.title).tag($0) }
                            }.pickerStyle(.menu).disabled(app.draftEditFenceActive)
                        } else {
                            Text("\(SessionVisibility.label): \(visibility?.title ?? "Unavailable")")
                                .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                        }
                        if let paused = inbox.paused {
                            Button(paused ? "Resume" : "Pause") { store.updateInbox(inbox, paused: !paused) }
                                .disabled(app.draftEditFenceActive)
                        }
                    }.controlSize(.small)
                }
                Text(verbatim: inbox.deliverySummary).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                    .fixedSize(horizontal: false, vertical: true)
                if let read = inbox.acknowledgeOnDelivery {
                    Toggle("Auto-mark read on external delivery", isOn: Binding(get: { read }, set: {
                        store.updateInbox(inbox, ackOnDelivery: $0)
                    })).toggleStyle(CitoToggleStyle(shape: .checkbox)).font(CitoTokens.body).disabled(app.draftEditFenceActive)
                    Text("Delivery to this Mac does not mark messages read.")
                        .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                }
            } else if let hub = selectedHub, hub.readiness != .connected {
                SettingsSummaryRow(title: "Shared Inbox") { } actions: {
                    HStack(spacing: CitoTokens.Spacing.small) {
                        HubReadinessPill(hub: hub)
                        if let recovery = hub.readiness.recovery {
                            Button(recovery.title) {
                                if recovery.hubAction != nil { store.accessHub(hub, action: recovery) }
                                else { openHubSettings(hub, recovery == .editHub) }
                            }.disabled(app.draftEditFenceActive)
                        }
                    }
                }
                if hub.readiness.detail != hub.readiness.label {
                    Text(hub.readiness.detail).font(CitoTokens.secondary)
                }
            } else {
                CitoInlineRow(title: "Shared Inbox", subtitle: "Inbox controls are not available for this Hub yet.", trailing: {
                    CitoStatusPill(tone: .muted, text: "Unavailable")
                })
            }
        }
    }

    private var thisMacAttachment: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            if let review = store.thisMacAttachment, selectedHub?.readiness == .connected {
                let attachment = review.attachment
                let (status, tone): (String, CitoTone) = switch attachment.state {
                case .attached: ("Attached", .success)
                case .detached: ("Detached", .muted)
                case .unknown: ("Unavailable", .muted)
                }
                SettingsSummaryRow(title: "This Mac", subtitle: "Delivery to this Mac only") { } actions: {
                    HStack(spacing: CitoTokens.Spacing.small) {
                        CitoStatusPill(tone: tone, text: status)
                        if attachment.can_attach {
                            Button("Attach This Mac") { store.setThisMacAttachment(review, attach: true) }
                                .disabled(app.draftEditFenceActive)
                        } else if attachment.can_detach {
                            Button("Detach…") { store.setThisMacAttachment(review, attach: false) }
                                .disabled(app.draftEditFenceActive)
                        }
                    }.controlSize(.small)
                }
                if attachment.cleanup_pending == true {
                    CitoBanner(tone: .warning, message: "Previous attachment cleanup is pending.")
                }
            } else {
                CitoInlineRow(title: "This Mac", subtitle: "Connect to this Hub to manage whether this Mac receives Inbox messages.", trailing: {
                    CitoStatusPill(tone: .muted, text: "Unavailable")
                })
            }
        }
    }

    @ViewBuilder private var inventoryStatus: some View {
        switch store.subscription {
        case .waiting: ProgressView("Loading channel inventory…")
        case .failed(_, let message): inventoryRecovery(message)
        case .observing:
            if store.channelInventory?.status == .stale || store.channelInventory?.status == .error {
                inventoryRecovery(store.channelInventory?.failure?.message ?? "Channel inventory is out of date.")
            } else if store.channelInventory?.status != .current {
                inventoryRecovery(store.channelInventory?.failure?.message ?? "Channel inventory is unavailable.")
            } else if store.channelsAwaitingReadback {
                inventoryRecovery("Refresh to confirm the current Channel settings.")
            }
        case .closed: EmptyView()
        }
    }

    private func inventoryRecovery(_ message: String) -> some View {
        CitoBanner(tone: .warning, message: message, primary: store.selectedChannelHub.map { hub in
            .init(title: "Retry") { store.selectChannelHub(hub) }
        }).disabled(app.draftEditFenceActive)
    }

    private func channelSection(_ title: String, scope: SettingsStore.ChannelScope) -> some View {
        let rows = store.channels(scope)
        let visible = rows.filter { row in
            scope == .personal || row.can_configure_hub == true || store.hubServicePresentationState(row) != .unconfigured
        }
        let current = store.channelInventory?.status == .current
        let tests = scope == .personal ? store.testResultByChannel : [:]
        let pairs = current && scope == .personal ? store.pairCodeByChannel : [:]
        return CitoSection(title: title) {
            if current, rows.isEmpty {
                CitoEmptyState(icon: "tray", title: scope == .personal ? "No personal destinations" : "No Hub services",
                               description: "This Hub did not report any options here.")
            }
            if !visible.isEmpty || (current && visible.count < rows.count) {
                CitoCard {
                    ForEach(visible, id: \.id) { row in
                        let target = store.channelTarget(row)
                        SettingsChannelView(store: store, app: app, row: row, scope: scope,
                                            inventoryCurrent: current && !store.awaitingChannelReadback(row),
                                            testResult: target.flatMap { tests[$0] },
                                            pairCode: target.flatMap { pairs[$0] })
                            .id(ChannelViewID(hub: store.selectedChannelHub, authority: row.channel_authority?.logicalIdentity, channel: row.id))
                        if row.id != visible.last?.id { Divider().padding(.horizontal, CitoTokens.Spacing.small) }
                    }
                    if current, visible.count < rows.count {
                        Text("Additional services must be set up by a Hub administrator.").font(CitoTokens.secondary)
                    }
                }
            }
        }
    }
}

private struct ChannelViewID: Hashable {
    let hub: String?
    let authority: ChannelAuthority?
    let channel: String
}

@MainActor
private struct SettingsChannelView: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    let row: ChannelSetupItem
    let scope: SettingsStore.ChannelScope
    let inventoryCurrent: Bool
    let testResult: SettingsStore.ChannelTestResult?
    let pairCode: PairCodeFrame?
    @State private var editorOpen = false
    @State private var guideOpen = false
    @State private var savingHere = false

    private var pending: SettingsStore.ChannelAction? { store.pendingChannelAction(row, scope: scope) }
    private var dirty: Bool { draftKeys.contains { app.drafts[$0]?.dirty == true } }
    private var editing: Bool { editorOpen || dirty || pending == .save }
    private var saveReadBack: Bool { savingHere && inventoryCurrent && pending != .save }

    private var draftKeys: [AppStore.Editor] {
        guard let target else { return [] }
        return app.drafts.keys.filter { editor in
            guard case .settingsChannelField(let field) = editor else { return false }
            return field.hub == target.hub && field.channel == target.channel && field.scope == scope &&
                field.authority == row.channel_authority?.logicalIdentity
        }
    }

    private var personal: Bool { scope == .personal }
    private var editable: Bool { personal ? row.can_edit_personal == true : row.can_configure_hub == true }
    private var fields: [ChannelFieldItem] { row.fields.filter { $0.scope == scope.rawValue && $0.hidden != true } }
    private var modeField: SettingsStore.ChannelField? { personal ? nil : store.deliveryModeField(row) }
    private var unavailableModeDraft: Bool {
        modeField == nil && draftKeys.contains { editor in
            guard case .settingsChannelField(let field) = editor else { return false }
            return field.kind == .deliveryMode && app.drafts[editor]?.dirty == true
        }
    }
    private var target: SettingsStore.ChannelTarget? { store.channelTarget(row) }
    private var failure: String? { store.channelFailure(row, scope: scope) }
    private var personalState: PersonalChannelState {
        store.personalChannelState(row, editing: editing && editable)
    }
    private var serviceState: HubServicePresentationState { store.hubServicePresentationState(row, editing: editing && editable) }
    private var canAct: Bool { inventoryCurrent && store.channelActionsAvailable(row) }
    private var setupSteps: [String] { row.setup_guide ?? [] }
    private var setupURL: URL? { row.setupGuideURL }
    private var hasGuide: Bool { !setupSteps.isEmpty || setupURL != nil }
    private var identity: String? {
        (personal ? row.display_label : row.service_label).flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 }
    }

    private var subtitle: String? {
        var parts: [String?] = [identity]
        if inventoryCurrent, let mode = row.deliveryMode {
            if personal, personalState == .connected {
                parts.append(mode == .outboundOnly ? "Alerts only" : "Replies active")
            } else if !personal, case .summary = serviceState {
                parts.insert(mode == .outboundOnly ? "Alerts Only" : "Replies & Alerts", at: 0)
            }
        }
        let summary = parts.compactMap { $0 }.joined(separator: " · ")
        return summary.isEmpty ? nil : summary
    }

    var body: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            SettingsSummaryRow(title: row.display_name,
                               subtitle: subtitle, icon: { icon }) {
                if inventoryCurrent {
                    if personal { personalActions }
                    else { serviceControls }
                } else { CitoStatusPill(tone: .muted, text: "Last known") }
            }
            feedback
            if inventoryCurrent, personal, personalState == .pairing { pairingDrawer }
            if editing && editable { editor }
            else if dirty {
                CitoBanner(tone: .warning, message: "Editing is no longer available. You can discard this draft.")
                Button("Discard Draft", action: cancelEditor).disabled(!canDiscard)
            }
            if inventoryCurrent && (guideOpen || (!personal && editable && (serviceState == .unconfigured || serviceState == .editing))) {
                setupGuide
            }
        }.onChange(of: saveReadBack) { ready in
            guard ready else { return }
            savingHere = false
            // Keep a failed submission or any newer edits open for recovery.
            if failure == nil && !dirty { editorOpen = false }
        }
    }

    private var icon: some View {
        CitoEntityIcon(iconPath: row.icon_path, title: row.display_name, tint: row.tint, systemImage: row.sf_symbol, size: 20)
    }

    private var personalActions: some View {
        let state = personalState
        let (title, tone): (String, CitoTone) = switch state {
        case .unpaired, .reusableAvailable: ("Not Paired", .muted)
        case .pairing: ("Pairing", .accent)
        case .editing: ("Editing", .accent)
        case .connected: failure == nil ? ("Connected", .success) : ("Attention", .warning)
        case .paused: failure == nil ? (row.inbox_paused == true && row.enabled ? "Inbox Paused" : "Paused", .warning) : ("Attention", .warning)
        case .attention: ("Attention", .warning)
        }
        return HStack(spacing: CitoTokens.Spacing.small) {
            CitoStatusPill(tone: tone, text: title).fixedSize()
            if state != .editing && state != .pairing {
                if state == .reusableAvailable, let reuse = row.reusable_binding {
                    Button("Link \(reuse.display_label)") { act(.linkReusable) }
                        .buttonStyle(CitoPrimaryActionStyle()).help("Link the destination from \(reuse.source_hub)")
                } else if !row.configured, row.can_pair == true {
                    Button(row.pairing_action_label ?? "Pair…") { act(.pair) }.buttonStyle(CitoPrimaryActionStyle())
                } else if !row.configured, editable {
                    Button("Edit Manually…", action: openEditor).buttonStyle(CitoPrimaryActionStyle())
                } else if row.configured, state == .paused, editable, !row.enabled {
                    Button("Resume") { act(.enable(true)) }
                } else if row.can_test == true, row.configured {
                    Button("Send Test") { act(.test) }
                } else if state == .attention, editable {
                    Button("Edit…", action: openEditor).buttonStyle(CitoPrimaryActionStyle())
                }
                personalMenu
            }
        }.controlSize(.small).disabled(!canAct)
    }

    @ViewBuilder private var personalMenu: some View {
        let reuse = personalState == .reusableAvailable
        let editInMenu = editable && (row.configured || reuse || row.can_pair == true)
        let canPause = editable && row.configured && row.enabled
        let canPair = row.can_pair == true && (row.configured || reuse)
        let testInMenu = row.can_test == true && row.configured && personalState == .paused && editable && !row.enabled
        if editInMenu || canPause || canPair || testInMenu || hasGuide || row.can_unpair == true {
            CitoOverflowMenu(label: "Actions for \(row.display_name)") {
                if editInMenu { Button(row.configured ? "Edit…" : "Edit Manually…", action: openEditor) }
                if canPause { Button("Pause") { act(.enable(false)) } }
                if canPair { Button(row.configured ? "Re-pair…" : row.pairing_action_label ?? "Pair…") { act(.pair) } }
                if testInMenu { Button("Send Test") { act(.test) } }
                if hasGuide { Button("Setup Guide") { guideOpen.toggle() } }
                if row.can_unpair == true {
                    Divider()
                    Button("Unpair…", role: .destructive) { act(.remove) }
                }
            }.help("Actions for \(row.display_name)")
        }
    }

    private var serviceControls: some View {
        HStack(spacing: CitoTokens.Spacing.small) {
            switch serviceState {
            case .unconfigured:
                CitoStatusPill(tone: .muted, text: "Not Set Up")
                if editable { Button("Set Up Service…", action: openEditor).buttonStyle(.bordered) }
            case .summary(let changeTitle):
                let needsAttention = failure != nil || row.errorOrigin == .hub
                CitoStatusPill(tone: needsAttention ? .warning : .success, text: needsAttention ? "Attention" : "Ready")
                if editable { Button("Manage Service…", action: openEditor).help(changeTitle) }
            case .editing:
                CitoStatusPill(tone: .accent, text: "Editing")
            }
            if serviceState != .editing, row.can_clear_hub == true {
                CitoOverflowMenu(label: "Service actions for \(row.display_name)") {
                    Divider()
                    Button(row.service_clear_label ?? "Clear Service…", role: .destructive) { act(.remove) }
                }.help("Service actions for \(row.display_name)")
            }
        }.controlSize(.small).disabled(!canAct)
    }

    @ViewBuilder private var feedback: some View {
        if let failure { CitoBanner(tone: .danger, message: failure) }
        else if inventoryCurrent && ((personal && personalState == .attention) || (!personal && row.errorOrigin == .hub)) {
            let detail = row.detail.trimmedWhitespace
            let repeatsIdentity = identity.map { detail.localizedCaseInsensitiveContains($0) } == true
            let message = detail.isEmpty ? "Review the delivery settings for this channel."
                : repeatsIdentity ? identity.map { detail.replacingOccurrences(of: $0, with: "this account", options: .caseInsensitive) } ?? detail
                : detail
            if !personal || row.errorOrigin != .hub || store.hubServicePresentationState(row) == .unconfigured {
                CitoBanner(tone: .warning, message: message)
            }
        }
        if let test = testResult {
            let detail = test.detail.flatMap { $0.isEmpty ? nil : $0 }
            let warning = test.warning.flatMap { $0.isEmpty ? nil : $0 }
            switch test.outcome {
            case .sent:
                // Some daemon versions also append maintenance warnings to the detail.
                CitoBanner(tone: .success, message: warning == nil ? detail ?? "Test sent." : "Test sent.")
            case .rejected:
                CitoBanner(tone: .danger, message: detail ?? "The test was rejected.")
            case .unknown:
                CitoBanner(tone: .warning, message: "Test delivery is unknown. Refresh before trying again.")
            }
            if let warning, warning != store.channelInventory?.failure?.message {
                CitoBanner(tone: .warning, message: warning)
            }
        }
        if let pending {
            switch pending {
            case .pair where inventoryCurrent: EmptyView() // The pairing drawer owns this progress.
            case .pair: ProgressView("Starting pairing…").controlSize(.small)
            case .test: ProgressView("Sending test…").controlSize(.small)
            case .save: ProgressView(inventoryCurrent ? "Saving…" : "Waiting for current Channel settings…").controlSize(.small)
            case .cancelPair, .enable, .linkReusable: ProgressView("Updating destination…").controlSize(.small)
            case .remove:
                ProgressView(store.awaitingChannelReadback(row) ? "Service cleared. Waiting for current Channel settings…"
                             : personal ? "Unpairing…" : "Clearing service…").controlSize(.small)
            }
        } else if inventoryCurrent && store.channelBusy(row) {
            Text(personal ? "A Hub service action is in progress." : "A personal destination action is in progress.")
                .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
        }
    }

    @ViewBuilder private var pairingDrawer: some View {
        let pair = pairCode
        let code = pair?.code ?? row.pairing_code
        let expires = pair?.expires_at_ms ?? row.expires_at_ms
        TimelineView(.periodic(from: .now, by: 1)) { context in
            let seconds = expires.map { ceil(Double($0) / 1_000 - context.date.timeIntervalSince1970) }
            if let seconds, seconds <= 0 {
                CitoBanner(tone: .warning, message: "Pairing code expired. Start again to get a new code.")
            } else if code != nil || pair != nil {
                if let seconds {
                    Text("Expires in \(Duration.seconds(seconds).formatted(.time(pattern: .minuteSecond)))")
                        .font(CitoTokens.tabular())
                }
                if let url = safeHTTPSURL(pair?.pairing_url ?? row.pairing_url) {
                    Link(row.pairing_open_url_label ?? "Open pairing page", destination: url)
                }
                if row.pairing_manual_disclosure == true {
                    DisclosureGroup("Pair Manually") { pairingDetails(pair, code: code) }
                        .disclosureGroupStyle(LegibleDisclosureStyle())
                } else { pairingDetails(pair, code: code) }
            } else if pending == .pair {
                ProgressView("Starting pairing…").controlSize(.small)
            } else {
                Text("Waiting for the Hub to report a pairing code.").font(CitoTokens.secondary)
            }
            CitoActionBar {
                Button("Cancel Pairing") { act(.cancelPair) }
                if seconds.map({ $0 <= 0 }) == true, row.can_pair == true {
                    Button(row.pairing_action_label ?? "Pair Again…") { act(.pair) }.buttonStyle(CitoPrimaryActionStyle())
                }
            }.disabled(!canAct)
        }
    }

    @ViewBuilder private func pairingDetails(_ pair: PairCodeFrame?, code: String?) -> some View {
        if let target {
            if let code { CitoCopyableValue(value: code, key: copyKey(target, action: .field("pairingCode")), feedback: app.copyFeedback) }
            if let command = pair?.pairing_command ?? row.pairing_command {
                CitoCopyableValue(value: command, key: copyKey(target, action: .pairingCommand), feedback: app.copyFeedback)
            }
        }
        if let instruction = pairingInstruction(pair) {
            Text(instruction).font(CitoTokens.secondary)
        }
    }

    private func pairingInstruction(_ pair: PairCodeFrame?) -> String? {
        if let instruction = pair?.instruction { return instruction }
        if let instruction = row.pairing_instruction { return instruction }
        return row.pairing_help_text
    }

    private func copyKey(_ target: SettingsStore.ChannelTarget, action: CopyFeedbackKey.Action) -> CopyFeedbackKey {
        .init(endpoint: .channel(hub: target.hub, id: target.channel), action: action)
    }

    @ViewBuilder private var setupGuide: some View {
        if hasGuide {
            CitoDisclosureRow(isExpanded: $guideOpen) {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                    ForEach(Array(setupSteps.enumerated()), id: \.offset) { _, step in Text(verbatim: step) }
                    if let setupURL { Link("Open Setup Guide", destination: setupURL) }
                }.font(CitoTokens.secondary).padding(.top, CitoTokens.Spacing.tiny)
            } label: { Text("Setup Guide") }
        }
    }

    private var editor: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            Divider()
            Group {
                ForEach(fields, id: \.key) { field in
                    if let key = store.channelField(row, scope: scope, key: field.key) { fieldView(field, key: key) }
                }
                if !personal, row.supports_outbound_only == true { deliveryMode }
            }.disabled(!canAct)
            if unavailableModeDraft {
                CitoBanner(tone: .warning, message: "Delivery Mode can no longer be edited. Cancel to discard this draft.")
            }
            CitoActionBar {
                Button("Cancel", action: cancelEditor).disabled(!canDiscard)
                if personal, row.can_test == true {
                    Button("Send Test") { act(.test, useDraft: true) }.disabled(!canAct || !complete)
                }
                Button(personal ? "Save" : row.serviceSaveTitle) { act(.save, useDraft: true) }
                    .buttonStyle(CitoPrimaryActionStyle()).disabled(!canAct || !complete || unavailableModeDraft)
            }
        }
    }

    @ViewBuilder private var deliveryMode: some View {
        if let key = modeField, let committed = row.deliveryMode {
            let selection = app.settingsText(.settingsChannelField(key), original: committed.rawValue) {
                store.editChannel(key, text: $0, original: committed.rawValue)
            }
            Picker("Delivery Mode", selection: selection) {
                ForEach(ChannelSetupItem.DeliveryMode.allCases, id: \.self) { mode in
                    Text(modeTitle(mode)).tag(mode.rawValue)
                }
            }
            Text("Current: \(modeTitle(committed))").font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
        } else {
            let label = row.deliveryMode.map(modeTitle) ?? "Unavailable"
            CitoInlineRow(title: "Delivery Mode", trailing: { Text(row.inbound_mode_env == nil ? label : "\(label) (environment)") })
        }
    }

    private func modeTitle(_ mode: ChannelSetupItem.DeliveryMode) -> String {
        switch mode {
        case .primary: "Replies & Alerts (Primary)"
        case .outboundOnly: "Alerts Only (Shared Bot)"
        }
    }

    @ViewBuilder private func fieldView(_ field: ChannelFieldItem, key: SettingsStore.ChannelField) -> some View {
        let original = field.type == "secret" ? "" : field.value ?? ""
        let binding = app.settingsText(.settingsChannelField(key), original: original) { store.editChannel(key, text: $0, original: original) }
        let label = field.label ?? field.key
        let configuredHint = field.type == "secret" && field.configured
            ? (field.configured_placeholder.flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 } ?? "Leave blank to keep saved value")
            : nil
        let placeholder = field.placeholder.trimmedWhitespace
        let placeholderHint = field.type != "secret" && field.type != "boolean" && field.help_text == nil
            && !placeholder.isEmpty && placeholder != label
            ? placeholder
            : nil
        switch field.type {
        case "secret":
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                Text(label).font(CitoTokens.secondary).foregroundStyle(CitoTokens.primary)
                SecureField("", text: binding).labelsHidden().accessibilityLabel(label)
            }
        case "boolean":
            Toggle(label, isOn: Binding(get: { binding.wrappedValue.lowercased() == "true" }, set: { binding.wrappedValue = String($0) }))
                .toggleStyle(CitoToggleStyle(shape: .checkbox))
        default:
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                Text(label).font(CitoTokens.secondary).foregroundStyle(CitoTokens.primary)
                TextField("", text: binding).labelsHidden().accessibilityLabel(label)
            }
        }
        if let configuredHint {
            Text(configuredHint).font(CitoTokens.meta).foregroundStyle(CitoTokens.foreground(.muted))
        }
        if let help = field.help_text, help != configuredHint {
            Text(help).font(CitoTokens.meta).foregroundStyle(CitoTokens.foreground(.muted))
        } else if let placeholderHint {
            Text(placeholderHint).font(CitoTokens.meta).foregroundStyle(CitoTokens.foreground(.muted))
        }
    }

    private func draftKey(_ field: ChannelFieldItem) -> AppStore.Editor? {
        store.channelField(row, scope: scope, key: field.key).map(AppStore.Editor.settingsChannelField)
    }

    private func value(_ field: ChannelFieldItem) -> String {
        draftKey(field).flatMap { app.drafts[$0]?.text.wrappedValue } ?? (field.type == "secret" ? "" : field.value ?? "")
    }

    private var complete: Bool {
        fields.allSatisfy { !$0.required || $0.type == "boolean" || ($0.type == "secret" && $0.configured) || !value($0).trimmedWhitespace.isEmpty }
    }

    private func openEditor() { editorOpen = true }

    private var canDiscard: Bool { !app.draftEditFenceActive && pending != .save }

    private func cancelEditor() {
        guard canDiscard else { return }
        for key in draftKeys { app.discard(key) }
        editorOpen = false
        guideOpen = false
    }

    private func act(_ action: SettingsStore.ChannelAction, useDraft: Bool = false) {
        guard canAct, action != .save || !unavailableModeDraft else { return }
        var values: [String: String] = [:]
        if useDraft {
            for field in fields {
                let text = value(field)
                if field.type == "secret" && field.configured && text.trimmedWhitespace.isEmpty { continue }
                values[field.key] = field.type == "boolean" ? String(text.lowercased() == "true") : text
            }
        }
        store.actOnChannel(action, scope: scope, displayed: row, values: values)
        if action == .save { savingHere = pending == .save }
    }
}
