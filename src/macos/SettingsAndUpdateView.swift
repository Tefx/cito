import SwiftUI

@MainActor
struct SettingsAndUpdateView: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    let openUpdates: () -> Void
    @State private var lastTab = SettingsStore.Tab.apps

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 14) {
                preference(.apps, title: "Apps", icon: "square.grid.2x2", shortcut: "1")
                preference(.channels, title: "Channels", icon: "tray", shortcut: "2", modifiers: [.command, .shift])
                preference(.hubs, title: "Hubs", icon: "network", shortcut: "3")
            }.padding(6).accessibilityElement(children: .contain).accessibilityLabel("Settings preferences")
            Divider()
            switch store.tab == .updates ? lastTab : store.tab {
            case .apps: SettingsAppsView(store: store, app: app)
            case .channels: SettingsChannelsView(store: store, app: app)
            case .hubs, .updates: SettingsHubsView(store: store, app: app)
            }
            if let error = store.error {
                Text(error).font(.callout).foregroundStyle(.primary).lineLimit(2).help(error).textSelection(.enabled)
                    .padding(.horizontal, 12).padding(.vertical, 5)
            }
            Divider()
            footer
        }
        .background(Color(nsColor: .windowBackgroundColor))
        .onChange(of: store.tab) { handleTab($0) }
        .onAppear { handleTab(store.tab) }
    }

    private func preference(_ tab: SettingsStore.Tab, title: String, icon: String, shortcut: KeyEquivalent,
                            modifiers: EventModifiers = .command) -> some View {
        let selected = (store.tab == .updates ? lastTab : store.tab) == tab
        return Button { store.open(tab: tab) } label: {
            VStack(spacing: 3) {
                Image(systemName: icon).font(.title3)
                Text(title).font(.caption)
            }.frame(minWidth: 66, minHeight: 38)
                .contentShape(Rectangle())
        }.buttonStyle(.borderless)
            .background { if selected { RoundedRectangle(cornerRadius: 6).fill(.quaternary) } }
            .overlay {
                if selected {
                    RoundedRectangle(cornerRadius: 6).strokeBorder(Color(nsColor: .secondaryLabelColor))
                        .allowsHitTesting(false)
                }
            }
            .accessibilityAddTraits(selected ? .isSelected : [])
            .keyboardShortcut(shortcut, modifiers: modifiers)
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
            .disabled(store.payload == nil || app.draftEditFenceActive).fixedSize()
    }

    private var version: some View {
        Text(app.update.map { "v\($0.current_version)" } ?? "").foregroundStyle(.secondary).monospacedDigit().fixedSize()
    }

    private var updatesButton: some View {
        Button("Check for Updates…", action: openUpdates).fixedSize()
            .help(app.update.map { "Installed version: \($0.current_version)" } ?? "Software Update")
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
    func settingsText(_ editor: Editor, original: String, change: @escaping (String) -> Void) -> Binding<String> {
        Binding(get: { self.drafts[editor]?.text.wrappedValue ?? original }, set: { change($0) })
    }
}
