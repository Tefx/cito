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
            if let inbox = store.sharedInbox {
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
                                .font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
                        }
                        if let paused = inbox.paused {
                            Button(paused ? "Resume" : "Pause") { store.updateInbox(inbox, paused: !paused) }
                                .disabled(app.draftEditFenceActive)
                        }
                    }.controlSize(.small)
                }
                Text(verbatim: inbox.deliverySummary).font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                if let read = inbox.acknowledgeOnDelivery {
                    Toggle("Auto-mark read on external delivery", isOn: Binding(get: { read }, set: {
                        store.updateInbox(inbox, ackOnDelivery: $0)
                    })).toggleStyle(CitoToggleStyle(shape: .slider)).font(CitoTokens.body).disabled(app.draftEditFenceActive)
                    Text("Delivery to this Mac does not mark messages read.")
                        .font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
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
        let pending = store.pendingActionByChannel
        let tests = current && scope == .personal ? store.testResultByChannel : [:]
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
                        SettingsChannelView(store: store, app: app, row: row, scope: scope, inventoryCurrent: current,
                                            pending: target.flatMap { pending[$0] }, testResult: target.flatMap { tests[$0] },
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
    let pending: SettingsStore.ChannelAction?
    let testResult: SettingsStore.ChannelTestResult?
    let pairCode: PairCodeFrame?
    @State private var editorOpen = false
    @State private var guideOpen = false
    @State private var saved = false
    @State private var savingHere = false
    @State private var inboundDraft: String?

    private enum SaveReadback { case waiting, keepEditing, saved }

    private var saveReadback: SaveReadback {
        guard inventoryCurrent, pending != .save else { return .waiting }
        // A failed save or an edit newer than the submission stays open.
        guard editable, failure == nil,
              !fields.contains(where: { field in draftKey(field).flatMap { app.drafts[$0]?.dirty } == true }),
              inboundDraft == nil || inboundDraft == committedMode else { return .keepEditing }
        return .saved
    }

    private var personal: Bool { scope == .personal }
    private var editable: Bool { personal ? row.can_edit_personal == true : row.can_configure_hub == true }
    private var fields: [ChannelFieldItem] { row.fields.filter { $0.scope == scope.rawValue && $0.hidden != true } }
    private var committedMode: String { row.inbound_mode_env ?? row.inbound_mode ?? "primary" }
    private var inbound: String { inboundDraft ?? committedMode }
    private var target: SettingsStore.ChannelTarget? { store.channelTarget(row) }
    private var failure: String? { store.channelFailure(row, scope: scope) }
    private var personalState: PersonalChannelState {
        store.personalChannelState(row, editing: editorOpen && editable)
    }
    private var serviceState: HubServicePresentationState { store.hubServicePresentationState(row, editing: editorOpen && editable) }
    private var canAct: Bool { store.channelActionsAvailable(row) }
    private var setupSteps: [String] { row.setup_guide ?? [] }
    private var setupURL: URL? { row.setupGuideURL }
    private var hasGuide: Bool { !setupSteps.isEmpty || setupURL != nil }
    private var identity: String? {
        (personal ? row.display_label : row.service_label).flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 }
    }

    private var subtitle: String? {
        var parts: [String?] = [identity]
        if personal, inventoryCurrent, personalState == .connected, row.supports_outbound_only == true {
            parts.append(committedMode == "outbound_only" ? "Alerts only" : "Replies active")
        } else if !personal, inventoryCurrent, row.supports_outbound_only == true, case .summary = serviceState {
            parts = [committedMode == "outbound_only" ? "Alerts-only mode" : "Primary mode", identity]
        }
        let summary = parts.compactMap { $0 }.joined(separator: " · ")
        return summary.isEmpty ? nil : summary
    }

    var body: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            SettingsSummaryRow(title: personal ? "\(row.display_name) · Personal" : row.display_name,
                               subtitle: subtitle, icon: { icon }) {
                if inventoryCurrent {
                    if personal { personalActions }
                    else { serviceControls }
                } else { CitoStatusPill(tone: .muted, text: "Last known") }
            }
            if inventoryCurrent {
                feedback
                if personal, personalState == .pairing { pairingDrawer }
            } else if savingHere {
                ProgressView("Waiting for current Channel settings…").controlSize(.small)
            }
            if editorOpen && editable { editor }
            if inventoryCurrent && (guideOpen || (!personal && editable && (serviceState == .unconfigured || serviceState == .editing))) {
                setupGuide
            }
        }.onChange(of: saveReadback) { readback in
            guard savingHere, readback != .waiting else { return }
            savingHere = false
            guard editorOpen, readback == .saved else { return }
            editorOpen = false
            inboundDraft = nil
            saved = true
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
                    Button("Link \(reuse.display_label)") { beginAction(); store.linkReusableBinding(row) }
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
                CitoStatusPill(tone: failure != nil || row.error_origin == "hub" ? .warning : .success,
                               text: failure != nil || row.error_origin == "hub" ? "Attention" : "Ready")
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
        else if (personal && personalState == .attention) || (!personal && row.error_origin == "hub") {
            let detail = row.detail.trimmedWhitespace
            let repeatsIdentity = identity.map { detail.localizedCaseInsensitiveContains($0) } == true
            let message = detail.isEmpty ? "Review the delivery settings for this channel."
                : repeatsIdentity ? identity.map { detail.replacingOccurrences(of: $0, with: "this account", options: .caseInsensitive) } ?? detail
                : detail
            if !personal || row.error_origin != "hub" || store.hubServicePresentationState(row) == .unconfigured {
                CitoBanner(tone: .warning, message: message)
            }
        }
        if let test = testResult {
            if let warning = test.warning, !warning.isEmpty, let detail = test.detail, detail.contains(warning) {
                CitoBanner(tone: .warning, message: detail)
            } else {
                if let detail = test.detail, !detail.isEmpty { CitoBanner(tone: .success, message: detail) }
                if let warning = test.warning, !warning.isEmpty { CitoBanner(tone: .warning, message: warning) }
            }
        }
        if saved { CitoBanner(tone: .success, message: personal ? "Destination saved." : "Hub service saved.") }
        if let pending {
            switch (scope, pending) {
            case (.personal, .pair): EmptyView() // The pairing drawer owns this progress.
            case (.personal, .test): ProgressView("Sending test…").controlSize(.small)
            case (_, .save) where savingHere: ProgressView("Saving…").controlSize(.small)
            case (.personal, .cancelPair), (.personal, .enable): ProgressView("Updating destination…").controlSize(.small)
            default: EmptyView()
            }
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
            ForEach(fields, id: \.key) { field in
                if let key = store.channelField(row, scope: scope, key: field.key) { fieldView(field, key: key) }
            }
            if !personal, row.supports_outbound_only == true {
                if row.inbound_mode_env != nil {
                    CitoInlineRow(title: "Delivery Mode", trailing: { Text("\(modeTitle(committedMode)) (environment)") })
                } else {
                    Picker("Delivery Mode", selection: Binding(get: { inbound }, set: { inboundDraft = $0 == committedMode ? nil : $0 })) {
                        Text(modeTitle("primary")).tag("primary")
                        Text(modeTitle("outbound_only")).tag("outbound_only")
                    }
                    Text("Current: \(modeTitle(committedMode))").font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
                }
            }
            CitoActionBar {
                Button("Cancel", action: cancelEditor)
                if personal, row.can_test == true { Button("Send Test") { act(.test, useDraft: true) }.disabled(!complete) }
                Button(personal ? "Save" : row.serviceSaveTitle) { act(.save, useDraft: true) }
                    .buttonStyle(CitoPrimaryActionStyle()).disabled(!complete)
            }.disabled(!canAct)
        }.disabled(!inventoryCurrent || app.draftEditFenceActive)
    }

    private func modeTitle(_ mode: String) -> String {
        mode == "outbound_only" ? "Alerts Only (Shared Bot)" : "Replies & Alerts (Primary)"
    }

    @ViewBuilder private func fieldView(_ field: ChannelFieldItem, key: SettingsStore.ChannelField) -> some View {
        let original = field.type == "secret" ? "" : field.value ?? ""
        let binding = app.settingsText(.settingsChannelField(key), original: original) { store.editChannel(key, text: $0, original: original) }
        let label = field.label ?? field.key
        switch field.type {
        case "secret": SecureField(label, text: binding, prompt: Text(field.configured ? field.configured_placeholder ?? "Leave blank to keep saved value" : field.placeholder))
        case "boolean":
            Toggle(label, isOn: Binding(get: { binding.wrappedValue.lowercased() == "true" }, set: { binding.wrappedValue = String($0) }))
                .toggleStyle(.checkbox)
        default: TextField(label, text: binding, prompt: Text(field.placeholder))
        }
        if let help = field.help_text { Text(help).font(CitoTokens.meta).foregroundStyle(NativeSurfaceTokens.secondary) }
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

    private func openEditor() {
        saved = false
        editorOpen = true
    }

    private func cancelEditor() {
        for key in fields.compactMap(draftKey) { app.discard(key) }
        editorOpen = false
        inboundDraft = nil
        guideOpen = false
    }

    private func beginAction() { saved = false }

    private func act(_ action: SettingsStore.ChannelAction, useDraft: Bool = false) {
        guard canAct, inventoryCurrent else { return }
        beginAction()
        var values: [String: String] = [:]
        if useDraft {
            for field in fields {
                let text = value(field)
                if field.type == "secret" && field.configured && text.trimmedWhitespace.isEmpty { continue }
                values[field.key] = field.type == "boolean" ? String(text.lowercased() == "true") : text
            }
        }
        store.actOnChannel(action, scope: scope, displayed: row, values: values,
                           inboundMode: useDraft && row.inbound_mode_env == nil ? inbound : nil)
        if action == .save { savingHere = target.flatMap { store.pendingActionByChannel[$0] } == .save }
    }
}
