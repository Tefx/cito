import SwiftUI

@MainActor
struct QuickSearchView: View {
    @ObservedObject var store: WorkspaceStore
    let copyAddress: (RemotePeer) -> Bool
    let close: () -> Void
    var installEscape: ((() -> Void)?) -> Void = { _ in }

    var body: some View {
        if let app = store.app {
            QuickSearchContent(store: store, app: app, copyAddress: copyAddress, close: close, installEscape: installEscape)
        }
    }
}

@MainActor
private struct QuickSearchContent: View {
    @ObservedObject var store: WorkspaceStore
    @ObservedObject var app: AppStore
    let copyAddress: (RemotePeer) -> Bool
    let close: () -> Void
    let installEscape: ((() -> Void)?) -> Void
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @FocusState private var searches: Bool
    @State private var inspecting = false
    @State private var actionError: String?
    @State private var rename: QuickSearchInspector.Rename?

    private var hubs: [Hub] { app.hubs.filter(\.enabled) }
    private var active: Bool { store.isOpen && store.query.mode == .directory }
    private var candidates: [DirectoryCandidate] {
        store.visibleCandidates
    }
    private var selection: Binding<WorkspaceStore.DirectorySelection?> {
        Binding(get: { store.directorySelection }, set: { id in store.selectDirectory(id) })
    }
    private var selectedPeer: RemotePeer? {
        store.visiblePeers.first { peerID($0) == store.directorySelection }
    }
    private var selectedCandidate: DirectoryCandidate? {
        candidates.first { candidateID($0) == store.directorySelection }
    }
    private var hasSelection: Bool { selectedPeer != nil || selectedCandidate != nil }

    var body: some View {
        GeometryReader { geometry in
            let split = geometry.size.width >= 600
            VStack(spacing: 0) {
                searchField.padding([.top, .horizontal], 10)
                filters.padding(.horizontal, 8)
                Divider()
                if active {
                    SendAdvisory(store: store)
                    if let error = store.error ?? actionError {
                        HStack {
                            Text(verbatim: singleLineDisplayText(error)).textSelection(.enabled)
                            Spacer()
                            if store.error != nil { Button("Refresh", action: store.refresh) }
                        }.padding(8)
                    }
                    if let rename, selectedPeer.map(rename.owns) != true {
                        HStack {
                            Text("Rename draft for \(singleLineDisplayText(rename.peer.title))")
                                .lineLimit(1).help(rename.peer.title)
                            Spacer(minLength: 0)
                            Button("Return to Session") {
                                if let peer = store.visiblePeers.first(where: rename.owns) {
                                    store.selectDirectory(peerID(peer)); inspecting = true
                                }
                            }.disabled(!store.visiblePeers.contains(where: rename.owns))
                            Button("Cancel Rename", action: cancelRename)
                                .disabled(app.draftEditFenceActive || rename.request.map(app.isPending) == true)
                        }.controlSize(.small).padding(6)
                    }
                    if !split && inspecting && hasSelection {
                        Button { back() } label: { Label("Back to Results", systemImage: "chevron.left") }
                            .frame(maxWidth: .infinity, alignment: .leading).padding(8)
                        inspector
                    } else if split {
                        HStack(spacing: 0) {
                            results.frame(width: floor(geometry.size.width * 0.44))
                            Divider()
                            inspector.frame(maxWidth: .infinity)
                        }
                    } else {
                        results
                    }
                    if let draft = store.draft, draft.pin.reply == nil {
                        Divider()
                        QuickSearchComposer(store: store, app: app, draft: draft,
                            browsingAway: selectedPeer.map { !draft.pin.target.utf8.elementsEqual($0.scoped_id.utf8) } ?? true,
                            windowHeight: geometry.size.height, onEscape: { escape(split: split) })
                    }
                    footer(split: split).padding(8)
                } else {
                    placeholder("Activate Directory to search.")
                }
            }
            .onExitCommand { escape(split: split) }
            .onAppear { installEscape { escape(split: split) } }
            .onChange(of: split) { value in installEscape { escape(split: value) } }
            .onDisappear { installEscape(nil) }
        }
        .background(NativeSurfaceTokens.background(reduceTransparency: reduceTransparency))
        .defaultFocus($searches, true)
        .onAppear { searches = true }
        .onChange(of: store.searchFocusRevision) { _ in back() }
        .onChange(of: store.directorySelection) { _ in actionError = nil }
        .onChange(of: store.query) { _ in inspecting = false; actionError = nil }
        .onChange(of: store.peers) { peers in
            guard let rename, let submitted = rename.submitted,
                  let hub = rename.peer.hub.flatMap(app.hub), rename.fence.sharesProfileAuthority(with: ControlFence(hub)),
                  peers.contains(where: { rename.owns($0) && $0.title.utf8.elementsEqual(submitted.text.wrappedValue.utf8) }) else { return }
            app.commit(.rename, submitted: submitted)
            if app.drafts[.rename]?.dirty != true { self.rename = nil }
        }
        .onMoveCommand { direction in
            if direction == .down { move(by: 1) }
            if direction == .up { move(by: -1) }
        }
    }

    private var searchField: some View {
        HStack {
            Image(systemName: "magnifyingglass").foregroundStyle(NativeSurfaceTokens.secondary).accessibilityHidden(true)
            TextField("Search Directory", text: Binding(get: { active ? store.query.text.wrappedValue : "" }, set: { text in
                change { $0.text = .init(wrappedValue: text) }
            }), prompt: Text("Search Directory").foregroundColor(.primary))
            .textFieldStyle(.roundedBorder)
            .searchFieldOutline()
            .focused($searches)
            .onSubmit(copyOrInspect)
            if store.queryPending && active { ProgressView().controlSize(.small).accessibilityLabel("Searching") }
        }
    }

    private var filters: some View {
        HStack(spacing: 4) {
            Picker("Scope", selection: Binding(get: { store.query.scope }, set: { scope in change { $0.scope = scope } })) {
                Text("All").tag(DirectoryScopeFilter.all)
                Text("Mine").tag(DirectoryScopeFilter.mine)
            }
            .pickerStyle(.segmented).labelsHidden().frame(width: 82).padding(.trailing, 5)
            typeMenu
            if store.showsDeviceFilter { deviceMenu }
            QuickSearchHubMenu(hubs: hubs, selected: store.query.hub) { hub in change { $0.hub = hub } }
            Spacer(minLength: 0)
        }
        .controlSize(.small)
        .frame(height: 32)
        .disabled(!active)
    }

    private var harnesses: [HarnessMeta] {
        app.menu.harnesses.filter { $0.id != "human" && ($0.kind == nil || $0.kind == "agent" || $0.kind == "agent-harness") }
            .sorted { ($0.order, $0.id) < ($1.order, $1.id) }
    }

    private var typeMenu: some View {
        Menu {
            typeChoice("All Types", harness: "all", mode: "all")
            typeChoice("People", harness: "human", mode: "human")
            ForEach(harnesses, id: \.id) { type in
                typeChoice(singleLineDisplayText(type.display_name), harness: type.id, mode: "plugin")
            }
        } label: {
            let title = switch store.query.harnessMode {
            case "human": "People"
            case "plugin": singleLineDisplayText(harnesses.first { $0.id == store.query.harness }?.display_name ?? store.query.harness)
            default: "All Types"
            }
            Text(verbatim: title).lineLimit(1)
        }.menuStyle(.borderlessButton).accessibilityLabel("Type filter")
    }

    private func typeChoice(_ title: String, harness: String, mode: String) -> some View {
        Button { change { $0.harness = harness; $0.harnessMode = mode } } label: {
            Label { Text(verbatim: title) } icon: {
                if store.query.harnessMode == mode && store.query.harness == harness { Image(systemName: "checkmark") }
            }
        }
    }

    private var deviceMenu: some View {
        Menu {
            deviceChoice("All Devices", filter: .all)
            ForEach(store.deviceIDs, id: \.self) { id in deviceChoice(deviceName(id), filter: .device(id)) }
        } label: {
            switch store.selectedDeviceFilter {
            case .all: Text("All Devices").lineLimit(1)
            case .device(let id): Text(verbatim: deviceName(id)).lineLimit(1)
            }
        }.menuStyle(.borderlessButton).accessibilityLabel("Device filter")
    }

    private func deviceChoice(_ title: String, filter: WorkspaceStore.DeviceFilter) -> some View {
        Button {
            store.selectDevice(filter)
            if !hasSelection { store.selectDirectory(nil); inspecting = false }
        } label: {
            Label { Text(verbatim: title) } icon: {
                if store.selectedDeviceFilter == filter { Image(systemName: "checkmark") }
            }
        }
    }

    private func deviceName(_ id: OpaqueString) -> String {
        if let handoff = store.deviceHandoff, handoff.id == id { return handoff.title }
        let raw = singleLineDisplayText(store.peers.first {
            $0.host_id.map(OpaqueString.init(wrappedValue:)) == id
        }?.host_name ?? "")
        return raw.isEmpty ? String(id.wrappedValue.prefix(8)) : (raw.lowercased().hasSuffix(".local") ? String(raw.dropLast(6)) : raw)
    }

    private var results: some View {
        VStack(spacing: 0) {
            let empty = store.visiblePeers.isEmpty && candidates.isEmpty
            if let coverage = store.directoryCoverage, let notice = coverage.notice {
                DisclosureGroup(empty ? "Directory coverage" : notice) {
                    ScrollView {
                        VStack(alignment: .leading) {
                            ForEach(Array(store.directoryRecoveries.enumerated()), id: \.offset) { _, recovery in
                                Button(recovery.title) { store.recoverDirectory(recovery) }
                                    .disabled(app.draftEditFenceActive)
                            }
                            ForEach(Array(coverage.details.enumerated()), id: \.offset) { warning in
                                Text(verbatim: singleLineDisplayText(warning.element)).textSelection(.enabled)
                            }
                            Button("Refresh", action: store.refresh)
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }.frame(maxHeight: 72)
                }.disclosureGroupStyle(LegibleDisclosureStyle()).padding(6)
            }
            if empty {
                placeholder(store.directoryEmptyText)
            } else {
                ScrollViewReader { proxy in
                    List(selection: selection) {
                        ForEach(store.visiblePeers, id: \.directoryRowKey) { peer in
                            VStack(alignment: .leading, spacing: 3) {
                                let title = displayTitle(peer)
                                Text(verbatim: title).fontWeight(.medium).lineLimit(1).help(title)
                                let subtitle = WorkspaceStore.subtitle(peer, allHubs: store.query.hub.isEmpty, hubCount: hubs.count)
                                Text(verbatim: subtitle).font(.caption).lineLimit(2).help(subtitle)
                                let snippet = peer.display_about ?? peer.about
                                if !snippet.isEmpty {
                                    Text(verbatim: snippet).font(.caption).lineLimit(2).help(snippet)
                                }
                            }
                            .frame(maxWidth: .infinity, alignment: .leading).padding(.vertical, 3)
                            .contentShape(Rectangle())
                            .contextMenu {
                                peerInspector(peer).rowActions(activate: {
                                    guard active, !store.queryPending, store.visiblePeers.contains(peer) else { return false }
                                    store.selectDirectory(peerID(peer))
                                    return true
                                }, inspect: { inspecting = true; searches = false })
                            }
                            .tag(peerID(peer)).id(peerID(peer))
                        }
                        if !candidates.isEmpty {
                            Section {
                                ForEach(candidates, id: \.directoryRowKey) { candidate in
                                    VStack(alignment: .leading, spacing: 3) {
                                        Text(verbatim: singleLineDisplayText(candidate.title)).fontWeight(.medium).lineLimit(1)
                                        let detail = candidateDetail(candidate)
                                        Text(verbatim: detail).font(.caption).lineLimit(1).help(detail)
                                    }.padding(.vertical, 3).tag(candidateID(candidate)).id(candidateID(candidate))
                                }
                            } header: {
                                Text("Available on This Mac").foregroundColor(NativeSurfaceTokens.secondary)
                            }
                        }
                    }.listStyle(.plain)
                    .onChange(of: store.directorySelection) { id in if let id { proxy.scrollTo(id) } }
                }
            }
        }
    }

    @ViewBuilder private var inspector: some View {
        if let peer = selectedPeer {
            peerInspector(peer)
        } else if let candidate = selectedCandidate {
            Form {
                Section {
                    Text(verbatim: singleLineDisplayText(candidate.title)).font(.headline).textSelection(.enabled)
                    Text(verbatim: candidateDetail(candidate)).foregroundStyle(NativeSurfaceTokens.secondary).textSelection(.enabled)
                }
                Section("Listen Mode") {
                    if candidate.canListen && candidate.blockedRoute(app.hub(candidate.hub)?.readiness) == nil {
                        Button("Listen and Compose", action: compose)
                            .keyboardShortcut(.return, modifiers: .shift)
                            .disabled(store.queryPending || app.draftEditFenceActive || app.hub(candidate.hub)?.readiness != .connected)
                    } else {
                        Text(candidate.needs_reload ? "Reload this session before listening." : "This session is not ready to listen.")
                        if let hint = candidate.reload_command, candidate.needs_reload {
                            Text(verbatim: hint).font(.system(.body, design: .monospaced)).textSelection(.enabled)
                        }
                    }
                }
            }.formStyle(.grouped)
        } else {
            placeholder("Select a result to inspect it.")
        }
    }

    private func peerInspector(_ peer: RemotePeer) -> QuickSearchInspector {
        QuickSearchInspector(store: store, app: app, peer: peer, title: displayTitle(peer), rename: $rename,
                             message: compose, copy: copyAddress)
    }

    private func escape(split: Bool) {
        if store.handleDirectoryEscape(searchFocused: searches, cancelRename: {
            guard rename != nil else { return false }
            cancelRename()
            return true
        }) { return }
        if !split && inspecting { back() } else { close() }
    }

    private func cancelRename() {
        guard let rename, !app.draftEditFenceActive, rename.request.map(app.isPending) != true else { return }
        if app.drafts[.rename]?.generation == rename.generation { app.discard(.rename) }
        self.rename = nil
    }

    private func footer(split: Bool) -> some View {
        HStack(spacing: 6) {
            Text(verbatim: summary).font(.caption).foregroundStyle(NativeSurfaceTokens.secondary).lineLimit(1).help(summary)
            Spacer(minLength: 0)
            if !split && !inspecting {
                Button("Inspect…") { inspecting = true; searches = false }
                    .keyboardShortcut("i", modifiers: .command).disabled(!hasSelection)
            }
            if (!split && !inspecting) || (split && !hasSelection) {
                Button("Message…", action: compose).keyboardShortcut(.return, modifiers: .shift)
                    .disabled(!canCompose)
            }
            if (!split && !inspecting) || (split && !hasSelection) {
                Button(action: copyOrInspect) { Image(systemName: "doc.on.doc") }
                    .accessibilityLabel("Copy Address").help("Copy Address")
                    .disabled(store.queryPending || actionablePeer == nil)
            }
        }.controlSize(.small)
    }

    private var summary: String {
        guard let page = store.directory else { return "" }
        let shown = store.peers.count
        let visible = store.visiblePeers.count
        let local = page.local_candidate_total ?? candidates.count
        if visible < shown { return "\(visible) of \(shown) online" }
        if let matched = page.matched_count, matched > shown { return "\(shown) of \(matched) matched" }
        return "\(shown) online" + (local > 0 ? " · \(local) local" : "")
    }

    private var actionablePeer: RemotePeer? { store.directoryActionPeer }
    private var canCompose: Bool {
        guard active, !store.queryPending, !app.draftEditFenceActive else { return false }
        if let candidate = selectedCandidate {
            return candidate.canListen && app.hub(candidate.hub)?.readiness == .connected
        }
        guard let peer = actionablePeer, let hub = peer.hub else { return false }
        return QuickSearchInspector.canMessage(peer) && app.hub(hub)?.readiness == .connected
    }

    private func compose() {
        guard canCompose else { return }
        if let candidate = selectedCandidate {
            guard store.draft?.text.isEmpty != false else {
                actionError = "Finish or cancel the pinned draft before listening and composing."
                return
            }
            store.listenAndCompose(candidate)
        } else if let peer = actionablePeer, let hub = peer.hub {
            if !hasSelection { store.selectDirectory(peerID(peer)) }
            if !store.openComposer(hub: hub, target: peer.scoped_id, display: peer.directoryCopyAddress) {
                actionError = "Finish or cancel the pinned draft before composing to a different address."
            }
        }
        searches = false
    }

    private func copyOrInspect() {
        guard active, !store.queryPending else { return }
        if let peer = actionablePeer, !peer.directoryCopyAddress.isEmpty {
            store.selectDirectory(peerID(peer))
            if !copyAddress(peer) {
                inspecting = true
                searches = false
                actionError = "Could not copy automatically. Select and copy the address in the Inspector."
            }
        } else if hasSelection {
            inspecting = true
            searches = false
        }
    }

    private func change(_ update: (inout WorkspaceStore.Query) -> Void) {
        guard active else { return }
        var query = store.query
        update(&query)
        store.changeQuery(query)
    }

    private func back() { inspecting = false; searches = true }

    private func move(by step: Int) {
        guard active, !store.queryPending, !inspecting else { return }
        let ids = store.visiblePeers.map(peerID) + candidates.map(candidateID)
        guard !ids.isEmpty else { return }
        let previous = store.directorySelection.flatMap { ids.firstIndex(of: $0) } ?? (step > 0 ? -1 : ids.count)
        store.selectDirectory(ids[min(ids.count - 1, max(0, previous + step))])
    }

    private func peerID(_ peer: RemotePeer) -> WorkspaceStore.DirectorySelection { .peer(peer.directoryRowKey) }
    private func candidateID(_ candidate: DirectoryCandidate) -> WorkspaceStore.DirectorySelection { candidate.directoryRowKey }

    private func displayTitle(_ peer: RemotePeer) -> String {
        let appName = app.menu.harnesses.first { $0.id == peer.harness }?.display_name
        let preferred = peer.display_title.flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 }
        let name = preferred ?? (peer.use_app_title == true ? appName ?? peer.title : peer.title)
        let title = singleLineDisplayText(name)
        return title.isEmpty ? singleLineDisplayText(appName ?? peer.display_address) : title
    }

    private func candidateDetail(_ candidate: DirectoryCandidate) -> String {
        let context = candidate.repo.isEmpty ? compactHomePath(candidate.cwd) : candidate.repo + (candidate.branch.isEmpty ? "" : "/" + candidate.branch)
        let hub = store.query.hub.isEmpty && hubs.count > 1 ? candidate.hub : ""
        return [context, "#\(candidate.session_id.prefix(8))", hub].map(singleLineDisplayText).filter { !$0.isEmpty }.joined(separator: " · ")
    }

    private func placeholder(_ text: String) -> some View {
        Text(text).foregroundStyle(NativeSurfaceTokens.secondary).frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

extension WorkspaceStore.DirectorySelection: Hashable {
    func hash(into hasher: inout Hasher) {
        switch self {
        case .peer(let id): hasher.combine(0); hasher.combine(id)
        case .candidate(let hub, let harness, let session):
            hasher.combine(1); hasher.combine(hub); hasher.combine(harness); hasher.combine(session)
        }
    }
}

private extension RemotePeer {
    var directoryRowKey: OpaqueString { .init(wrappedValue: scoped_id) }
}

private extension DirectoryCandidate {
    var directoryRowKey: WorkspaceStore.DirectorySelection {
        .candidate(hub: hub, harness: harness, session: .init(wrappedValue: session_id))
    }
}
