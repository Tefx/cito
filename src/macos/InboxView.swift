import SwiftUI

@MainActor
struct InboxView: View {
    @ObservedObject var store: WorkspaceStore
    @ObservedObject var app: AppStore
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @State private var reading = false
    @State private var replyError: String?

    private var active: Bool { store.isOpen && store.query.mode == .activity }
    private var selection: Binding<WorkspaceStore.ActivityRowID?> {
        Binding(get: { store.selectedActivity }, set: { id in
            store.selectActivity(id)
            reading = id != nil
        })
    }
    private var selected: ActivityItem? {
        store.activityRows.first { WorkspaceStore.ActivityRowID($0) == store.selectedActivity }
    }

    var body: some View {
        GeometryReader { geometry in
            let split = geometry.size.width >= 720
            let drilledIn = active && !split && reading && selected != nil
            VStack(spacing: 0) {
                if !drilledIn {
                    toolbar.padding(8)
                    Divider()
                }
                if active {
                    if !drilledIn {
                        ApprovalsView(app: app, hub: store.query.hub, selected: store.approvalReview?.approval,
                                      heightLimit: min(220, geometry.size.height * 0.38))
                            .id(store.approvalReview?.id)
                    }
                    SendAdvisory(store: store)
                    if let error = store.error ?? replyError {
                        HStack {
                            Text(verbatim: singleLineDisplayText(error)).textSelection(.enabled)
                            Spacer()
                            if store.error != nil { Button("Refresh", action: store.refresh) }
                        }.padding(6)
                    }
                    if split {
                        HStack(spacing: 0) {
                            activityList.frame(width: floor(geometry.size.width * 0.38))
                            Divider()
                            VStack(spacing: 0) {
                                if let selected { reader(selected) }
                                else { placeholder("Select a message to read it.") }
                                replyComposer(away: store.draft?.pin.reply != selected?.activityIdentity, height: geometry.size.height)
                            }
                        }
                    } else if reading, let selected {
                        Button { reading = false } label: { Label("Back to Activity", systemImage: "chevron.left") }
                            .frame(maxWidth: .infinity, alignment: .leading).padding(6)
                        reader(selected)
                    } else {
                        activityList
                    }
                    if !split {
                        replyComposer(away: !reading || store.draft?.pin.reply != selected?.activityIdentity, height: geometry.size.height)
                    }
                } else {
                    placeholder("Activate Inbox to review Activity.")
                }
            }
            .onExitCommand { if !split { reading = false } }
        }
        .background(NativeSurfaceTokens.background(reduceTransparency: reduceTransparency))
        .onChange(of: store.query) { _ in reading = false; replyError = nil }
        .onChange(of: store.selectedActivity) { _ in replyError = nil }
        .onChange(of: store.approvalReview) { review in if review != nil { reading = false } }
    }

    @ViewBuilder private func replyComposer(away: Bool, height: CGFloat) -> some View {
        if let draft = store.draft, draft.pin.reply != nil {
            Divider()
            QuickSearchComposer(store: store, app: app, draft: draft, browsingAway: away, windowHeight: height,
                                onEscape: store.requestComposerDismissal)
        }
    }

    private var toolbar: some View {
        VStack(spacing: 6) {
            ViewThatFits(in: .horizontal) {
                HStack { filters; unreadCount }.fixedSize(horizontal: true, vertical: false)
                VStack(alignment: .leading, spacing: 5) { filters; unreadCount }
            }.frame(maxWidth: .infinity, alignment: .leading)
            TextField("Search Activity", text: Binding(get: { active ? store.query.text.wrappedValue : "" }, set: { text in
                change { $0.text = .init(wrappedValue: text) }
            }), prompt: Text("Search Activity").foregroundColor(.primary))
                .textFieldStyle(.roundedBorder).searchFieldOutline().disabled(!active)
        }
    }

    private var filters: some View {
        HStack(spacing: 4) {
            Picker("Activity filter", selection: Binding(get: { store.query.filter }, set: { filter in change { $0.filter = filter } })) {
                ForEach(ActivityFilter.allCases, id: \.self) { Text($0.title).tag($0) }
            }.pickerStyle(.segmented).labelsHidden()
            QuickSearchHubMenu(hubs: app.hubs.filter(\.enabled), selected: store.query.hub) { hub in change { $0.hub = hub } }
            let mark = active ? store.bulkReview(.markRead) : nil
            let clear = active ? store.bulkReview(.clearHistory) : nil
            Menu {
                Button("Mark All Read…") { if let mark { store.confirmBulk(mark) } }.disabled(mark == nil)
                Button("Clear History…", role: .destructive) { if let clear { store.confirmBulk(clear) } }.disabled(clear == nil)
            } label: {
                Image(systemName: "ellipsis.circle").accessibilityHidden(true)
            }
            .menuStyle(.borderlessButton)
            .accessibilityLabel("Activity bulk actions")
            .disabled(mark == nil && clear == nil)
            .help(mark == nil && clear == nil ? "No protected bulk action is available for this view." : "Activity bulk actions")
        }.controlSize(.small).disabled(!active)
    }

    private var unreadCount: some View {
        VStack(alignment: .leading, spacing: 2) {
            if let unread = store.unreadCount { Text("\(unread) unread across all Hubs") }
            else { Text("Global unread count unavailable") }
            if !store.query.hub.isEmpty || !store.query.text.wrappedValue.trimmedWhitespace.isEmpty,
               let matching = store.scopedUnreadCount {
                Text("\(matching) unread in this view")
            }
        }.monospacedDigit().font(.caption).foregroundStyle(NativeSurfaceTokens.secondary)
    }

    private var activityList: some View {
        VStack(spacing: 0) {
            if store.activityRows.isEmpty {
                placeholder(store.queryPending ? "Loading Activity…" : "No messages match this view.")
            } else {
                List(selection: selection) {
                    ForEach(store.activityRows, id: \.inboxRowID) { item in
                        VStack(alignment: .leading, spacing: 4) {
                            HStack {
                                if item.unread {
                                    Image(systemName: "circle.fill").font(.system(size: 7))
                                        .accessibilityLabel("Unread")
                                }
                                Text(verbatim: singleLineDisplayText(item.readerSender)).fontWeight(item.unread ? .semibold : .medium).lineLimit(1)
                                Spacer(minLength: 0)
                            }
                            if let reason = item.activityHeldReason {
                                Text(verbatim: "Held: \(reason)").font(.caption.weight(.semibold)).lineLimit(1)
                                    .help(reason).accessibilityLabel("Held").accessibilityValue(reason)
                            }
                            let subtitle = singleLineDisplayText(item.readerDestination) + " · " + singleLineDisplayText(activityDateLabel(item.created_at))
                            Text(verbatim: subtitle).font(.caption).foregroundStyle(NativeSurfaceTokens.secondary).lineLimit(1).help(subtitle)
                            InboxActivityExcerpt(source: .init(wrappedValue: item.message))
                            if store.query.hub.isEmpty && app.hubs.lazy.filter(\.enabled).count > 1 {
                                Text(verbatim: singleLineDisplayText(item.hub)).font(.caption).foregroundStyle(NativeSurfaceTokens.secondary).lineLimit(1)
                            }
                        }.padding(.vertical, 3).tag(item.inboxRowID)
                    }
                }.listStyle(.plain)
                    .onDeleteCommand(perform: selected.flatMap { row in
                        store.canRemove(row) ? { store.removeMessage(row) } : nil
                    })
            }
            if let page = store.activity {
                Divider()
                HStack(spacing: 4) {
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
                    if offset > 0 || page.activity_next_offset != nil {
                        Button("First", action: store.refresh).disabled(offset == 0 || store.queryPending)
                        Button("Next") { store.moveActivityPage(forward: true) }
                            .disabled(store.queryPending || page.activity_snapshot?.isEmpty != false || (page.activity_next_offset ?? 0) <= offset)
                    }
                }.font(.caption).controlSize(.small).padding(6)
            }
        }
    }

    private func reader(_ item: ActivityItem) -> some View {
        InboxReader(store: store, app: app, item: item) {
            store.reply(to: item)
            if store.draft?.pin.reply != item.activityIdentity {
                replyError = "Finish or cancel the pinned draft before replying."
            }
        }.id(item.inboxRowID)
    }

    private func change(_ edit: (inout WorkspaceStore.Query) -> Void) {
        guard active else { return }
        var query = store.query
        edit(&query)
        store.changeQuery(query)
    }

    private func placeholder(_ text: String) -> some View {
        Text(text).foregroundStyle(NativeSurfaceTokens.secondary).frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

private extension ActivityItem {
    var inboxRowID: WorkspaceStore.ActivityRowID { .init(self) }
}
