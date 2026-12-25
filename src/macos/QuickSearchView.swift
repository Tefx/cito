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
    @FocusState private var resultsFocused: Bool
    @State private var inspecting = false
    @State private var actionError: (selection: WorkspaceStore.DirectorySelection, text: String)?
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
            let drilledIn = !split && inspecting && hasSelection
            VStack(spacing: 0) {
                if !drilledIn {
                    searchField.padding([.top, .horizontal], CitoTokens.Spacing.small)
                    filters.padding(.horizontal, CitoTokens.Spacing.small)
                    Divider()
                }
                if active {
                    SendAdvisory(store: store)
                    if let feedback = store.enrollmentFeedback {
                        CitoBanner(tone: feedback.confirmed ? .success : .warning, message: feedback.message,
                                   primary: feedback.confirmed ? nil : .init(title: "Refresh", perform: store.refresh),
                                   secondary: .init(title: "Dismiss", perform: store.dismissEnrollmentFeedback))
                            .padding(CitoTokens.Spacing.small)
                    }
                    if let actionError, actionError.selection == store.directorySelection {
                        CitoBanner(tone: .warning, message: actionError.text).padding(CitoTokens.Spacing.small)
                    }
                    if let rename, selectedPeer.map(rename.owns) != true {
                        HStack {
                            Text("Rename draft for \(displayTitle(rename.peer))")
                                .lineLimit(1).help(displayTitle(rename.peer))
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
                    if drilledIn {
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
                            browsingAway: selectedPeer.map { !draft.pin.target.utf8.elementsEqual($0.routeID.utf8) } ?? true,
                            windowHeight: geometry.size.height, onEscape: { escape(split: split) })
                    }
                    footer(split: split).padding(8)
                } else {
                    CitoPlaceholder("Activate Directory to search.")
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
        .onChange(of: store.searchFocusRevision) { _ in inspecting = false; searches = true }
        .onChange(of: store.directorySelection) { id in
            if actionError?.selection != id { actionError = nil }
        }
        .onChange(of: store.query) { _ in inspecting = false; actionError = nil }
        .onChange(of: store.peers) { peers in
            guard let rename, let submitted = rename.submitted,
                  let hub = rename.peer.hub.flatMap(app.hub), rename.fence.sharesProfileAuthority(with: ControlFence(hub)),
                  peers.contains(where: { rename.owns($0) && $0.title?.utf8.elementsEqual(submitted.text.wrappedValue.utf8) == true }) else { return }
            app.commit(.rename, submitted: submitted)
            if app.drafts[.rename]?.dirty != true { self.rename = nil }
        }
        .onMoveCommand { direction in
            guard searches else { return }
            if direction == .down { move(by: 1) }
            if direction == .up { move(by: -1) }
        }
    }

    private var searchField: some View {
        HStack {
            Image(systemName: "magnifyingglass").foregroundStyle(NativeSurfaceTokens.secondary).accessibilityHidden(true)
            CitoSearchField(title: "Search Directory", text: Binding(get: { active ? store.query.text.wrappedValue : "" }, set: { text in
                change { $0.text = .init(wrappedValue: text) }
            }))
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
                DisclosureGroup(empty ? "Directory Coverage" : notice) {
                    ScrollView {
                        VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                            ForEach(Array(store.directoryRecoveries.enumerated()), id: \.offset) { _, recovery in
                                Button(recovery.title) { store.recoverDirectory(recovery) }
                                    .disabled(app.draftEditFenceActive)
                            }
                            ForEach(coverage.details.indices, id: \.self) { index in
                                Text(verbatim: singleLineDisplayText(coverage.details[index])).textSelection(.enabled)
                            }
                            if !empty { Button("Retry", action: store.refresh) }
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }.frame(maxHeight: 72)
                }.disclosureGroupStyle(LegibleDisclosureStyle()).padding(CitoTokens.Spacing.small)
            }
            if empty {
                if store.queryPending {
                    CitoPlaceholder("Searching…")
                } else {
                    ScrollView { emptyState }
                }
            } else {
                resultList
            }
        }
    }

    private var resultList: some View {
        ScrollViewReader { proxy in
            List(selection: selection) {
                if !store.visiblePeers.isEmpty {
                    Section {
                        ForEach(store.visiblePeers, id: \.directoryRowKey) { peer in
                            peerRow(peer).tag(peerID(peer)).id(peerID(peer))
                        }
                    } header: {
                        resultHeader("In Network")
                    }
                }
                if !candidates.isEmpty {
                    Section {
                        ForEach(candidates, id: \.directoryRowKey) { candidate in
                            candidateRow(candidate).tag(candidateID(candidate)).id(candidateID(candidate))
                        }
                    } header: {
                        resultHeader("Available on This Mac")
                    }
                }
            }
            .listStyle(.plain)
            .focused($resultsFocused)
            .contextMenu(forSelectionType: WorkspaceStore.DirectorySelection.self) { items in
                if let id = items.first, items.count == 1 {
                    if let peer = store.visiblePeers.first(where: { peerID($0) == id }) {
                        peerInspector(peer).rowActions(activate: {
                            store.visiblePeers.contains(peer) && selectResult(id)
                        }, inspect: inspectSelection)
                    } else if let candidate = candidates.first(where: { candidateID($0) == id }) {
                        Button("Inspect…") { if selectResult(id) { inspectSelection() } }
                        if canListen(candidate) { Button("Listen") { listen(candidate) } }
                    }
                }
            } primaryAction: { items in
                if let id = items.first, items.count == 1, selectResult(id) { inspectSelection() }
            }
            .onAppear { if let id = store.directorySelection { proxy.scrollTo(id) } }
            .onChange(of: store.directorySelection) { id in if let id { proxy.scrollTo(id) } }
        }
    }

    private func resultHeader(_ title: LocalizedStringKey) -> some View {
        Text(title).foregroundStyle(NativeSurfaceTokens.secondary).accessibilityAddTraits(.isHeader)
    }

    private var emptyState: CitoEmptyState {
        if store.error != nil || store.directoryCoverage?.status != .ok {
            return CitoEmptyState(icon: "exclamationmark.triangle", title: "Search Coverage",
                description: singleLineDisplayText(store.error ?? store.directoryEmptyText),
                action: .init(title: "Retry", perform: store.refresh))
        }
        if hasFilters {
            return CitoEmptyState(icon: "magnifyingglass", title: "No Results in This View",
                description: store.directoryEmptyText, action: .init(title: "Reset Filters", perform: resetFilters))
        }
        return CitoEmptyState(icon: "person.2", title: "No Sessions or People",
            description: "Connect an Agent App to make local sessions available to listen.",
            action: .init(title: "Set Up Agent Apps", perform: {
                app.settings.open(tab: .apps)
                store.showSettings()
            }))
    }

    private var hasFilters: Bool {
        !store.query.text.wrappedValue.isEmpty || !store.query.hub.isEmpty || store.query.scope != .all ||
            store.query.harnessMode != "all" || store.selectedDeviceFilter != .all
    }

    private func resetFilters() {
        store.selectDevice(.all)
        store.changeQuery(.init())
        searches = true
    }

    @ViewBuilder private var inspector: some View {
        if let peer = selectedPeer {
            peerInspector(peer)
        } else if let candidate = selectedCandidate {
            candidateInspector(candidate)
        } else {
            CitoPlaceholder("Select a result to inspect it.")
        }
    }

    private func peerInspector(_ peer: RemotePeer) -> QuickSearchInspector {
        QuickSearchInspector(store: store, app: app, peer: peer, title: displayTitle(peer), rename: $rename,
                             message: { compose(to: peer) }, copy: copyAddress)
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
            Text(verbatim: summary).font(CitoTokens.tabular()).foregroundStyle(NativeSurfaceTokens.secondary)
                .lineLimit(1).help(summary)
            Spacer(minLength: 0)
            if !split && !inspecting {
                if hasSelection {
                    Button("Inspect…", action: inspectSelection).keyboardShortcut("i", modifiers: .command)
                }
                if let candidate = selectedCandidate, canListen(candidate) {
                    Button("Listen & Compose") { compose(candidate) }.keyboardShortcut(.return, modifiers: .shift)
                }
            }
            if (!split && !inspecting) || (split && !hasSelection), let peer = actionablePeer {
                if store.canMessage(peer) {
                    Button("Message…") { compose(to: peer) }.keyboardShortcut(.return, modifiers: .shift)
                }
                if !peer.directoryCopyAddress.isEmpty {
                    Button(action: copyOrInspect) { Image(systemName: "doc.on.doc") }
                        .accessibilityLabel("Copy Address").help("Copy Address")
                }
            }
        }.controlSize(.small)
    }

    private var summary: String {
        guard let page = store.directory else { return "" }
        let shown = store.visiblePeers.count
        let network = page.matched_count.map { $0 != shown ? "\(shown) shown of \($0) matched" : "\(shown) matched" }
            ?? "\(shown) shown"
        let local = store.selectedDeviceFilter == .all ? page.local_candidate_total ?? candidates.count : 0
        return "\(network) · \(local) local"
    }

    private var actionablePeer: RemotePeer? { store.directoryActionPeer }

    private func canListen(_ candidate: DirectoryCandidate) -> Bool {
        active && store.canListen(candidate) && !store.enrollmentPending
    }

    private func listen(_ candidate: DirectoryCandidate) {
        guard canListen(candidate) else { return }
        store.listen(candidate)
    }

    private func compose(_ candidate: DirectoryCandidate) {
        guard canListen(candidate), selectedCandidate == candidate else { return }
        guard store.draft?.text.isEmpty != false else {
            actionError = (candidateID(candidate), "Finish or cancel the pinned draft before listening and composing.")
            return
        }
        actionError = nil
        store.listen(candidate, compose: true)
        searches = false
    }

    private func compose(to peer: RemotePeer) {
        guard store.canMessage(peer), store.visiblePeers.contains(peer), let hub = peer.hub,
              selectResult(peerID(peer)) else { return }
        if !store.openComposer(hub: hub, target: peer.routeID, display: peer.directoryCopyAddress) {
            actionError = (peerID(peer), "Finish or cancel the pinned draft before composing to a different address.")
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

    private func back() { inspecting = false; resultsFocused = true }

    private func inspectSelection() { inspecting = true; searches = false }

    private func selectResult(_ id: WorkspaceStore.DirectorySelection) -> Bool {
        guard active, !store.queryPending else { return false }
        switch id {
        case .peer: guard store.visiblePeers.contains(where: { peerID($0) == id }) else { return false }
        case .candidate: guard candidates.contains(where: { candidateID($0) == id }) else { return false }
        }
        store.selectDirectory(id)
        return true
    }

    private func move(by step: Int) {
        guard active, !store.queryPending else { return }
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
        let title = singleLineDisplayText(name ?? "")
        return title.isEmpty ? singleLineDisplayText(appName ?? peer.display_address) : title
    }

    private func peerRow(_ peer: RemotePeer) -> some View {
        let title = displayTitle(peer)
        let user = singleLineDisplayText(peer.user)
        let handle = peer.is_self_principal == false && !user.isEmpty && user.lowercased() != title.lowercased() ? "@\(user)" : ""
        let host = store.selectedDeviceFilter == .all ? singleLineDisplayText(peer.host_name) : ""
        let device = host.lowercased().hasSuffix(".local") ? String(host.dropLast(6)) : host
        let path = location(repo: peer.repo ?? "", branch: peer.branch ?? "", cwd: peer.cwd ?? "")
        let hub = showHubInContext ? peer.hub ?? "" : ""
        let snippet = peer.display_about ?? peer.about ?? ""
        let details = store.query.text.wrappedValue.isEmpty ? [handle, path, device, hub, snippet] : [snippet, handle, path, device, hub]
        return resultRow(title: title, harness: peer.harness, contexts: details,
                         id: peer.session_id ?? peer.listener_id) {
            if store.canMessage(peer) {
                Button { compose(to: peer) } label: { Image(systemName: "envelope") }
                    .buttonStyle(.borderless).accessibilityLabel("Message…").help("Message…")
            }
        }
    }

    private func candidateRow(_ candidate: DirectoryCandidate) -> some View {
        let title = candidateTitle(candidate)
        return resultRow(title: title, harness: candidate.harness, contexts: candidateContext(candidate), id: candidate.session_id) {
            if candidate.needs_reload {
                if let command = candidate.reload_command, !command.isEmpty {
                    let key = reloadCopyKey(candidate)
                    DirectoryReloadButton(command: command, key: key, feedback: app.copyFeedback, copy: store.copyText)
                } else {
                    Image(systemName: "arrow.clockwise").foregroundStyle(CitoTokens.foreground(.warning))
                        .accessibilityLabel("Reload Needed").help("Reload Needed")
                }
            } else if store.isEnrolling(candidateID(candidate)) {
                ProgressView().controlSize(.small).accessibilityLabel("Listening request pending")
            } else if store.canListen(candidate) {
                Button { listen(candidate) } label: { Text("Listen").foregroundStyle(CitoTokens.foreground(.accent)) }
                    .buttonStyle(.borderless).controlSize(.small).disabled(!canListen(candidate))
                    .help("Listen on \(singleLineDisplayText(candidate.hub))")
            }
        }
    }

    private func candidateInspector(_ candidate: DirectoryCandidate) -> some View {
        let title = candidateTitle(candidate)
        let context = contextParts(candidateContext(candidate) + [shortID(candidate.session_id)], excluding: title)
            .joined(separator: " · ")
        return ScrollView {
            CitoCard {
                Text(verbatim: title).font(CitoTokens.title).textSelection(.enabled)
                if !context.isEmpty {
                    Text(verbatim: context).font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
                        .textSelection(.enabled)
                }
                if candidate.needs_reload {
                    CitoSection(title: "Reload Needed") {
                        Text("Reload this session before listening.").font(CitoTokens.secondary)
                        if let command = candidate.reload_command, !command.isEmpty {
                            CitoCopyableValue(value: command, key: reloadCopyKey(candidate), feedback: app.copyFeedback,
                                              copy: { store.copyText(command) })
                        }
                    }
                } else if store.isEnrolling(candidateID(candidate)) {
                    ProgressView("Listening request pending…").controlSize(.small)
                } else if store.canListen(candidate) {
                    CitoActionBar {
                        Button("Listen & Compose ⇧↵") { compose(candidate) }
                            .buttonStyle(.borderedProminent).keyboardShortcut(.return, modifiers: .shift)
                            .disabled(!canListen(candidate))
                    }
                } else {
                    CitoInlineRow(title: "Listen Mode", subtitle: "This session is not ready to listen.")
                }
            }.padding(CitoTokens.Spacing.medium)
        }
    }

    private func resultRow<Trailing: View>(title: String, harness: String, contexts: [String], id: String,
                                           @ViewBuilder trailing: () -> Trailing) -> some View {
        let meta = app.menu.harnesses.first { $0.id == harness }
        let suffix = shortID(id)
        let parts = contextParts(contexts, excluding: title).filter { $0 != suffix }
        let context = parts.joined(separator: " · ")
        let full = [context, suffix].filter { !$0.isEmpty }.joined(separator: " · ")
        return HStack(spacing: CitoTokens.Spacing.small) {
            CitoEntityIcon(iconPath: meta?.icon_path, title: title, tint: meta?.tint,
                           systemImage: meta?.sf_symbol, size: 20)
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: title).font(CitoTokens.body.weight(.medium)).lineLimit(1).help(title)
                if !full.isEmpty {
                    HStack(spacing: 0) {
                        if !context.isEmpty { Text(verbatim: context).lineLimit(1) }
                        if !suffix.isEmpty {
                            Text(verbatim: context.isEmpty ? suffix : " · \(suffix)").fixedSize()
                        }
                    }
                    .font(CitoTokens.tabular(CitoTokens.secondary)).foregroundStyle(NativeSurfaceTokens.secondary)
                    .accessibilityElement(children: .ignore).accessibilityLabel(Text(verbatim: full)).help(full)
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
            trailing().fixedSize()
        }.padding(.vertical, CitoTokens.Spacing.tiny)
        .contentShape(Rectangle())
    }

    private var showHubInContext: Bool { store.query.hub.isEmpty && hubs.count > 1 }

    private func candidateTitle(_ candidate: DirectoryCandidate) -> String {
        let title = singleLineDisplayText(candidate.title)
        return title.isEmpty ? singleLineDisplayText(candidate.harness_label) : title
    }

    private func candidateContext(_ candidate: DirectoryCandidate) -> [String] {
        [location(repo: candidate.repo, branch: candidate.branch, cwd: candidate.cwd), showHubInContext ? candidate.hub : ""]
    }

    private func location(repo: String, branch: String, cwd: String) -> String {
        let repo = singleLineDisplayText(repo), branch = singleLineDisplayText(branch)
        return repo.isEmpty ? compactHomePath(singleLineDisplayText(cwd)) : repo + (branch.isEmpty ? "" : "/" + branch)
    }

    private func shortID(_ raw: String) -> String {
        let id = singleLineDisplayText(raw)
        return id.isEmpty ? "" : "#\(id.prefix(8))"
    }

    private func contextParts(_ values: [String], excluding title: String) -> [String] {
        var seen = Set(["", title.lowercased()])
        return values.map(singleLineDisplayText).filter { seen.insert($0.lowercased()).inserted }
    }

    private func reloadCopyKey(_ candidate: DirectoryCandidate) -> CopyFeedbackKey {
        // The feedback is for copying this command, not a fabricated candidate address.
        .init(endpoint: .hub(candidate.hub), action: .field(candidate.reload_command ?? ""))
    }

}

@MainActor
private struct DirectoryReloadButton: View {
    let command: String
    let key: CopyFeedbackKey
    @ObservedObject var feedback: CopyFeedback
    let copy: (String) -> Bool

    var body: some View {
        let result = feedback.result(for: key)
        Button {
            feedback.perform(key) { copy(command) }
        } label: {
            Label(result == .copied ? "Copied" : "Reload", systemImage: result == .copied ? "checkmark" : "doc.on.doc")
                .foregroundStyle(CitoTokens.foreground(.accent))
        }
        .buttonStyle(.borderless).controlSize(.small)
        .accessibilityLabel(result == .copied ? "Copied" : "Copy reload command: \(singleLineDisplayText(command))")
        .help(result == .failed ? "Could not copy. Inspect the session to select the command." : "Reload Needed · \(command)")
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
    var directoryRowKey: OpaqueString { .init(wrappedValue: routeID) }
}

private extension DirectoryCandidate {
    var directoryRowKey: WorkspaceStore.DirectorySelection {
        .candidate(hub: hub, harness: harness, session: .init(wrappedValue: session_id))
    }
}
