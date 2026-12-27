import SwiftUI

@MainActor
struct ApprovalsView: View {
    @ObservedObject var app: AppStore
    let hub: String
    let heightLimit: CGFloat
    var review: WorkspaceStore.ApprovalReview? = nil
    var onBack: (() -> Void)? = nil
    @State private var expanded: Bool?
    @State private var contentHeight: CGFloat?

    var body: some View {
        let offers = app.approvals.offers.filter(inScope)
        let recent = app.approvals.recent.filter(inScope)
        let actionable = Dictionary(app.approvalCards.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        // Ask the projection about eligibility before any of these offers expired.
        // For a retained offer, only an outstanding submission suppresses it then.
        let unsubmitted = offers.map(\.settlement.expiresAt).min().map { earliest in
            Set(app.approvals.pending(at: earliest.addingTimeInterval(-1)).map(\.id))
        } ?? []

        if let review = review?.approval, let onBack {
            fittedScroll {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                    Button(action: onBack) { Label("Back to Activity", systemImage: "chevron.left") }
                        .buttonStyle(CitoGhostActionStyle(tone: .accent))
                    if let approval = offers.first(where: { $0.id == review }) ?? recent.first(where: { $0.id == review }) {
                        card(approval, pending: actionable[review], submitting: isSubmitting(approval, unsubmitted: unsubmitted))
                    } else {
                        CitoEmptyState(icon: "checklist", title: "Request no longer available",
                                       description: app.approvalFailure(review).map { "\($0) Check Recent Decisions for the latest outcome." }
                                           ?? "Check Recent Decisions for any confirmed outcome.")
                    }
                }
                .padding(.horizontal, CitoTokens.Spacing.medium).padding(.vertical, CitoTokens.Spacing.small)
            }
            separator
        } else if !offers.isEmpty || !recent.isEmpty {
            let isExpanded = expanded ?? (heightLimit >= 160 && !offers.isEmpty)
            CitoDisclosureRow(isExpanded: Binding(get: { isExpanded }, set: { expanded = $0 })) {
                fittedScroll {
                    VStack(alignment: .leading, spacing: CitoTokens.Spacing.medium) {
                        if !offers.isEmpty {
                            if !recent.isEmpty { sectionTitle("Requests") }
                            ForEach(offers, id: \.id) { approval in
                                card(approval, pending: actionable[approval.id], submitting: isSubmitting(approval, unsubmitted: unsubmitted))
                            }
                        }
                        if !recent.isEmpty {
                            if !offers.isEmpty { Divider() }
                            sectionTitle("Recent Decisions")
                            ForEach(recent, id: \.id) { approval in card(approval, pending: nil, submitting: false) }
                        }
                    }
                    .padding(.top, CitoTokens.Spacing.tiny)
                }
            } label: {
                HStack {
                    sectionTitle("Management Approvals")
                    Spacer(minLength: 0)
                    if !isExpanded && offers.contains(where: { actionable[$0.id]?.urgent == true }) {
                        Label("Expiring soon", systemImage: "exclamationmark.triangle.fill").font(CitoTokens.meta.weight(.semibold))
                    }
                }
            }
            .padding(.horizontal, CitoTokens.Spacing.medium).padding(.vertical, CitoTokens.Spacing.small)
            separator
        }
    }

    private func fittedScroll<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        ScrollView {
            content().frame(maxWidth: .infinity, alignment: .leading)
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { contentHeight = $0 }
        }.frame(height: min(heightLimit, contentHeight ?? heightLimit))
    }

    private var separator: some View {
        Rectangle().fill(Color(nsColor: CitoPalette.hairline)).frame(height: 1).accessibilityHidden(true)
    }

    private func inScope(_ approval: ManagementApproval) -> Bool { hub.isEmpty || hub == approval.hub }

    private func isSubmitting(_ approval: ManagementApproval, unsubmitted: Set<ManagementApproval.ID>) -> Bool {
        approval.settlement.decision_status == .pending && !unsubmitted.contains(approval.id)
    }

    private func sectionTitle(_ title: String) -> some View {
        Text(verbatim: title).font(CitoTokens.body.weight(.semibold)).accessibilityAddTraits(.isHeader)
    }

    private func card(_ approval: ManagementApproval, pending: AppStore.ApprovalCard?, submitting: Bool) -> some View {
        let model = pending ?? AppStore.ApprovalCard(approval: approval, urgent: false)
        let headline = app.menu.approvalHeadline(for: approval)
        let isReview = review?.approval == approval.id
        let requester = ApprovalHeadline.requester(model.requester)
        return CitoCard(tone: approval.settlement.decision_status == .pending ? .warning : nil) {
            Text(verbatim: headline.text).font(CitoTokens.question)
                .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                .accessibilityAddTraits(.isHeader)
            let metadata = [requester, singleLineDisplayText(approval.hub)].compactMap { $0 }.joined(separator: " · ")
            ViewThatFits(in: .horizontal) {
                HStack(spacing: CitoTokens.Spacing.small) {
                    context(metadata, approval: approval, model: model, submitting: submitting)
                }.fixedSize(horizontal: true, vertical: false)
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                    context(metadata, approval: approval, model: model, submitting: submitting)
                }
            }
            if let note = model.untrustedNote, !note.isEmpty {
                CitoBanner(tone: .muted, message: "Untrusted note: \(note)")
            }
            ApprovalTechnicalDetails(approval: approval, expanded: isReview && !headline.canApproveDirectly)
                .id(approval.id)
            if let failure = app.approvalFailure(approval) {
                CitoBanner(tone: .warning, message: "\(failure) Review the current request before trying again.")
            }
            if pending != nil {
                let canApprove = isReview || headline.canApproveDirectly
                let blocked = app.draftEditFenceActive || app.hub(approval.hub)?.can_manage_trust != true
                if canApprove {
                    Text("Grant permanent trust to this requester session on this Hub. Future requests skip approval while trust is active.")
                        .font(CitoTokens.meta).foregroundStyle(NativeSurfaceTokens.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                CitoActionBar(verticalPadding: 0, leading: {
                    Button("Deny", role: .destructive) { app.decideApproval(approval, decision: .deny) }
                        .buttonStyle(CitoGhostActionStyle(tone: .danger)).disabled(blocked)
                }, trailing: {
                    if canApprove {
                        HStack(spacing: CitoTokens.Spacing.tiny) {
                            Button("Approve & Trust") { app.decideApproval(approval, decision: .trust, review: review) }
                                .buttonStyle(CitoGhostActionStyle(tone: .accent))
                            Button("Approve Once") { app.decideApproval(approval, decision: .approve, review: review) }
                                .buttonStyle(CitoPrimaryActionStyle())
                        }.disabled(blocked)
                    } else {
                        Button("Review") { app.reviewApproval(approval) }.buttonStyle(CitoGhostActionStyle(tone: .accent))
                    }
                }).controlSize(.small)
            }
        }.accessibilityElement(children: .contain)
    }

    @ViewBuilder private func context(_ metadata: String, approval: ManagementApproval, model: AppStore.ApprovalCard, submitting: Bool) -> some View {
        Text(verbatim: metadata).font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
            .lineLimit(1).help(metadata).textSelection(.enabled)
        if approval.id == review?.approval, approval.settlement.decision_status == .pending,
           approval.settlement.expiresAt > app.approvalClock {
            CitoStatusPill(tone: .accent, text: "In Review")
        }
        if submitting {
            Label("Awaiting confirmation", systemImage: "clock").font(CitoTokens.meta.weight(.semibold))
        } else {
            switch approval.settlement.decision_status {
            case .pending:
                let remaining = approval.settlement.expiresAt.timeIntervalSince(app.approvalClock)
                if remaining > 0 {
                    let seconds = Int(ceil(remaining))
                    let time = String(format: "%d:%02d", seconds / 60, seconds % 60)
                    if model.urgent {
                        Label("Expiring soon · \(time)", systemImage: "exclamationmark.triangle.fill")
                            .font(CitoTokens.tabular().weight(.semibold))
                            .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
                            .foregroundStyle(NativeSurfaceTokens.urgentForeground)
                            .background(NativeSurfaceTokens.urgentBackground, in: Capsule())
                            .overlay(Capsule().strokeBorder(NativeSurfaceTokens.urgentForeground))
                    } else {
                        Text("Expires in \(time)").font(CitoTokens.tabular()).foregroundStyle(NativeSurfaceTokens.secondary)
                    }
                } else { CitoStatusPill(tone: .muted, text: "Time to decide has ended") }
            case .approved:
                if approval.settlement.execution_status == .superseded {
                    Label("Superseded (target changed — not executed)", systemImage: "exclamationmark.triangle")
                        .font(CitoTokens.meta.weight(.semibold)).foregroundStyle(CitoTokens.foreground(.warning))
                        .fixedSize(horizontal: false, vertical: true)
                } else {
                    CitoStatusPill(tone: .success, text: approval.settlement.grant_status == .granted ? "Approved & Trusted" : "Approved")
                }
            case .denied: CitoStatusPill(tone: .muted, text: "Denied")
            case .expired: CitoStatusPill(tone: .muted, text: "Expired")
            case .notRequired: CitoStatusPill(tone: .muted, text: "No approval required")
            }
        }
    }
}

private struct ApprovalTechnicalDetails: View {
    let approval: ManagementApproval
    @State var expanded: Bool

    var body: some View {
        CitoDisclosureRow(isExpanded: $expanded) {
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                detail("Full consequence", approval.consequence)
                detail("Approval ID", approval.settlement.approval_id)
                if let title = approval.requester_title, !title.trimmedWhitespace.isEmpty, ApprovalHeadline.requester(title) == nil {
                    detail("Requester", title)
                }
                if let id = approval.requester_listener_id { detail("Requester session ID", id) }
                if let id = approval.requester_host_id { detail("Requester device ID", id) }
                switch approval.target {
                case .node(let listener, _): detail("Target session ID", listener)
                case .attachment(let listener, let device, _):
                    detail("Target session ID", listener)
                    detail("Target device ID", device)
                case .device(let device, _, _): detail("Target device ID", device)
                }
            }.font(CitoTokens.opaqueValue).textSelection(.enabled)
        } label: {
            Text("Technical Details").font(CitoTokens.secondary.weight(.medium))
        }
    }

    private func detail(_ label: String, _ value: String) -> some View {
        Text(verbatim: "\(label): \(value)").fixedSize(horizontal: false, vertical: true)
    }
}
