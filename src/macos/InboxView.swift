import SwiftUI

@MainActor
struct InboxView: View {
    @ObservedObject var store: WorkspaceStore
    @ObservedObject var app: AppStore
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @State private var reading = false
    @State private var detailsRow: WorkspaceStore.ActivityRowID?
    @State private var dismissedReview: UUID?
    @FocusState private var listFocused: Bool

    private var active: Bool { store.isOpen && store.query.mode == .activity }
    private var selection: Binding<WorkspaceStore.ActivityRowID?> {
        Binding(get: { store.selectedActivity }, set: { id in
            if id != store.selectedActivity { detailsRow = nil }
            store.selectActivity(id)
        })
    }
    private var selected: ActivityItem? {
        store.activityRows.first { WorkspaceStore.ActivityRowID($0) == store.selectedActivity }
    }

    var body: some View {
        GeometryReader { geometry in
            let split = geometry.size.width >= 720
            let drilledIn = active && !split && reading && selected != nil
            let review = store.approvalReview.flatMap { $0.id == dismissedReview ? nil : $0 }
            Group {
                if active, let review {
                    ApprovalsView(app: app, hub: "", heightLimit: geometry.size.height, review: review.approval) {
                        dismissedReview = review.id
                        backToActivity()
                    }.id(review.id)
                } else {
                    activityContent(split: split, drilledIn: drilledIn, size: geometry.size)
                }
            }
            .onExitCommand {
                if active, let review { dismissedReview = review.id; backToActivity() }
                else if drilledIn { backToActivity() }
            }
        }
        .background(NativeSurfaceTokens.background(reduceTransparency: reduceTransparency))
        .onChange(of: store.query) { _ in reading = false; detailsRow = nil }
        .onChange(of: active) { if !$0 { reading = false; detailsRow = nil } }
        .onChange(of: store.selectedActivity) { if $0 == nil { reading = false; detailsRow = nil } }
    }

    private func activityContent(split: Bool, drilledIn: Bool, size: CGSize) -> some View {
        VStack(spacing: 0) {
            if !drilledIn {
                toolbar.padding(CitoTokens.Spacing.small)
                Divider()
            }
            if active {
                if !drilledIn {
                    ApprovalsView(app: app, hub: store.query.hub, heightLimit: min(244, size.height * 0.42))
                }
                SendAdvisory(store: store)
                if let error = store.error {
                    CitoBanner(tone: .warning, message: singleLineDisplayText(error),
                               secondary: .init(title: "Refresh", perform: store.refresh))
                }
                if split {
                    HStack(spacing: 0) {
                        activityList(compact: false).frame(width: floor(size.width * 0.38))
                        Divider()
                        VStack(spacing: 0) {
                            if let selected { reader(selected) }
                            else { CitoPlaceholder("Select a message to read it.") }
                            replyComposer(away: store.draft?.pin.reply != selected?.activityIdentity, height: size.height)
                        }
                    }
                } else {
                    if drilledIn, let selected {
                        Button(action: backToActivity) { Label("Back to Activity", systemImage: "chevron.left") }
                            .frame(maxWidth: .infinity, alignment: .leading).padding(CitoTokens.Spacing.tiny)
                        reader(selected)
                    } else {
                        activityList(compact: true)
                    }
                    replyComposer(away: !drilledIn || store.draft?.pin.reply != selected?.activityIdentity, height: size.height)
                }
            } else {
                CitoPlaceholder("Activate Inbox to review Activity.")
            }
        }
    }

    private func backToActivity() {
        reading = false
        listFocused = true
    }

    @ViewBuilder private func replyComposer(away: Bool, height: CGFloat) -> some View {
        if let draft = store.draft, draft.pin.reply != nil {
            Divider()
            QuickSearchComposer(store: store, app: app, draft: draft, browsingAway: away, windowHeight: height,
                                onEscape: store.requestComposerDismissal)
        }
    }

    private var toolbar: some View {
        VStack(spacing: CitoTokens.Spacing.tiny) {
            ViewThatFits(in: .horizontal) {
                HStack { activityFilter; hubAndBulk; Spacer(minLength: 0); unreadCount }.fixedSize(horizontal: true, vertical: false)
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                    activityFilter
                    HStack { hubAndBulk; Spacer(minLength: 0) }
                    unreadCount
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
            CitoSearchField(title: "Search Activity", text: Binding(get: { active ? store.query.text.wrappedValue : "" }, set: { text in
                change { $0.text = .init(wrappedValue: text) }
            })).disabled(!active)
        }
    }

    private var activityFilter: some View {
        Picker("Activity filter", selection: Binding(get: { store.query.filter }, set: { filter in change { $0.filter = filter } })) {
            ForEach(ActivityFilter.allCases, id: \.self) { Text($0.title).tag($0) }
        }.pickerStyle(.segmented).labelsHidden().controlSize(.small).disabled(!active)
    }

    private var hubAndBulk: some View {
        HStack(spacing: CitoTokens.Spacing.tiny) {
            QuickSearchHubMenu(hubs: app.hubs.filter(\.enabled), selected: store.query.hub) { hub in change { $0.hub = hub } }
            let mark = active ? store.bulkReview(.markRead) : nil
            let clear = active ? store.bulkReview(.clearHistory) : nil
            if store.bulkPending { ProgressView().controlSize(.small).accessibilityLabel("Activity action pending") }
            CitoOverflowMenu(label: "Activity bulk actions") {
                Button("Mark All Read…") { if let mark { store.confirmBulk(mark) } }.disabled(mark == nil)
                Divider()
                Button("Clear History…", role: .destructive) { if let clear { store.confirmBulk(clear) } }.disabled(clear == nil)
            }
            .disabled(mark == nil && clear == nil)
            .help(mark == nil && clear == nil ? "No protected bulk action is available for this view." : "Activity bulk actions")
        }.controlSize(.small).disabled(!active)
    }

    private var unreadCount: some View {
        Text(verbatim: store.unreadSummary).font(CitoTokens.tabular()).foregroundStyle(NativeSurfaceTokens.secondary)
            .fixedSize(horizontal: false, vertical: true)
    }

    private var hasFilters: Bool {
        !store.query.hub.isEmpty || !store.query.text.wrappedValue.trimmedWhitespace.isEmpty || store.query.filter == .unread
    }

    private var emptyActivity: some View {
        ScrollView {
            if store.queryPending {
                ProgressView("Loading Activity…").frame(maxWidth: .infinity).padding(CitoTokens.Spacing.medium)
            } else if store.activity == nil || store.error != nil {
                CitoEmptyState(icon: "tray", title: "Activity unavailable", description: "Refresh to check for messages.",
                               action: store.error == nil ? .init(title: "Refresh", perform: store.refresh) : nil)
            } else if hasFilters {
                CitoEmptyState(icon: "magnifyingglass", title: "No matching messages", description: "Change the search or reset the filters.",
                               action: .init(title: "Reset Filters", perform: {
                                   change { $0.hub = ""; $0.text = .init(wrappedValue: ""); $0.filter = .me }
                               }))
            } else {
                CitoEmptyState(icon: "tray", title: "Inbox is empty", description: "Messages will appear here as they arrive.")
            }
        }
    }

    private func activityList(compact: Bool) -> some View {
        VStack(spacing: 0) {
            if store.activityRows.isEmpty {
                emptyActivity
            } else {
                List(selection: selection) {
                    ForEach(store.activityRows, id: \.inboxRowID) { item in
                        activityRow(item)
                            .background {
                                if listFocused && selected?.inboxRowID == item.inboxRowID {
                                    KeyboardRowMenu { store.activityMenu(for: item).map { keyboardCommands($0, compact: compact) } ?? [] }
                                }
                            }
                            .tag(item.inboxRowID)
                    }
                }.listStyle(.plain).focused($listFocused)
                    .onAppear {
                        // Only a mounted split list has a visible reader on first load.
                        if !compact, store.selectedActivity == nil, let first = store.activityRows.first {
                            selection.wrappedValue = first.inboxRowID
                        }
                    }
                    .contextMenu(forSelectionType: WorkspaceStore.ActivityRowID.self) { items in
                        if items.count == 1, let item = store.activityRows.first(where: { items.contains($0.inboxRowID) }),
                           let menu = store.activityMenu(for: item) {
                            ForEach(menu.commands, id: \.action) { command in
                                if command.action == .remove { Divider() }
                                Button(command.action.title, role: command.action == .remove ? .destructive : nil) {
                                    perform(menu, command.action, compact: compact)
                                }.disabled(!command.enabled)
                            }
                        }
                    } primaryAction: { items in
                        guard compact, !store.queryPending, items.count == 1, let id = items.first else { return }
                        selection.wrappedValue = id
                        reading = true
                    }
                    .onDeleteCommand(perform: selected.flatMap { row in
                        store.canRemove(row) ? { store.removeMessage(row) } : nil
                    })
            }
            if let page = store.activity {
                Divider()
                HStack(spacing: CitoTokens.Spacing.tiny) {
                    let offset = page.activity_offset ?? 0
                    let count = store.activityRows.count
                    if let total = page.activity_total, let end = UInt64(exactly: total), count > 0,
                       offset < end, UInt64(count) <= end - offset, offset > 0 || page.activity_next_offset != nil {
                        Text("\(offset + 1)–\(offset + UInt64(count)) of \(total)")
                    } else {
                        Text("\(page.activity_total ?? count) messages")
                    }
                    Spacer(minLength: 2)
                    if store.queryPending { ProgressView().controlSize(.small).accessibilityLabel("Loading Activity") }
                    if compact, selected != nil {
                        Button("Open Message") { reading = true }.disabled(store.queryPending)
                            .keyboardShortcut(listFocused ? .init(.return, modifiers: []) : nil)
                    }
                    if offset > 0 || page.activity_next_offset != nil {
                        Button("First", action: store.refresh).disabled(offset == 0 || store.queryPending)
                        Button("Next") { store.moveActivityPage(forward: true) }
                            .disabled(store.queryPending || page.activity_snapshot?.isEmpty != false || (page.activity_next_offset ?? 0) <= offset)
                    }
                }.font(CitoTokens.tabular()).controlSize(.small).padding(CitoTokens.Spacing.tiny)
            }
        }
    }

    private func activityRow(_ item: ActivityItem) -> some View {
        let sender = singleLineDisplayText(item.readerSender)
        let meta = item.outbound == true ? nil : app.menu.harnesses.first { $0.id == item.from_harness }
        let showHub = store.query.hub.isEmpty && (app.hubs.lazy.filter(\.enabled).count > 1 || app.hub(item.hub) == nil)
        let subtitle = [item.readerDestination, showHub ? item.hub : "", activityDateLabel(item.created_at)]
            .map(singleLineDisplayText).filter { !$0.isEmpty }.joined(separator: " · ")
        return HStack(alignment: .top, spacing: CitoTokens.Spacing.small) {
            CitoEntityIcon(iconPath: meta?.icon_path, title: sender, tint: meta?.tint, systemImage: meta?.sf_symbol, size: 20)
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                HStack(spacing: CitoTokens.Spacing.tiny) {
                    if item.unread {
                        Image(systemName: "circle.fill").font(.system(size: 7)).accessibilityLabel("Unread")
                    }
                    Text(verbatim: sender).font(CitoTokens.body.weight(item.unread ? .semibold : .medium)).lineLimit(1).help(sender)
                }
                Text(verbatim: subtitle).font(CitoTokens.tabular()).foregroundStyle(NativeSurfaceTokens.secondary).lineLimit(1).help(subtitle)
                InboxActivityExcerpt(source: .init(wrappedValue: item.message))
                if let reason = item.activityHeldReason {
                    let held = "Held: \(reason)"
                    CitoStatusPill(tone: .warning, text: held).help(held)
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }.padding(.vertical, CitoTokens.Spacing.tiny)
    }

    private func perform(_ menu: WorkspaceStore.ActivityMenu, _ action: WorkspaceStore.ActivityMenuAction, compact: Bool) {
        store.performActivityMenu(menu.target, action: action, onReply: {
            if compact { reading = true }
        }) { id in
            detailsRow = id
            reading = true
        }
    }

    private func keyboardCommands(_ menu: WorkspaceStore.ActivityMenu, compact: Bool) -> [KeyboardRowMenu.Command] {
        menu.commands.map { command in
            .init(title: command.action.title, enabled: command.enabled, separates: command.action == .remove) {
                perform(menu, command.action, compact: compact)
            }
        }
    }

    private func reader(_ item: ActivityItem) -> some View {
        InboxReader(store: store, app: app, copyFeedback: app.copyFeedback, item: item, reply: {
            store.reply(to: item)
        }, details: Binding(get: { detailsRow == item.inboxRowID }, set: { detailsRow = $0 ? item.inboxRowID : nil }))
            .id(item.inboxRowID)
    }

    private func change(_ edit: (inout WorkspaceStore.Query) -> Void) {
        guard active else { return }
        var query = store.query
        edit(&query)
        store.changeQuery(query)
    }

}

private extension ActivityItem {
    var inboxRowID: WorkspaceStore.ActivityRowID { .init(self) }
}
