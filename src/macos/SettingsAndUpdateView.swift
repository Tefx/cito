import SwiftUI

@MainActor
struct SettingsAndUpdateView: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    let openUpdates: () -> Void
    var openHowCitoWorks: () -> Void = {}
    @State private var lastTab = SettingsStore.Tab.apps
    @Environment(\.settingsScrollStore) private var scrollStore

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
                let tab = store.tab == .updates ? lastTab : store.tab
                ZStack {
                    // Keep inline Channel drawers mounted across tab switches. Drafts live in AppStore.
                    // Only the active tab attaches its native scroll observer.
                    SettingsChannelsView(store: store, app: app, openHubSettings: openHubSettings)
                        .environment(\.settingsScrollStore, tab == .channels ? scrollStore : nil)
                        .opacity(tab == .channels ? 1 : 0)
                        .disabled(tab != .channels)
                        .allowsHitTesting(tab == .channels)
                        .accessibilityHidden(tab != .channels)
                    if tab == .apps {
                        SettingsAppsView(store: store, app: app)
                    } else if tab == .hubs {
                        SettingsHubsView(store: store, app: app)
                    }
                }
            }
        }
        .onChange(of: store.tab) { handleTab($0) }
        .onAppear { handleTab(store.tab) }
    }

    private func preference(_ tab: SettingsStore.Tab, title: String, compact: Bool, shortcut: KeyEquivalent? = nil) -> some View {
        let selected = (store.tab == .updates ? lastTab : store.tab) == tab
        let status = store.tabHealth(tab)
        let health = switch status {
        case .healthy: "Healthy"
        case .attention: "Needs attention"
        case .pending: "Checking…"
        case .neutral: "No active status"
        }
        let button = Button { store.open(tab: tab) } label: {
            HStack(spacing: CitoTokens.Spacing.small) {
                Text(title).font((compact ? CitoTokens.meta : CitoTokens.body).weight(selected ? .semibold : .regular))
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
                CitoHealthDot(tone: status.tone, label: health).accessibilityHidden(true)
            }.foregroundStyle(selected ? CitoTokens.foreground(.accent) : Color.primary)
                .padding(.horizontal, CitoTokens.Spacing.small)
                .frame(minHeight: 32)
                .contentShape(Rectangle())
        }.buttonStyle(.borderless)
            .background { if selected { RoundedRectangle(cornerRadius: CitoTokens.Radius.field).fill(CitoTokens.background(.accent)) } }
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
                Button(action: openHowCitoWorks) {
                    Image(systemName: "questionmark.circle").font(CitoTokens.body)
                        .foregroundStyle(CitoTokens.foreground(.muted))
                        .frame(width: 24, height: 24).contentShape(Rectangle())
                }.buttonStyle(.borderless).fixedSize().accessibilityLabel(HowCitoWorksView.menuTitle)
                    .help(HowCitoWorksView.menuTitle)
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
            .font(CitoTokens.tabular()).foregroundStyle(CitoTokens.foreground(.muted)).fixedSize()
    }

    private var updatesButton: some View {
        let recovery = store.updateRecovery
        return Button(action: openUpdates) {
            if recovery != nil { Label("Updates…", systemImage: "exclamationmark.circle") }
            else { Text("Updates…") }
        }.fixedSize()
            .accessibilityHint(recovery == nil ? "Open Software Update" : "Software Update needs attention")
            .help(recovery == nil ? (app.update.map { "Installed version: \($0.current_version)" } ?? "Software Update")
                                  : "Software Update needs attention")
    }

    private func openHubSettings(_ hub: Hub, edit: Bool) {
        guard !app.draftEditFenceActive else { return }
        if edit {
            guard let live = app.hub(hub.name), ControlFence(live) == ControlFence(hub) else { return }
            store.manageHub(live.name)
        } else { store.open(tab: .hubs) }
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
        if let diagnostic = store.tabDiagnostic(in: tab) {
            switch diagnostic.operation {
            case .setHostHub, .setupApply, .setupRemoveApp, .setupDisconnectAll:
                EmptyView() // The owning card or row presents its own outcome.
            default:
                SettingsDiagnosticBanner(diagnostic: diagnostic)
            }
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
struct SettingsSummaryRow<Icon: View, Actions: View, Detail: View>: View {
    let title: String
    var subtitle: String? = nil
    var selectableIdentity = false
    var metadata: String? = nil
    @ViewBuilder let detail: () -> Detail
    @ViewBuilder let icon: () -> Icon
    @ViewBuilder let actions: () -> Actions

    init(title: String, subtitle: String? = nil, selectableIdentity: Bool = false, metadata: String? = nil,
         @ViewBuilder detail: @escaping () -> Detail = { EmptyView() },
         @ViewBuilder icon: @escaping () -> Icon, @ViewBuilder actions: @escaping () -> Actions) {
        self.title = title
        self.subtitle = subtitle
        self.selectableIdentity = selectableIdentity
        self.metadata = metadata
        self.detail = detail
        self.icon = icon
        self.actions = actions
    }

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

    private var row: some View {
        HStack(spacing: CitoTokens.Spacing.small) {
            icon()
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                HStack(alignment: .firstTextBaseline, spacing: CitoTokens.Spacing.small) {
                    Text(verbatim: title).font(CitoTokens.body.weight(.medium))
                    if let metadata {
                        Text(verbatim: metadata).font(CitoTokens.meta).foregroundStyle(CitoTokens.foreground(.muted))
                    }
                }
                if let subtitle {
                    Text(verbatim: subtitle).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                }
                detail()
            }
            Spacer(minLength: 0)
        }
    }
}
