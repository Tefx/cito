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
    @FocusState private var searches: Bool
    @FocusState private var resultsFocused: Bool
    @State private var inspecting = false
    @State private var coverageExpanded = false
    @State private var composerFocusRequest: UUID?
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
                let compact = geometry.size.width < 500
                let short = geometry.size.height < 330
                let compactActions = short && !split && !drilledIn
                if short {
                    // Let search, filters and notices scroll before they can push the dock out of the window.
                    let chrome = VStack(spacing: 0) {
                        topContent(drilledIn: drilledIn, compact: compact, short: true)
                        if active && compactActions { footer(split: split, drilledIn: drilledIn) }
                    }
                    let cap = geometry.size.height / 3
                    ViewThatFits(in: .vertical) {
                        chrome.fixedSize(horizontal: false, vertical: true)
                        ScrollView { chrome }.frame(height: cap)
                    }.frame(maxHeight: cap, alignment: .top).clipped()
                } else {
                    topContent(drilledIn: drilledIn, compact: compact, short: false)
                }
                if active {
                    HStack(spacing: 0) {
                        if split {
                            results.frame(width: floor((geometry.size.width - 1) * 0.52))
                            Divider()
                        }
                        // Keep the dock at the same view identity when resizing or drilling in.
                        VStack(spacing: 0) {
                            if drilledIn {
                                Button(action: back) { Label("Back to Results", systemImage: "chevron.left") }
                                    .buttonStyle(CitoGhostActionStyle())
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .padding([.top, .horizontal], CitoTokens.Spacing.small)
                            }
                            if split || drilledIn { inspector }
                            else { results }
                            if !compactActions { footer(split: split, drilledIn: drilledIn) }
                            if let draft = store.draft, draft.pin.reply == nil {
                                Divider()
                                QuickSearchComposer(store: store, app: app, draft: draft,
                                    browsingAway: !isViewingRecipient(draft), windowHeight: geometry.size.height,
                                    focusRequest: composerFocusRequest, onEscape: { escape(split: split) })
                            }
                        }.frame(maxWidth: .infinity, maxHeight: .infinity)
                    }
                } else {
                    CitoPlaceholder("Activate Directory to search.")
                }
            }
            .onExitCommand { escape(split: split) }
            .onAppear { installEscape { escape(split: split) } }
            .onChange(of: split) { value in installEscape { escape(split: value) } }
            .onDisappear { installEscape(nil) }
        }
        .background(Color(nsColor: CitoPalette.canvas))
        .defaultFocus($searches, true)
        .onAppear { searches = true }
        .onChange(of: store.searchFocusRevision) { _ in inspecting = false; searches = true }
        .onChange(of: store.draft?.pin.editor) { editor in
            if editor != nil, store.draft?.pin.reply == nil { composerFocusRequest = UUID() }
            else { composerFocusRequest = nil }
        }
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

    private func topContent(drilledIn: Bool, compact: Bool, short: Bool) -> some View {
        VStack(spacing: 0) {
            if !drilledIn {
                header(compact: compact, short: short)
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
                    strayRename(rename, compact: compact)
                }
            }
        }
    }

    private func header(compact: Bool, short: Bool) -> some View {
        VStack(alignment: .leading, spacing: short ? CitoTokens.Spacing.tiny : CitoTokens.Spacing.small) {
            searchField(short: short)
            VStack(alignment: .leading, spacing: short ? 0 : CitoTokens.Spacing.tiny) {
                if compact {
                    HStack(spacing: CitoTokens.Spacing.small) { scopeFilter; Spacer(minLength: 0); counts }
                    filterMenus
                } else {
                    HStack(spacing: CitoTokens.Spacing.small) { scopeFilter; filterMenus; counts }
                }
            }.controlSize(.small).disabled(!active)
            if active, let coverage = store.directoryCoverage, let notice = coverage.notice {
                coverageDisclosure(coverage, notice: notice)
            }
        }.padding(.horizontal, CitoTokens.Spacing.medium)
            .padding(.vertical, short ? CitoTokens.Spacing.tiny : CitoTokens.Spacing.medium)
    }

    private func searchField(short: Bool) -> some View {
        let shape = RoundedRectangle(cornerRadius: CitoTokens.Radius.card)
        return HStack(spacing: CitoTokens.Spacing.small) {
            Image(systemName: "magnifyingglass").accessibilityHidden(true)
            TextField("Search Directory", text: Binding(get: { active ? store.query.text.wrappedValue : "" }, set: { text in
                change { $0.text = .init(wrappedValue: text) }
            }), prompt: Text("Search Directory").foregroundColor(CitoTokens.foreground(.muted)))
            .textFieldStyle(.plain).foregroundStyle(.primary)
            .focused($searches)
            .onSubmit(copyOrInspect)
            if store.queryPending && active { ProgressView().controlSize(.small).accessibilityLabel("Searching") }
            Text("⌘K").font(CitoTokens.tabular()).accessibilityHidden(true)
        }
        .font(CitoTokens.body).foregroundStyle(CitoTokens.foreground(.muted))
        .padding(.horizontal, CitoTokens.Spacing.medium).frame(height: short ? 28 : 34)
        .background(Color(nsColor: CitoPalette.card), in: shape)
        .overlay { shape.strokeBorder(CitoTokens.border(searches ? .accent : .muted)).allowsHitTesting(false) }
    }

    private var scopeFilter: some View {
        Picker("Scope", selection: Binding(get: { store.query.scope }, set: { scope in change { $0.scope = scope } })) {
            Text("All").tag(DirectoryScopeFilter.all)
            Text("Mine").tag(DirectoryScopeFilter.mine)
        }.pickerStyle(.segmented).labelsHidden().frame(width: 90)
    }

    private var filterMenus: some View {
        HStack(spacing: CitoTokens.Spacing.tiny) {
            typeMenu
            deviceMenu
            QuickSearchHubMenu(hubs: hubs, selected: store.query.hub, alwaysVisible: true) { hub in change { $0.hub = hub } }
            Spacer(minLength: 0)
        }
    }

    private var counts: some View {
        Text(verbatim: summary).font(CitoTokens.tabular()).foregroundStyle(CitoTokens.foreground(.muted))
            .fixedSize().help(countDetail)
    }

    private func coverageDisclosure(_ coverage: DirectoryFrame.Page.Coverage, notice: String) -> some View {
        CitoDisclosureRow(isExpanded: $coverageExpanded) {
            ScrollView {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                    Text(verbatim: notice)
                    ForEach(Array(store.directoryRecoveries.enumerated()), id: \.offset) { _, recovery in
                        Button(recovery.title) { store.recoverDirectory(recovery) }
                            .disabled(app.draftEditFenceActive)
                    }
                    ForEach(coverage.details.indices, id: \.self) { index in
                        Text(verbatim: singleLineDisplayText(coverage.details[index])).textSelection(.enabled)
                    }
                    if !store.visiblePeers.isEmpty || !candidates.isEmpty { Button("Retry", action: store.refresh) }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 72).font(CitoTokens.secondary)
        } label: {
            Label("Directory coverage", systemImage: "exclamationmark.triangle")
                .font(CitoTokens.secondary.weight(.medium)).foregroundStyle(CitoTokens.foreground(.warning))
                .help(notice)
        }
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
            if store.showsDeviceFilter {
                ForEach(store.deviceIDs, id: \.self) { id in deviceChoice(deviceName(id), filter: .device(id)) }
            }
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
            if store.visiblePeers.isEmpty && candidates.isEmpty {
                if store.queryPending {
                    CitoPlaceholder("Searching…")
                } else {
                    ScrollView { emptyState.padding(CitoTokens.Spacing.medium) }
                        .frame(maxHeight: .infinity)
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
            .scrollContentBackground(.hidden)
            .clipped()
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
        Text(title).font(CitoTokens.secondary.weight(.semibold)).foregroundStyle(CitoTokens.foreground(.muted))
            .accessibilityAddTraits(.isHeader)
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

    private func strayRename(_ rename: QuickSearchInspector.Rename, compact: Bool) -> some View {
        let layout = compact ? AnyLayout(VStackLayout(alignment: .leading)) : AnyLayout(HStackLayout())
        let destination = store.visiblePeers.first(where: rename.owns)
        return layout {
            Text("Rename draft for \(displayTitle(rename.peer))")
                .lineLimit(1).help(displayTitle(rename.peer))
                .frame(maxWidth: .infinity, alignment: .leading)
            HStack(spacing: CitoTokens.Spacing.small) {
                Button("Return to Session") {
                    if let destination { store.selectDirectory(peerID(destination)); inspecting = true }
                }.disabled(destination == nil)
                Button("Cancel Rename", action: cancelRename)
                    .disabled(app.draftEditFenceActive || rename.request.map(app.isPending) == true)
            }.fixedSize()
        }.font(CitoTokens.secondary).controlSize(.small).padding(CitoTokens.Spacing.small)
    }

    @ViewBuilder private func footer(split: Bool, drilledIn: Bool) -> some View {
        let peer = ((!split && !drilledIn) || (split && !hasSelection)) ? actionablePeer : nil
        if (!split && !drilledIn && hasSelection) || peer.map(store.canMessage) == true {
            HStack(spacing: CitoTokens.Spacing.small) {
                if !split && hasSelection {
                    Button("Inspect…", action: inspectSelection).keyboardShortcut("i", modifiers: .command)
                }
                if !split, let candidate = selectedCandidate, canListen(candidate) {
                    Button("Listen and Compose") { compose(candidate) }.keyboardShortcut(.return, modifiers: .shift)
                }
                Spacer(minLength: 0)
                if let peer, store.canMessage(peer) {
                    Button("Message…") { compose(to: peer) }.keyboardShortcut(.return, modifiers: .shift)
                }
            }.buttonStyle(CitoGhostActionStyle()).controlSize(.small)
                .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
        }
    }

    private var summary: String {
        guard let page = store.directory else { return "" }
        let allDevices = store.selectedDeviceFilter == .all
        let local = allDevices ? page.local_candidate_total ?? candidates.count : 0
        let network = (allDevices ? page.online_count : nil).map { "\($0) online" } ?? "\(store.visiblePeers.count) shown"
        return "\(network) · \(local) local"
    }

    private var countDetail: String {
        let shown = store.visiblePeers.count
        let matches = store.directory?.matched_count.map { "\(shown) shown of \($0) matched" } ?? "\(shown) shown"
        return [summary, matches].filter { !$0.isEmpty }.joined(separator: " · ")
    }

    private func isViewingRecipient(_ draft: ComposerAttempts.Draft) -> Bool {
        guard let peer = selectedPeer, peer.hub == draft.pin.authority.hub else { return false }
        return draft.pin.target.utf8.elementsEqual(peer.routeID.utf8)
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
        if store.openComposer(hub: hub, target: peer.routeID, display: peer.directoryCopyAddress) {
            composerFocusRequest = UUID()
        } else {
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
            if !peer.directoryCopyAddress.isEmpty {
                Button("Copy") {
                    if selectResult(peerID(peer)), !copyAddress(peer) { inspectSelection() }
                }.buttonStyle(CitoGhostActionStyle()).disabled(store.queryPending)
                    .accessibilityLabel("Copy Address").help("Copy Address")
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
            CitoCard(header: {
                HStack(spacing: CitoTokens.Spacing.small) {
                    entityIcon(title: title, harness: candidate.harness, size: 32)
                    Text(verbatim: title).font(CitoTokens.title).textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }) {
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
                        Button("Listen") { listen(candidate) }.buttonStyle(CitoGhostActionStyle())
                            .disabled(!canListen(candidate))
                    } trailing: {
                        Button("Listen and Compose") { compose(candidate) }
                            .buttonStyle(CitoPrimaryActionStyle()).keyboardShortcut(.return, modifiers: .shift)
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
        let suffix = shortID(id)
        let parts = contextParts(contexts, excluding: title).filter { $0 != suffix }
        let context = parts.joined(separator: " · ")
        let full = [context, suffix].filter { !$0.isEmpty }.joined(separator: " · ")
        return HStack(spacing: CitoTokens.Spacing.small) {
            entityIcon(title: title, harness: harness, size: 20)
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
        }.frame(minHeight: 38)
        .contentShape(Rectangle())
        .overlay(alignment: .bottom) {
            Rectangle().fill(Color(nsColor: CitoPalette.hairline)).frame(height: 1)
                .padding(.leading, 20 + CitoTokens.Spacing.small).allowsHitTesting(false).accessibilityHidden(true)
        }
        .listRowSeparator(.hidden)
        .listRowBackground(Color.clear)
    }

    private func entityIcon(title: String, harness: String, size: CGFloat) -> CitoEntityIcon {
        let meta = app.menu.harnesses.first { $0.id == harness }
        return CitoEntityIcon(iconPath: meta?.icon_path, title: title, tint: meta?.tint,
                              systemImage: meta?.sf_symbol, size: size)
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
            Label(result == .copied ? "Copied" : "/reload", systemImage: result == .copied ? "checkmark" : "doc.on.doc")
                .font(CitoTokens.opaqueValue).foregroundStyle(CitoTokens.foreground(.warning))
                .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
                .background(CitoTokens.background(.warning), in: Capsule())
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
