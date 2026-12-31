import SwiftUI

struct InboxActivityExcerpt: View {
    let source: OpaqueString
    @State private var display: (source: OpaqueString, text: String)?

    var body: some View {
        Text(verbatim: display?.source == source ? display?.text ?? "" : " ").lineLimit(2)
            .task(id: source) {
                guard display?.source != source else { return }
                // Share the store's prefill cache, including on cold mounts where
                // prefill may not yet have finished or an entry may have been evicted.
                let work = Task.detached(priority: .utility) {
                    guard !Task.isCancelled else { return "" }
                    var excerpt = ActivityExcerpt()
                    return excerpt.display(source.wrappedValue)
                }
                let text = await withTaskCancellationHandler { await work.value } onCancel: { work.cancel() }
                if !Task.isCancelled { display = (source, text) }
            }
    }
}

@MainActor
struct InboxReader: View {
    @ObservedObject var store: WorkspaceStore
    @ObservedObject var app: AppStore
    @ObservedObject var copyFeedback: CopyFeedback
    let item: ActivityItem
    let compose: (WorkspaceStore.ActivityMenuAction) -> Void
    @Binding var details: Bool

    private var source: String { store.selectedMessageBody ?? item.message }
    private var senderLocation: (label: String, value: String)? { store.senderLocation(for: item) }
    private var preview: Bool { item.message_truncated == true && store.selectedMessageBody == nil }
    private var hasSnapshot: Bool { store.hasActivitySnapshot }
    private var canAct: Bool { !store.queryPending && store.selectedActivity == ActivityRowID(item) }
    private var canCopy: Bool { store.canCopyMessage(item) }
    private var copyResult: CopyFeedback.Result? {
        guard store.readerFailure == nil, !store.copyingOriginal else { return nil }
        let key: CopyFeedbackKey = WorkspaceStore.messageCopyKey(.init(item))
        return copyFeedback.result(for: key)
    }
    private func copyRaw() { store.copyMessage(item) }
    private var editingMessage: Bool { store.draft?.pin.origin.belongs(to: ActivityRowID(item)) == true }

    var body: some View {
        let eagerTarget = store.eagerBodyTarget(for: item)
        GeometryReader { geometry in
            // Short windows scroll the reader as a unit, including the minimum document area.
            ScrollView {
                InboxReaderLayout(viewportHeight: geometry.size.height) {
                    chrome.frame(maxWidth: .infinity, alignment: .leading)
                    document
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
            if let explanation = store.followUpExplanation(for: item) {
                Text(verbatim: explanation).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let failure = store.readerFailure {
                let retry = failure.action == .loadOriginal
                    ? CitoBanner.Action(title: "Retry Load Original") { store.loadMessageBody(item) }
                    : CitoBanner.Action(title: "Retry Copy", perform: copyRaw)
                CitoBanner(tone: .warning, message: failure.message, secondary: canAct && hasSnapshot ? retry : nil)
            } else if copyResult == .failed {
                Text(preview ? "Could not write to the clipboard. Copy again or load the original to select it manually."
                     : "Could not copy. Select the original text in Details to copy it manually.")
                    .font(CitoTokens.meta).foregroundStyle(CitoTokens.foreground(.muted))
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
                            .foregroundStyle(CitoTokens.foreground(.muted))
                    }
                    SelectableAttributedText(source: source, truncated: preview, target: .init(item),
                                             canCopyRaw: canCopy, onCopyRaw: copyRaw)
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
        let guidance = "Check the destination before asking to resend. Replying sends a new message."
        let message = "Original delivery held: \(reason)"
        return HStack(spacing: CitoTokens.Spacing.small) {
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                Label { Text(verbatim: message) } icon: {
                    Image(systemName: "exclamationmark.triangle").accessibilityHidden(true)
                }
                .font(CitoTokens.secondary.weight(.semibold)).foregroundStyle(CitoTokens.foreground(.warning))
                Text(verbatim: guidance).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
            }
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            if !details && canAct {
                Button("View Details") { details = true }
                    .buttonStyle(CitoGhostActionStyle(tone: .warning))
                    .overlay {
                        RoundedRectangle(cornerRadius: CitoTokens.Radius.field)
                            .strokeBorder(CitoTokens.border(.warning), lineWidth: CitoTokens.strokeWidth).allowsHitTesting(false)
                    }
                    .fixedSize()
            }
        }
        .padding(CitoTokens.Spacing.small)
        .background(CitoTokens.background(.warning), in: shape)
        .overlay { shape.strokeBorder(CitoTokens.border(.warning), lineWidth: CitoTokens.strokeWidth).allowsHitTesting(false) }
        .contextMenu { Button("Copy Message") { copyToPasteboard("\(message). \(guidance)") } }
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
            let route = "\(item.inboxSender) → \(item.inboxDestination)"
            let collisions = ActivityItem.recipientAliasCollisions(in: store.activityRows)
            let fullRoute = "\(item.inboxSender) → \(item.fullRecipient(disambiguating: collisions))"
            HStack(alignment: .firstTextBaseline, spacing: CitoTokens.Spacing.tiny) {
                Text(verbatim: route).font(CitoTokens.title).lineLimit(2)
                if let cue = store.recipientDiscriminators[.init(item)] {
                    Text(verbatim: "· \(cue)").font(CitoTokens.body).fixedSize()
                }
            }.accessibilityElement(children: .ignore)
                .accessibilityLabel(fullRoute).accessibilityAddTraits(.isHeader).help(fullRoute)
            let context = [item.hub, senderLocation?.value ?? "", activityDateLabel(item.created_at)]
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
            .foregroundStyle(CitoTokens.foreground(.muted)).lineLimit(1).help(value)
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
                if !editingMessage, let command = store.activityPrimaryAction(for: item) {
                    Button(command.action.title) { compose(command.action) }.buttonStyle(CitoPrimaryActionStyle())
                        .keyboardShortcut(store.draft == nil ? .init(.return, modifiers: .shift) : nil)
                        .disabled(!command.enabled)
                        .help(command.action == .reply && item.replyTarget == nil ? "The sender is not available for replies." : command.action.title)
                }
            }
        })
    }

    private var detailView: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 4) {
                metadata("Hub", item.hub)
                if let receipt = item.deliveryReceiptLabel { metadata("Hub receipt", receipt) }
                metadata("Signal ID", item.signal_id)
                if let seq = item.seq { metadata("Sequence", String(seq)) }
                if let address = item.senderAddress { metadata("Sender address", address) }
                let destination = item.target_display_address.flatMap { $0.isEmpty ? nil : $0 }
                    ?? item.target_scoped_id ?? item.inboxDestination
                metadata("To", destination)
                if let id = item.target_scoped_id, !id.isEmpty, !id.utf8.elementsEqual(destination.utf8) {
                    metadata("Target ID", id)
                }
                if let senderLocation { metadata(senderLocation.label, senderLocation.value) }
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

/// Unlike capped chrome, a reader must include the document's minimum height in the outer scroll extent.
private struct InboxReaderLayout: Layout {
    let viewportHeight: CGFloat
    private let spacing = CitoTokens.Spacing.tiny

    private func heights(_ subviews: Subviews, width: CGFloat?) -> (chrome: CGSize, document: CGFloat) {
        let chrome = subviews[0].sizeThatFits(.init(width: width, height: nil))
        return (chrome, max(112, viewportHeight - chrome.height - spacing))
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let fit = heights(subviews, width: proposal.width)
        return .init(width: proposal.width ?? fit.chrome.width, height: fit.chrome.height + spacing + fit.document)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let fit = heights(subviews, width: bounds.width)
        subviews[0].place(at: bounds.origin, anchor: .topLeading,
                          proposal: .init(width: bounds.width, height: fit.chrome.height))
        subviews[1].place(at: .init(x: bounds.minX, y: bounds.minY + fit.chrome.height + spacing), anchor: .topLeading,
                          proposal: .init(width: bounds.width, height: fit.document))
    }
}

extension ActivityItem {
    var inboxSender: String {
        SessionPresentation.title(projected: readerSender, raw: nil, useAppTitle: nil, appName: "Unknown sender")
    }

    var inboxDestination: String {
        SessionPresentation.title(projected: readerDestination, raw: nil, useAppTitle: nil, appName: "Agent")
    }
}
