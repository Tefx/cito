import SwiftUI

@MainActor
struct QuickSearchInspector: View {
    @ObservedObject var store: WorkspaceStore
    @ObservedObject var app: AppStore
    let peer: RemotePeer
    let title: String
    let message: () -> Void
    let copy: (RemotePeer) -> Bool
    @FocusState private var titleFocused: Bool

    private var hub: Hub? { peer.hub.flatMap(app.hub) }
    private var live: Bool { store.directoryActionsAvailable }
    private var mode: ChannelAttachment.ListenMode? { store.directoryListenMode(peer) }
    private var pinned: Bool { mode == .manual }
    private var editing: Bool { store.inspectorRenameText(for: peer) != nil }
    private var renamePending: Bool { store.inspectorRename?.pending == true }
    private var hasRename: Bool { store.canControl(.rename, peer: peer) }
    private var canRename: Bool { hasRename && store.inspectorRename == nil && app.drafts[.rename] == nil }
    private var canSetVisibility: Bool { store.canControl(.visibility, peer: peer) }
    private var canCompose: Bool { peer.canMessage && hub?.readiness == .connected }
    private var canStop: Bool { store.canControl(.stop, peer: peer) }
    private var canToggleMode: Bool { store.canControl(.listenMode, peer: peer) }

    var body: some View {
        ScrollView {
            CitoCard(header: { header }) { fields }
                .padding(CitoTokens.Spacing.medium)
        }
        .frame(maxHeight: .infinity)
        .controlSize(.small)
    }

    @ViewBuilder
    func rowActions(activate: @escaping () -> Bool, inspect: @escaping () -> Void) -> some View {
        Button("Copy Address") { if activate(), !copy(peer) { inspect() } }
            .disabled(!live || peer.directoryCopyAddress.isEmpty)
        if canCompose {
            Button("Message…") { if activate() { message() } }.disabled(!live || app.draftEditFenceActive)
        }
        Button("Inspect…") { if activate() { inspect() } }.disabled(!live)
        if hasRename {
            Button("Rename…") { if activate() { beginRename(); inspect() } }.disabled(!canRename)
        }
        if canToggleMode {
            Button(pinned ? "Unpin" : "Pin") {
                if activate() { store.toggleDirectoryListenMode(peer) }
            }
        }
        if canSetVisibility {
            Menu("Visibility") {
                ForEach(SessionVisibility.allCases, id: \.self) { choice in
                    Button { if activate() { setVisibility(choice) } } label: {
                        if peer.scope == choice.rawValue { Label(choice.title, systemImage: "checkmark") }
                        else { Text(choice.title) }
                    }.disabled(peer.scope == choice.rawValue)
                }
            }
        }
        if canStop {
            Divider()
            Button("Stop Session…", role: .destructive) { if activate() { requestStop() } }
        }
    }

    private var header: some View {
        let meta = app.menu.harness(peer.harness)
        return HStack(spacing: CitoTokens.Spacing.small) {
            CitoEntityIcon(iconPath: meta?.icon_path, title: title, tint: meta?.tint,
                           systemImage: meta?.sf_symbol, size: 32)
            Text(verbatim: title).font(CitoTokens.title).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                .accessibilityAddTraits(.isHeader)
            Spacer(minLength: 0)
            if hasRename && !editing {
                Button(action: beginRename) { Image(systemName: "pencil") }
                    .buttonStyle(CitoGhostActionStyle()).accessibilityLabel("Rename").help("Rename")
                    .disabled(!canRename)
            }
        }
    }

    @ViewBuilder private var fields: some View {
        if editing {
            TextField("Session title", text: Binding(get: { store.inspectorRenameText(for: peer)?.text.wrappedValue ?? "" },
                                                     set: { store.editInspectorRename($0, peer: peer) }))
                .focused($titleFocused).onAppear { titleFocused = true }.onSubmit(saveRename)
                .disabled(app.draftEditFenceActive || renamePending)
            HStack {
                Button("Cancel") { store.cancelInspectorRename() }.disabled(app.draftEditFenceActive || renamePending)
                Button("Save", action: saveRename).disabled(!store.canSaveInspectorRename(peer))
            }
            if let failure = store.inspectorRename?.failure { fact(singleLineDisplayText(failure)) }
        }
        if !peer.directoryCopyAddress.isEmpty {
            DirectoryAddress(value: peer.directoryCopyAddress, key: WorkspaceStore.addressCopyKey(peer.routeID),
                             feedback: app.copyFeedback, canCopy: live, copy: { _ = copy(peer) })
            Divider()
        }
        DirectorySessionFacts(about: peer.about ?? peer.display_about, repository: peer.repo,
                              branch: peer.branch, directory: peer.cwd,
                              device: store.deviceName(for: peer))
        let scope = peer.scope.flatMap(SessionVisibility.init(rawValue:))
        if let scope, canSetVisibility {
            CitoInlineRow(title: SessionVisibility.label, trailing: {
                CitoSegmentedPicker(label: SessionVisibility.label, options: SessionVisibility.allCases,
                                    selection: Binding(get: { scope }, set: setVisibility),
                                    title: \.title).fixedSize()
            })
        } else {
            CitoInlineRow(title: SessionVisibility.label, trailing: { fact(scope?.title ?? "Unknown") })
        }
        CitoInlineRow(title: "Listen Mode", trailing: {
            fact(pinned ? "Pinned" : (mode == .auto ? "Automatic" : "Unknown"))
            if canToggleMode {
                Button(pinned ? "Unpin" : "Pin") { store.toggleDirectoryListenMode(peer) }
            }
        })
        if canCompose || canStop {
            Divider()
            CitoActionBar {
                if canCompose {
                    Button(action: message) { Label("Message…", systemImage: "envelope") }
                        .buttonStyle(CitoGhostActionStyle())
                        .keyboardShortcut(.return, modifiers: .shift).help("Message… (⇧↵)")
                        .disabled(!store.canMessage(peer))
                }
            } trailing: {
                if canStop {
                    Button("Stop Session…", role: .destructive, action: requestStop)
                        .buttonStyle(CitoGhostActionStyle(tone: .danger))
                }
            }
        }
    }

    private func fact(_ value: String) -> some View {
        Text(verbatim: value).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
    }

    private func beginRename() { store.beginInspectorRename(peer) }

    private func saveRename() {
        guard (NSApp.keyWindow?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true else { return }
        store.saveInspectorRename(peer)
    }

    private func requestStop() { store.requestDirectoryStop(peer, title: title) }

    private func setVisibility(_ visibility: SessionVisibility) { store.changeDirectoryVisibility(visibility, peer: peer) }
}

struct DirectorySessionFacts: View {
    let about: String?, repository: String?, branch: String?, directory: String?, device: String?

    var body: some View {
        Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: CitoTokens.Spacing.small,
             verticalSpacing: CitoTokens.Spacing.tiny) {
            fact("About", about)
            fact("Repository", repository)
            fact("Branch", branch)
            fact("Directory", directory.map { compactHomePath(singleLineDisplayText($0)) })
            fact("Device", device)
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder private func fact(_ label: LocalizedStringKey, _ value: String?) -> some View {
        if let value, !value.trimmedWhitespace.isEmpty {
            GridRow {
                Text(label).font(CitoTokens.secondary.weight(.semibold)).fixedSize()
                Text(verbatim: value).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                    .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}

@MainActor
struct SessionAddressCopyButton: View {
    enum Style { case icon, row, inspector }
    let style: Style
    let key: CopyFeedbackKey
    @ObservedObject var feedback: CopyFeedback
    let copy: () -> Void
    @State private var hovering = false
    @FocusState private var focused: Bool

    var body: some View {
        let result = feedback.result(for: key)
        let status = result == .copied ? "Copied" : result == .failed ? "Copy failed" : "Copy Address"
        let icon = result == .copied ? "checkmark" : result == .failed ? "exclamationmark.circle" : "doc.on.doc"
        Group {
            switch style {
            case .icon:
                let shape = RoundedRectangle(cornerRadius: 5)
                Button(action: copy) {
                    Image(systemName: icon).frame(width: 30, height: 30).contentShape(Rectangle())
                }.buttonStyle(.borderless)
                    .background(hovering ? Color(nsColor: CitoPalette.inset) : .clear, in: shape)
                    .overlay { if focused { shape.strokeBorder(CitoTokens.border(.accent)).allowsHitTesting(false) } }
                    .focused($focused).onHover { hovering = $0 }
            case .row:
                Button(action: copy) {
                    if result == nil { Text("Copy").frame(minWidth: 30) }
                    else { Image(systemName: icon).frame(minWidth: 30) }
                }.buttonStyle(CitoGhostActionStyle(tone: result == .failed ? .danger : .muted))
            case .inspector:
                Button(action: copy) {
                    Label("Copy Address", systemImage: icon)
                }.buttonStyle(CitoPrimaryActionStyle())
            }
        }.accessibilityLabel("Copy Address").accessibilityValue(result == nil ? "" : status).help(status)
    }
}

@MainActor
private struct DirectoryAddress: View {
    let value: String
    let key: CopyFeedbackKey
    @ObservedObject var feedback: CopyFeedback
    let canCopy: Bool
    let copy: () -> Void

    var body: some View {
        let result = feedback.result(for: key)
        HStack(spacing: CitoTokens.Spacing.small) {
            Text(verbatim: value).font(CitoTokens.opaqueValue).textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
            SessionAddressCopyButton(style: .inspector, key: key, feedback: feedback, copy: copy)
                .disabled(!canCopy).fixedSize()
        }
        if result == .failed {
            Text("Could not copy automatically. Select and copy the address above.")
                .font(CitoTokens.meta).foregroundStyle(CitoTokens.foreground(.muted))
        }
    }
}
