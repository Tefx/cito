import SwiftUI

@MainActor
struct SettingsAndUpdateView: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    let openUpdates: () -> Void
    @State private var lastTab = SettingsStore.Tab.apps
    @State private var hubToEdit: Hub?
    @State private var disconnectRequest: String?

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: CitoTokens.Spacing.small) {
                preference(.apps, title: "Agent Apps", icon: "square.grid.2x2", shortcut: "1")
                preference(.channels, title: "Human Channels", icon: "tray")
                preference(.hubs, title: "Hubs & Network", icon: "network", shortcut: "3")
            }.padding(CitoTokens.Spacing.small).accessibilityElement(children: .contain).accessibilityLabel("Settings preferences")
            Divider()
            switch store.tab == .updates ? lastTab : store.tab {
            case .apps: SettingsAppsView(store: store, app: app, disconnectRequest: $disconnectRequest)
            case .channels: SettingsChannelsView(store: store, app: app, openHubSettings: openHubSettings)
            case .hubs, .updates: SettingsHubsView(store: store, app: app, requestedEditor: $hubToEdit)
            }
            Divider()
            footer
        }
        .background(Color(nsColor: .windowBackgroundColor))
        .onChange(of: store.tab) { handleTab($0) }
        .onAppear { handleTab(store.tab) }
    }

    private func preference(_ tab: SettingsStore.Tab, title: String, icon: String, shortcut: KeyEquivalent? = nil) -> some View {
        let selected = (store.tab == .updates ? lastTab : store.tab) == tab
        let button = Button { store.open(tab: tab) } label: {
            VStack(spacing: CitoTokens.Spacing.tiny) {
                Image(systemName: icon).font(CitoTokens.title)
                Text(title).font(CitoTokens.meta.weight(selected ? .semibold : .regular))
                    .multilineTextAlignment(.center)
            }.foregroundStyle(selected ? CitoTokens.foreground(.accent) : NativeSurfaceTokens.secondary)
                .padding(.horizontal, CitoTokens.Spacing.tiny)
                .frame(minHeight: 44)
                .contentShape(Rectangle())
        }.buttonStyle(.borderless)
            .background { if selected { RoundedRectangle(cornerRadius: 8).fill(CitoTokens.background(.accent)) } }
            .accessibilityAddTraits(selected ? .isSelected : [])
        // ⌘2 is owned by the application menu, which routes it by key window.
        return Group {
            if let shortcut { button.keyboardShortcut(shortcut, modifiers: .command) }
            else { button.help("Human Channels (⌘2)") }
        }
    }

    private var footer: some View {
        ViewThatFits(in: .horizontal) {
            HStack { loginToggle; Spacer(minLength: 8); version; updatesButton }
            HStack {
                loginToggle
                Spacer(minLength: 4)
                version
                Button(action: openUpdates) { Image(systemName: "arrow.down.circle") }
                    .accessibilityLabel("Check for Updates…").help("Check for Updates…")
            }
        }.controlSize(.small).padding(.horizontal, 12).frame(height: 40)
    }

    private var loginToggle: some View {
        Toggle("Start Cito at Login", isOn: Binding(get: { store.payload?.launch_at_login ?? false }, set: { store.setLaunchAtLogin($0) }))
            .toggleStyle(.checkbox)
            .disabled(store.payload == nil || app.draftEditFenceActive).fixedSize()
    }

    private var version: some View {
        Text(app.update.map { "v\($0.current_version)" } ?? "").foregroundStyle(NativeSurfaceTokens.secondary).monospacedDigit().fixedSize()
    }

    private var updatesButton: some View {
        Button("Check for Updates…", action: openUpdates).fixedSize()
            .help(app.update.map { "Installed version: \($0.current_version)" } ?? "Software Update")
    }

    private func openHubSettings(_ hub: Hub, edit: Bool) {
        guard !app.draftEditFenceActive else { return }
        if edit, app.hasHubProfileDraft(excluding: hub.name) {
            store.reportDiagnostic("Save or cancel the open Hub profile draft before editing another Hub.",
                                   operation: .hubAction, owner: store.diagnosticOwner)
            return
        }
        hubToEdit = edit ? hub : nil
        store.open(tab: .hubs)
    }

    private func handleTab(_ tab: SettingsStore.Tab) {
        if tab == .updates {
            store.open(tab: lastTab)
            openUpdates()
        } else { lastTab = tab }
    }
}

@MainActor
extension AppStore {
    var hasHubProfileDraft: Bool { hasHubProfileDraft(excluding: nil) }

    func hasHubProfileDraft(excluding profile: String?) -> Bool {
        drafts.contains { editor, draft in
            if case .settingsHubField(let field) = editor { return field.name != profile && draft.dirty }
            return false
        }
    }

    func settingsText(_ editor: Editor, original: String, change: @escaping (String) -> Void) -> Binding<String> {
        Binding(get: { self.drafts[editor]?.text.wrappedValue ?? original }, set: { change($0) })
    }
}

@MainActor
struct SettingsTabDiagnostic: View {
    @ObservedObject var store: SettingsStore
    let tab: SettingsStore.Tab

    var body: some View {
        if let diagnostic = store.tabDiagnostic(in: tab), diagnostic.operation != .setHostHub {
            SettingsDiagnosticBanner(diagnostic: diagnostic)
        }
    }
}

struct SettingsDiagnosticBanner: View {
    let diagnostic: SettingsStore.Diagnostic

    var body: some View {
        CitoBanner(tone: diagnostic.kind == .error ? .danger : .success, message: diagnostic.message)
    }
}

/// Keep the identity and its actions legible when Settings is narrowed.
struct SettingsSummaryRow<Icon: View, Actions: View>: View {
    let title: String
    var subtitle: String? = nil
    @ViewBuilder let icon: () -> Icon
    @ViewBuilder let actions: () -> Actions

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: CitoTokens.Spacing.small) {
                identity.fixedSize(horizontal: true, vertical: false)
                Spacer(minLength: 0)
                actions().fixedSize(horizontal: true, vertical: false)
            }
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
                identity
                actions().frame(maxWidth: .infinity, alignment: .trailing)
            }
        }
    }

    private var identity: some View {
        CitoInlineRow(title: title, subtitle: subtitle, leading: icon)
    }
}
