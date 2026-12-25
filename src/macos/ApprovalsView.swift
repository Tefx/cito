import SwiftUI

@MainActor
struct ApprovalsView: View {
    @ObservedObject var app: AppStore
    let hub: String
    let heightLimit: CGFloat
    var review: ManagementApproval.ID? = nil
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

        if let review, let onBack {
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
                CitoActionBar(leading: {
                    Button(action: onBack) { Label("Back to Activity", systemImage: "chevron.left") }
                }, trailing: { EmptyView() })
                if let approval = (offers + recent).first(where: { $0.id == review }) {
                    ScrollView {
                        card(approval, pending: actionable[review], submitting: isSubmitting(approval, unsubmitted: unsubmitted))
                            .padding(.bottom, CitoTokens.Spacing.small)
                    }
                } else {
                    CitoEmptyState(icon: "checklist", title: "Request no longer available",
                                   description: app.approvalFailure(review).map { "\($0) Check Recent Decisions for the latest outcome." }
                                       ?? "Check Recent Decisions for any confirmed outcome.")
                }
            }
            .padding(.horizontal, CitoTokens.Spacing.medium)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        } else if !offers.isEmpty || !recent.isEmpty {
            let isExpanded = expanded ?? (heightLimit >= 160 && !offers.isEmpty)
            CitoDisclosureRow(isExpanded: Binding(get: { isExpanded }, set: { expanded = $0 })) {
                ScrollView {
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
                    .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { contentHeight = $0 }
                }.frame(height: min(heightLimit, contentHeight ?? heightLimit))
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
            Rectangle().fill(Color(nsColor: CitoPalette.hairline)).frame(height: 1).accessibilityHidden(true)
        }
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
        let consequence = singleLineDisplayText(model.consequence)
        let headline = approvalHeadline(consequence, target: approval.target)
        let requester = model.requester.flatMap { !$0.isEmpty && UUID(uuidString: $0) == nil ? $0 : nil }
        return CitoCard(tone: approval.settlement.decision_status == .pending ? .warning : nil) {
            Text(verbatim: headline).font(CitoTokens.question)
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
            ApprovalTechnicalDetails(approval: approval, consequence: headline == consequence ? nil : consequence)
                .id(approval.id)
            if let failure = app.approvalFailure(approval) {
                CitoBanner(tone: .warning, message: "\(failure) Review the current request before trying again.")
            }
            if pending != nil {
                Text("Trust skips future management prompts for this requester session on this Hub.")
                    .font(CitoTokens.meta).foregroundStyle(NativeSurfaceTokens.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                CitoActionBar(leading: {
                    Button("Deny", role: .destructive) { app.decideApproval(approval, decision: .deny) }
                        .buttonStyle(CitoGhostActionStyle(tone: .danger))
                }, trailing: {
                    HStack(spacing: CitoTokens.Spacing.tiny) {
                        Button("Approve & Trust") { app.decideApproval(approval, decision: .trust) }
                            .buttonStyle(CitoGhostActionStyle())
                        Button("Approve Once") { app.decideApproval(approval, decision: .approve) }
                            .buttonStyle(CitoPrimaryActionStyle())
                    }
                }).controlSize(.small)
                    .disabled(app.draftEditFenceActive || app.hub(approval.hub)?.can_manage_trust != true)
            }
        }.accessibilityElement(children: .contain)
    }

    private func approvalHeadline(_ consequence: String, target: ResolvedTarget) -> String {
        // Retain the Hub's frozen consequence; move opaque target UUIDs into the disclosure.
        func hidingID(_ id: String, as name: String, in text: String) -> String {
            guard UUID(uuidString: id) != nil else { return text }
            return text.replacingOccurrences(of: id, with: name, options: .literal)
        }
        switch target {
        case .node(let listener, _):
            return hidingID(listener, as: "the target session", in: consequence)
        case .attachment(let listener, let device, _):
            let headline = hidingID(listener, as: "the target session", in: consequence)
            return hidingID(device, as: "the target device", in: headline)
        case .device(let device, _, _):
            return hidingID(device, as: "the target device", in: consequence)
        }
    }

    @ViewBuilder private func context(_ metadata: String, approval: ManagementApproval, model: AppStore.ApprovalCard, submitting: Bool) -> some View {
        Text(verbatim: metadata).font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
            .lineLimit(1).help(metadata).textSelection(.enabled)
        if approval.id == review { CitoStatusPill(tone: .accent, text: "In Review") }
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
                CitoStatusPill(tone: .success, text: approval.settlement.grant_status == .granted ? "Approved & Trusted" : "Approved")
            case .denied: CitoStatusPill(tone: .muted, text: "Denied")
            case .expired: CitoStatusPill(tone: .muted, text: "Expired")
            case .notRequired: CitoStatusPill(tone: .muted, text: "No approval required")
            }
        }
    }
}

private struct ApprovalTechnicalDetails: View {
    let approval: ManagementApproval
    let consequence: String?
    @State private var expanded = false

    var body: some View {
        CitoDisclosureRow(isExpanded: $expanded) {
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                if let consequence { detail("Full consequence", consequence) }
                detail("Approval ID", approval.settlement.approval_id)
                if let title = approval.requester_title, UUID(uuidString: singleLineDisplayText(title)) != nil {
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
