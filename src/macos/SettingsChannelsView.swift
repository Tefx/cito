import SwiftUI

@MainActor
struct SettingsChannelsView: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore

    var body: some View {
        Form {
            Section {
                Picker("Hub", selection: Binding(get: { store.selectedChannelHub }, set: { if let name = $0 { store.selectChannelHub(name) } })) {
                    if store.selectedChannelHub == nil { Text("No enabled Hub").tag(String?.none) }
                    ForEach(app.hubs.filter(\.enabled), id: \.name) { Text($0.name).tag(Optional($0.name)) }
                }
            }
            sharedInbox
            thisMacAttachment
            inventoryStatus
            channelSection("Personal Destinations", scope: .personal)
            channelSection("Hub Services", scope: .service)
        }.formStyle(.grouped)
    }

    private var sharedInbox: some View {
        Section("Shared Inbox") {
            if let inbox = store.sharedInbox {
                if let paused = inbox.paused {
                    LabeledContent("Delivery", value: paused ? "Paused" : "Active")
                    Button(paused ? "Resume Inbox" : "Pause Inbox") { store.updateInbox(inbox, paused: !paused) }
                        .disabled(app.draftEditFenceActive)
                }
                if let read = inbox.acknowledgeOnDelivery {
                    Toggle("Auto-Mark-Read", isOn: Binding(get: { read }, set: { store.updateInbox(inbox, ackOnDelivery: $0) }))
                        .toggleStyle(OutlinedToggleStyle(mark: .checkbox))
                        .help("Mark incoming signals read when a destination delivers them.")
                        .disabled(app.draftEditFenceActive)
                }
                if inbox.canSetScope, let current = SessionVisibility(rawValue: inbox.scope ?? "") {
                    Picker("Visibility", selection: Binding(get: { current }, set: { store.updateInbox(inbox, scope: $0.rawValue) })) {
                        ForEach(SessionVisibility.allCases, id: \.self) { Text($0.title).tag($0) }
                    }.disabled(app.draftEditFenceActive)
                }
            } else {
                Text("Connect to the Hub to manage its Shared Inbox.").foregroundStyle(NativeSurfaceTokens.secondary)
            }
        }
    }

    private var thisMacAttachment: some View {
        Section("This Mac Attachment") {
            if let review = store.thisMacAttachment {
                let attachment = review.attachment
                switch attachment.state {
                case .attached: LabeledContent("Inbox Delivery", value: "Attached")
                case .detached: LabeledContent("Inbox Delivery", value: "Detached")
                case .unknown: LabeledContent("Inbox Delivery", value: "Unavailable")
                }
                if attachment.cleanup_pending == true { Text("Previous attachment cleanup is pending.").foregroundStyle(NativeSurfaceTokens.secondary) }
                if attachment.can_attach || attachment.can_detach {
                    let attach = attachment.can_attach
                    Button(attach ? "Attach This Mac" : "Detach This Mac…", role: attach ? nil : .destructive) {
                        store.setThisMacAttachment(review, attach: attach)
                    }.disabled(app.draftEditFenceActive)
                }
            } else {
                Text("The Hub has not reported this Mac’s attachment.").foregroundStyle(NativeSurfaceTokens.secondary)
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
        Section {
            Text(message)
            if let hub = store.selectedChannelHub { Button("Retry") { store.selectChannelHub(hub) } }
        }
    }

    private func channelSection(_ title: String, scope: SettingsStore.ChannelScope) -> some View {
        Section(title) {
            let rows = store.channels(scope)
            if rows.isEmpty && store.channelInventory?.status == .current {
                Text(scope == .personal ? "No personal destinations are available." : "No Hub services are available.").foregroundStyle(NativeSurfaceTokens.secondary)
            }
            ForEach(rows, id: \.id) { row in
                SettingsChannelView(store: store, app: app, row: row, scope: scope)
                    .id(ChannelViewID(hub: store.selectedChannelHub, authority: row.channel_authority?.logicalIdentity, channel: row.id))
                    .disabled(store.channelInventory?.status != .current || app.draftEditFenceActive)
            }
            if scope == .personal {
                if let pair = store.pairCode, !rows.contains(where: { $0.pairing_code != nil }) {
                    SettingsPairingDetails(code: pair.code, instruction: pair.instruction, command: pair.pairing_command,
                                           url: pair.pairing_url, label: nil, manualDisclosure: false, expires: pair.expires_at_ms)
                }
                if let detail = store.channelTest?.detail { Text(detail).textSelection(.enabled) }
            }
        }
    }

}

private struct SettingsPairingDetails: View {
    let code: String?
    let instruction: String?
    let command: String?
    let url: String?
    let label: String?
    let manualDisclosure: Bool
    let expires: UInt64?

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1)) { context in
            if let expires, context.date >= Date(timeIntervalSince1970: Double(expires) / 1_000) {
                Text("Pairing code expired. Start pairing again to get a new code.")
            } else {
                VStack(alignment: .leading, spacing: 6) {
                    if let url = safeHTTPSURL(url) { Link(label ?? "Open pairing page", destination: url) }
                    if manualDisclosure { DisclosureGroup("Pair Manually") { manual }.disclosureGroupStyle(LegibleDisclosureStyle()) }
                    else { manual }
                }
            }
        }
    }

    @ViewBuilder private var manual: some View {
        if let code { Text(code).font(.body.monospaced()).textSelection(.enabled) }
        if let instruction { Text(instruction) }
        if let command { Text(command).font(.caption.monospaced()).textSelection(.enabled) }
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
    @State private var inboundDraft: String?

    private var personal: Bool { scope == .personal }
    private var editable: Bool { personal ? row.can_edit_personal == true : row.can_configure_hub == true }
    private var fields: [ChannelFieldItem] { row.fields.filter { $0.scope == scope.rawValue && $0.hidden != true } }
    private var inbound: String { inboundDraft ?? row.inbound_mode ?? "primary" }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(row.display_name, systemImage: row.sf_symbol).fontWeight(.semibold)
            if let failure = store.channelFailure(row, scope: scope) {
                Label { Text(verbatim: failure).textSelection(.enabled) } icon: {
                    Image(systemName: "exclamationmark.circle").accessibilityHidden(true)
                }.font(.callout)
            }
            if let label = personal ? row.display_label : row.service_label { Text(label).font(.callout) }
            if personal || row.error_origin == "hub" { Text(row.detail) }
            if personal, row.configured, editable {
                Toggle("Enabled", isOn: Binding(get: { row.enabled }, set: { act(.enable($0)) }))
                    .toggleStyle(OutlinedToggleStyle(mark: .checkbox))
            }
            if editable {
                ForEach(fields, id: \.key) { field in
                    if let key = store.channelField(row, scope: scope, key: field.key) {
                        fieldView(field, key: key)
                    }
                }
                if !personal, row.supports_outbound_only == true {
                    if let forced = row.inbound_mode_env {
                        LabeledContent("Delivery Mode", value: forced == "outbound_only" ? "Outbound Only (environment)" : "Primary (environment)")
                    } else {
                        Picker("Delivery Mode", selection: Binding(get: { inbound }, set: { inboundDraft = $0 })) {
                            Text("Primary").tag("primary")
                            Text("Outbound Only").tag("outbound_only")
                        }
                    }
                }
                if !fields.isEmpty || (!personal && row.supports_outbound_only == true && row.inbound_mode_env == nil) {
                    Button(personal ? "Save Destination" : row.serviceSaveTitle) { act(.save) }.disabled(!complete)
                }
            }
            if personal {
                if let help = row.pairing_help_text { Text(help) }
                if row.can_pair == true { Button(row.pairing_action_label ?? "Pair…") { act(.pair) } }
                if row.pairing_supported, row.pairing_code != nil {
                    SettingsPairingDetails(code: row.pairing_code, instruction: row.pairing_instruction, command: row.pairing_command,
                                           url: row.pairing_url, label: row.pairing_open_url_label,
                                           manualDisclosure: row.pairing_manual_disclosure == true, expires: row.expires_at_ms)
                    Button("Cancel Pairing") { act(.cancelPair) }
                }
                if row.can_test == true { Button("Send Test") { act(.test) }.disabled(!complete) }
                if row.can_unpair == true { Button("Unpair…", role: .destructive) { act(.remove) } }
            } else if row.can_clear_hub == true {
                Button(row.service_clear_label ?? "Clear Service…", role: .destructive) { act(.remove) }
            }
            if let steps = row.setup_guide, !steps.isEmpty {
                DisclosureGroup("Setup Guide") { ForEach(Array(steps.enumerated()), id: \.offset) { _, step in Text(step) } }
                    .disclosureGroupStyle(LegibleDisclosureStyle())
            }
            if let url = safeHTTPSURL(row.setupGuideUrl) { Link("Open Setup Guide", destination: url) }
        }
        .onChange(of: row.inbound_mode) { mode in if mode == inboundDraft { inboundDraft = nil } }
    }

    @ViewBuilder private func fieldView(_ field: ChannelFieldItem, key: SettingsStore.ChannelField) -> some View {
        let original = field.type == "secret" ? "" : field.value ?? ""
        let binding = app.settingsText(.settingsChannelField(key), original: original) { store.editChannel(key, text: $0, original: original) }
        switch field.type {
        case "secret": SecureField(field.label, text: binding, prompt: Text(field.configured ? field.configured_placeholder ?? "Leave blank to keep saved value" : field.placeholder))
        case "boolean":
            Toggle(field.label, isOn: Binding(get: { binding.wrappedValue.lowercased() == "true" }, set: { binding.wrappedValue = String($0) }))
                .toggleStyle(OutlinedToggleStyle(mark: .checkbox))
        default: TextField(field.label, text: binding, prompt: Text(field.placeholder))
        }
        if let help = field.help_text { Text(help).font(.caption).foregroundStyle(NativeSurfaceTokens.secondary) }
    }

    private func value(_ field: ChannelFieldItem) -> String {
        let key = store.channelField(row, scope: scope, key: field.key)
        return key.flatMap { app.drafts[.settingsChannelField($0)]?.text.wrappedValue }
            ?? (field.type == "secret" ? "" : field.value ?? "")
    }

    private var complete: Bool {
        fields.allSatisfy { !$0.required || $0.type == "boolean" || ($0.type == "secret" && $0.configured) || !value($0).trimmedWhitespace.isEmpty }
    }

    private func act(_ action: SettingsStore.ChannelAction) {
        var values: [String: String] = [:]
        for field in fields {
            let text = value(field)
            if field.type == "secret" && field.configured && text.trimmedWhitespace.isEmpty { continue }
            values[field.key] = field.type == "boolean" ? String(text.lowercased() == "true") : text
        }
        store.actOnChannel(action, scope: scope, displayed: row, values: values,
                           inboundMode: row.inbound_mode_env == nil ? inbound : nil)
    }
}
