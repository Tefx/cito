import SwiftUI

@MainActor
struct SettingsAppsView: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    @State private var recording = false
    @State private var recordingError: String?
    @State private var copiedURL: String?

    var body: some View {
        Form {
            Section("Quick Search Shortcut") {
                LabeledContent("Global Shortcut") {
                    Text(store.shortcut.binding?.title ?? "Off").foregroundStyle(NativeSurfaceTokens.secondary)
                }
                HStack {
                    Button(recording ? "Cancel Recording" : "Record Shortcut…") {
                        recording.toggle()
                        recordingError = nil
                    }
                    Button("Restore Default") { setShortcut(.default) }.disabled(store.shortcut == .default)
                    Button("Turn Off") { setShortcut(.disabled) }.disabled(store.shortcut == .disabled)
                }.disabled(store.shortcutChanging || app.draftEditFenceActive)
                if recording {
                    Text("Press the new shortcut, or press Escape to cancel.")
                    ShortcutRecorderView(isRecording: true, onRecord: record, onCancel: { recording = false })
                        .frame(height: 1)
                }
                if let error = recordingError ?? store.shortcutError { Text(error).foregroundStyle(NativeSurfaceTokens.secondary) }
            }
            if let guide = store.firstSignalStep { firstSignal(guide) }
            Section("Agent Apps") {
                if store.payload == nil { ProgressView("Loading agent apps…") }
                else if store.apps.isEmpty { Text("No agent apps were found on this Mac.") }
                ForEach(store.apps, id: \.id) { row in appRow(row) }
            }
            Section("Remote MCP") {
                if store.remoteMCP.isEmpty { Text("No connected Hub advertises a remote MCP URL.").foregroundStyle(NativeSurfaceTokens.secondary) }
                ForEach(store.remoteMCP, id: \.hub) { endpoint in
                    VStack(alignment: .leading, spacing: 5) {
                        Text(endpoint.hub).fontWeight(.medium)
                        Text(endpoint.url).font(.caption.monospaced()).textSelection(.enabled)
                        Button(copiedURL == endpoint.url ? "Copied" : "Copy MCP URL") {
                            if copyToPasteboard(endpoint.url) { copiedURL = endpoint.url }
                        }
                    }
                }
            }
        }.formStyle(.grouped)
            .onChange(of: app.draftEditFenceActive) { active in if active { recording = false } }
    }

    private func appRow(_ row: AppSetupItem) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack {
                Text(row.display_name).fontWeight(.semibold)
                Spacer(minLength: 4)
                Text(status(row))
            }
            if !row.detail.isEmpty { Text(row.detail).foregroundStyle(NativeSurfaceTokens.secondary) }
            else if row.needs_reload == true { Text("Reload the app to finish connecting.") }
            if row.needs_reload == true {
                if let command = app.menu.harnesses.first(where: { $0.id == row.id })?.reload_command {
                    Text(command).font(.caption.monospaced()).textSelection(.enabled)
                }
            }
            if let surfaces = row.surfaces, !surfaces.isEmpty { Text(surfaces).foregroundStyle(NativeSurfaceTokens.secondary) }
            HStack {
                Button(row.isConfigured ? "Check & Repair" : "Connect") {
                    if !row.isConfigured { store.startFirstSignalGuide(app: row.id) }
                    store.configureApp(row)
                }
                if row.isConfigured {
                    Button("Disconnect…", role: .destructive) {
                        app.enqueue(.init(surface: .settings, title: "Disconnect \(row.display_name)?",
                                          detail: "Remove Cito’s integration from this app.", acceptTitle: "Disconnect",
                                          defaultAction: .cancel, destructive: true,
                                          isCurrent: { store.apps.contains(row) && !app.draftEditFenceActive },
                                          complete: { if $0 { store.configureApp(row, remove: true) } }))
                    }
                    Button("First Signal Guide") { store.startFirstSignalGuide(app: row.id) }
                }
            }.disabled(app.draftEditFenceActive || row.status == "checking")
        }
    }

    private func firstSignal(_ step: SettingsStore.FirstSignalStep) -> some View {
        Section("First Signal Guide") {
            switch step {
            case .setup(let name): Text("Connect \(name) below to get started.")
            case .listen(let name, let hub):
                Text(hub.map { "Open a session in \(name), then choose Listen under Available on This Mac on \($0)." }
                     ?? "Enable the local Hub, then open a session in \(name) and choose Listen from Cito’s menu.")
            case .test(let hub):
                Text("A session is listening on \(hub). Open Quick Search and send it a message to test delivery.")
            }
        }
    }

    private func status(_ row: AppSetupItem) -> String {
        switch row.status {
        case "checking": "Checking…"
        case "error": "Inspection failed"
        case "repair_needed": "Repair needed"
        case _ where row.needs_reload == true: "Reload needed"
        default: row.isConfigured ? "Connected" : "Not connected"
        }
    }

    private func setShortcut(_ preference: GlobalHotKey.Preference) {
        recording = false
        recordingError = nil
        store.setShortcut(preference)
    }

    private func record(_ result: Result<GlobalHotKey.Binding, GlobalHotKey.Binding.Rejection>) {
        switch result {
        case .success(let binding): setShortcut(.custom(binding))
        case .failure(let reason): recordingError = reason.rawValue
        }
    }
}
