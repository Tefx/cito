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
        GeometryReader { geometry in
            let compact = geometry.size.width < CitoTokens.sidebarWidth + 320
            CitoSidebarPreferencesShell {
                let layout = compact ? AnyLayout(HStackLayout(spacing: CitoTokens.Spacing.tiny))
                    : AnyLayout(VStackLayout(spacing: CitoTokens.Spacing.tiny))
                layout {
                    preference(.apps, title: "Agent Apps", compact: compact, shortcut: "1")
                    preference(.channels, title: "Human Channels", compact: compact)
                    preference(.hubs, title: "Hubs & Network", compact: compact, shortcut: "3")
                }.accessibilityElement(children: .contain).accessibilityLabel("Settings preferences")
            } footer: {
                footer(compact: compact)
            } content: {
                switch store.tab == .updates ? lastTab : store.tab {
                case .apps: SettingsAppsView(store: store, app: app, disconnectRequest: $disconnectRequest)
                case .channels: SettingsChannelsView(store: store, app: app, openHubSettings: openHubSettings)
                case .hubs, .updates: SettingsHubsView(store: store, app: app, requestedEditor: $hubToEdit)
                }
            }
        }
        .onChange(of: store.tab) { handleTab($0) }
        .onAppear { handleTab(store.tab) }
    }

    private func preference(_ tab: SettingsStore.Tab, title: String, compact: Bool, shortcut: KeyEquivalent? = nil) -> some View {
        let selected = (store.tab == .updates ? lastTab : store.tab) == tab
        let healthy = store.tabIsHealthy(tab)
        let health = healthy ? "Healthy" : "Needs attention or not yet confirmed"
        let button = Button { store.open(tab: tab) } label: {
            HStack(spacing: CitoTokens.Spacing.small) {
                Text(title).font((compact ? CitoTokens.meta : CitoTokens.body).weight(selected ? .semibold : .regular))
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
                CitoHealthDot(tone: healthy ? .success : .warning, label: health)
            }.foregroundStyle(selected ? CitoTokens.foreground(.accent) : Color.primary)
                .padding(.horizontal, CitoTokens.Spacing.small)
                .frame(minHeight: 36)
                .contentShape(Rectangle())
        }.buttonStyle(.borderless)
            .background { if selected { RoundedRectangle(cornerRadius: 8).fill(CitoTokens.background(.accent)) } }
            .accessibilityLabel(title)
            .accessibilityValue(health)
            .accessibilityAddTraits(selected ? .isSelected : [])
        // ⌘2 is owned by the application menu, which routes it by key window.
        return Group {
            if let shortcut { button.keyboardShortcut(shortcut, modifiers: .command) }
            else { button.help("Human Channels (⌘2)") }
        }
    }

    private func footer(compact: Bool) -> some View {
        let layout = compact ? AnyLayout(HStackLayout(spacing: CitoTokens.Spacing.small))
            : AnyLayout(VStackLayout(alignment: .leading, spacing: CitoTokens.Spacing.small))
        return layout {
            loginToggle
            HStack(spacing: CitoTokens.Spacing.tiny) {
                version
                Spacer(minLength: 0)
                updatesButton
            }.frame(maxWidth: .infinity)
        }.controlSize(.small)
    }

    private var loginToggle: some View {
        Toggle("Start at Login", isOn: Binding(get: { store.payload?.launch_at_login ?? false }, set: { store.setLaunchAtLogin($0) }))
            .toggleStyle(CitoToggleStyle(shape: .checkbox))
            .disabled(store.payload == nil || app.draftEditFenceActive).fixedSize()
    }

    private var version: some View {
        let number = app.update?.current_version ?? (Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String)
        return Text(number.map { "v\($0)" } ?? "")
            .font(CitoTokens.tabular()).foregroundStyle(NativeSurfaceTokens.secondary).fixedSize()
    }

    private var updatesButton: some View {
        Button("Updates…", action: openUpdates).fixedSize()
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
    var selectableIdentity = false
    @ViewBuilder let icon: () -> Icon
    @ViewBuilder let actions: () -> Actions

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: CitoTokens.Spacing.small) {
                identity
                actions().fixedSize(horizontal: true, vertical: false)
            }
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
                identity
                actions().frame(maxWidth: .infinity, alignment: .trailing)
            }
        }
    }

    @ViewBuilder private var identity: some View {
        if selectableIdentity { row.textSelection(.enabled) }
        else { row }
    }

    private var row: some View { CitoInlineRow(title: title, subtitle: subtitle, leading: icon) }
}
