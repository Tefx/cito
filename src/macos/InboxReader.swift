import SwiftUI

struct InboxActivityExcerpt: View {
    let source: OpaqueString
    @State private var excerpt = ActivityExcerpt()
    @State private var display = ""

    var body: some View {
        Text(verbatim: display).lineLimit(2)
            .onAppear { display = excerpt.display(source.wrappedValue) }
            .onChange(of: source) { value in display = excerpt.display(value.wrappedValue) }
    }
}

@MainActor
struct InboxReader: View {
    @ObservedObject var store: WorkspaceStore
    @ObservedObject var app: AppStore
    @ObservedObject var copyFeedback: CopyFeedback
    let item: ActivityItem
    let reply: () -> Void
    @Binding var details: Bool
    @State private var measuredChromeHeight: CGFloat?

    private var source: String { store.selectedMessageBody ?? item.message }
    private var preview: Bool { item.message_truncated == true && store.selectedMessageBody == nil }
    private var hasSnapshot: Bool { store.hasActivitySnapshot }
    private var canAct: Bool { !store.queryPending && store.selectedActivity == WorkspaceStore.ActivityRowID(item) }
    private var canCopy: Bool { store.canCopyMessage(item) }
    private var copyResult: CopyFeedback.Result? {
        guard store.readerFailure == nil, !store.copyingOriginal else { return nil }
        let key: CopyFeedbackKey = WorkspaceStore.messageCopyKey(.init(item))
        return copyFeedback.result(for: key)
    }
    private func copyRaw() { store.copyMessage(item) }
    private var replyDraft: ComposerAttempts.Draft? {
        guard let draft = store.draft, draft.pin.reply == item.activityIdentity else { return nil }
        return draft
    }

    var body: some View {
        let eagerTarget = store.eagerBodyTarget(for: item)
        GeometryReader { geometry in
            let spacing = CitoTokens.Spacing.tiny
            // Short windows scroll the reader as a unit instead of squeezing its actions and text
            // into separate slivers. The native text view stays mounted across height changes.
            ScrollView {
                VStack(alignment: .leading, spacing: spacing) {
                    chrome.onGeometryChange(for: CGFloat.self) { $0.size.height } action: { measuredChromeHeight = $0 }
                    document.frame(height: max(112, geometry.size.height - (measuredChromeHeight ?? 0) - spacing))
                }
            }
        }
        .padding(CitoTokens.Spacing.medium)
        .background(Color(nsColor: CitoPalette.canvas))
        .onAppear { store.loadVisibleMessageBody(eagerTarget) }
        .onChange(of: eagerTarget) { store.loadVisibleMessageBody($0) }
    }

    private var chrome: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
            header
            actions.controlSize(.small)
            if let failure = store.readerFailure {
                let retry = failure.action == .loadOriginal
                    ? CitoBanner.Action(title: "Retry Load Original") { store.loadMessageBody(item) }
                    : CitoBanner.Action(title: "Retry Copy", perform: copyRaw)
                CitoBanner(tone: .warning, message: failure.message, secondary: canAct && hasSnapshot ? retry : nil)
            } else if copyResult == .failed {
                Text(preview ? "Could not write to the clipboard. Copy again or load the original to select it manually."
                     : "Could not copy. Select the original text in Details to copy it manually.")
                    .font(CitoTokens.meta).foregroundStyle(NativeSurfaceTokens.secondary)
            }
            if let reason = item.activityHeldReason { heldNotice(reason) }
        }
    }

    private var document: some View {
        Group {
            if details {
                detailView
            } else {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                    if preview {
                        Text("Message preview").font(CitoTokens.meta.weight(.semibold))
                            .foregroundStyle(NativeSurfaceTokens.secondary)
                    }
                    SelectableAttributedText(source: source, truncated: preview, canCopyRaw: canCopy, onCopyRaw: copyRaw)
                        .frame(maxWidth: CitoTokens.readingMeasure, maxHeight: .infinity, alignment: .leading)
                }
            }
        }
        .padding(CitoTokens.Spacing.small)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Color(nsColor: CitoPalette.card), in: RoundedRectangle(cornerRadius: CitoTokens.Radius.editorial))
    }

    private func heldNotice(_ reason: String) -> some View {
        let shape = RoundedRectangle(cornerRadius: CitoTokens.Radius.card)
        let guidance = "Check the destination before requesting a resend."
        let message = "Held: \(reason)"
        return HStack(spacing: CitoTokens.Spacing.small) {
            Label { Text(verbatim: message).fixedSize(horizontal: false, vertical: true) } icon: {
                Image(systemName: "exclamationmark.triangle").accessibilityHidden(true)
            }
            Spacer(minLength: 0)
            if !details && canAct {
                Button("Check Destination") { details = true }
                    .buttonStyle(CitoGhostActionStyle(tone: .warning)).fixedSize()
            }
        }
        .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.warning))
        .padding(CitoTokens.Spacing.small)
        .background(CitoTokens.background(.warning), in: shape)
        .overlay { shape.strokeBorder(CitoTokens.border(.warning)).allowsHitTesting(false) }
        .help(guidance)
        .contextMenu { Button("Copy Message") { copyToPasteboard("\(message). \(guidance)") } }
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
            let route = "\(singleLineDisplayText(item.readerSender)) → \(singleLineDisplayText(item.readerDestination))"
            Text(verbatim: route).font(CitoTokens.title).lineLimit(2).help(route)
                .accessibilityAddTraits(.isHeader)
            let context = [item.hub, item.from_host_name, activityDateLabel(item.created_at)]
                .map(singleLineDisplayText).filter { !$0.isEmpty }.joined(separator: " · ")
            metadataLine(context)
            if let parent = item.reply_preview, !parent.isEmpty {
                metadataLine("↩ In reply to: \(singleLineDisplayText(parent))")
            } else if item.in_reply_to != nil {
                metadataLine("↩ In reply to an earlier message")
            }
        }
    }

    private func metadataLine(_ value: String) -> some View {
        Text(verbatim: value).font(CitoTokens.tabular(CitoTokens.secondary))
            .foregroundStyle(NativeSurfaceTokens.secondary).lineLimit(1).help(value)
    }

    private var actions: some View {
        CitoActionBar(leading: {
            HStack(spacing: CitoTokens.Spacing.tiny) {
                if item.isUnreadHuman {
                    if store.markReadPending(item) {
                        ProgressView().controlSize(.small).accessibilityLabel("Marking message read")
                    } else {
                        Button("Mark Read") { store.markRead(item) }
                            .disabled(!store.canMarkRead(item))
                            .help(store.isRemoving(item) ? "Removing this message…" : "Mark this message read")
                    }
                }
                if store.loadingOriginal {
                    ProgressView().controlSize(.small).accessibilityLabel("Loading original")
                }
                if store.copyingOriginal {
                    ProgressView().controlSize(.small).accessibilityLabel("Copying original")
                } else if copyResult == .copied {
                    Image(systemName: "checkmark").foregroundStyle(CitoTokens.foreground(.success))
                        .accessibilityLabel("Copied").help("Copied")
                }
            }
        }, trailing: {
            HStack(spacing: CitoTokens.Spacing.small) {
                CitoOverflowMenu(label: "Message actions") {
                    Button("Copy Raw", action: copyRaw).disabled(!canCopy)
                    Button(details ? "Back to Message" : "Details…") { details.toggle() }
                        .disabled(!details && !canAct)
                    if preview {
                        Button("Load Original") { store.loadMessageBody(item) }.disabled(!canAct || !hasSnapshot || store.loadingOriginal)
                    }
                    Divider()
                    Button("Remove…", role: .destructive) { store.removeMessage(item) }.disabled(!store.canRemove(item))
                }.help("Message actions")
                if item.isIncomingHuman && replyDraft == nil {
                    Button("Reply", action: reply).buttonStyle(CitoPrimaryActionStyle())
                        .keyboardShortcut(.return, modifiers: .shift)
                        .disabled(!canAct || !store.canReply(item))
                        .help(item.replyUnavailable ? "The sender is not available for replies." : "Reply to this message")
                }
            }
        })
    }

    private var detailView: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 4) {
                metadata("Hub", item.hub)
                metadata("Signal ID", item.signal_id)
                if let seq = item.seq { metadata("Sequence", String(seq)) }
                metadata("From", item.from_scoped_id ?? item.readerSender)
                let destination = item.target_display_address.flatMap { $0.isEmpty ? nil : $0 }
                    ?? item.target_scoped_id ?? item.readerDestination
                metadata("To", destination)
                if let id = item.target_scoped_id, !id.isEmpty, !id.utf8.elementsEqual(destination.utf8) {
                    metadata("Target ID", id)
                }
                if !item.from_host_name.isEmpty { metadata("From device", item.from_host_name) }
                metadata("Time", item.created_at)
                if let parent = item.in_reply_to { metadata("Parent", parent.wrappedValue) }
                if let reason = item.activityHeldReason { metadata("Held", reason) }
                Divider()
                Text(preview ? "Message preview" : "Original").font(.headline)
                Text(verbatim: source).font(.system(.body, design: .monospaced))
            }
            .textSelection(.enabled)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func metadata(_ label: String, _ value: String) -> some View {
        Text(verbatim: "\(label): \(singleLineDisplayText(value))")
    }
}
