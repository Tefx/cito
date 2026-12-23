import AppKit

/// A control card, not a message reader. This view never owns message actions.
final class ApprovalCardView: SurfaceView {
    struct Display {
        var requesterTitle: String? = nil
        var targetName: String? = nil
        var hostName: String? = nil
        var reason: String? = nil
    }

    let approval: ManagementApproval
    weak var focusReturnView: NSView?

    private enum Phase: Equatable {
        case offered, submitting, settled(SettlementStatus)
    }

    private let now: () -> Date
    private let decide: (ManagementApproval, ApprovalDecision) -> Bool
    private let countdown: NSTextField
    private let status: NSTextField
    private var buttons: [MenuControl] = []
    private var phase: Phase = .offered
    private var locallyExpired = false
    private var announcedExpiry = false
    private var timer: Timer?
    private weak var clip: NSClipView?

    override var isFlipped: Bool { true }

    /// `decide` returns true only if the owner admitted this exact decision.
    init(approval: ManagementApproval, display: Display = .init(), width: CGFloat,
         decisionInFlight: Bool = false, focusReturnView: NSView? = nil,
         now: @escaping () -> Date = Date.init,
         decide: @escaping (ManagementApproval, ApprovalDecision) -> Bool) {
        self.approval = approval
        self.now = now
        self.decide = decide
        self.focusReturnView = focusReturnView
        let inset = CitoMetrics.cardInset
        let innerWidth = max(1, width - 2 * inset)
        countdown = textLabel("", .zero, size: CitoMetrics.rowText, weight: .semibold, color: CitoPalette.secondaryText)
        countdown.font = .monospacedDigitSystemFont(ofSize: CitoMetrics.rowText, weight: .semibold)
        status = textLabel("", .zero, size: CitoMetrics.supportingBodyText, color: CitoPalette.secondaryText)
        super.init(frame: NSRect(x: 0, y: 0, width: width, height: 0), radius: CitoMetrics.cardRadius,
                   color: CitoPalette.warningSurface, border: CitoPalette.warningBorder)
        identifier = NSUserInterfaceItemIdentifier("approval_card")
        var y = inset
        func data(_ raw: String?, fallback: String = "") -> String {
            let clean = raw.map(singleLineDisplayText) ?? ""
            return clean.isEmpty ? fallback : clean
        }
        func paragraph(_ text: String, size: CGFloat = CitoMetrics.rowText, weight: NSFont.Weight = .regular,
                       color: NSColor = .labelColor, x: CGFloat, width: CGFloat, y: CGFloat) -> NSTextField {
            let label = NSTextField(wrappingLabelWithString: text)
            label.font = .systemFont(ofSize: size, weight: weight)
            label.textColor = color
            label.frame = NSRect(x: x, y: y, width: width, height: label.measuredHeight(forWidth: width))
            return label
        }
        func addParagraph(_ text: String, weight: NSFont.Weight = .regular) {
            let label = paragraph(text, weight: weight, x: inset, width: innerWidth, y: y)
            addSubview(label)
            y = label.frame.maxY + CitoMetrics.relatedGap
        }

        addParagraph("Management Approval", weight: .semibold)
        addParagraph("Hub: \(data(approval.hub, fallback: "Unknown Hub"))")
        if let requester = display.requesterTitle {
            addParagraph("Requester: \(data(requester, fallback: "Unknown requester"))")
        }
        let listener: String?
        let host: String?
        switch approval.target {
        case .node(let id, _): (listener, host) = (id, nil)
        case .attachment(let id, let device, _): (listener, host) = (id, device)
        case .device(let device, _, _): (listener, host) = (nil, device)
        }
        if let listener { addParagraph("Session: \(data(display.targetName, fallback: data(listener, fallback: "Unknown session")))") }
        let device = host.map { data(display.hostName, fallback: data($0, fallback: "Unknown device")) }
        if let device { addParagraph("Device: \(device)") }
        if case .node(_, .rename(let title)) = approval.command {
            addParagraph("New title: \(data(title, fallback: "Unavailable"))")
        }
        addParagraph(data(approval.consequence, fallback: "Consequence unavailable"))
        if case .device(_, .stopAll) = approval.command, let device {
            addParagraph("This also turns off Auto-Listen on \(device).", weight: .medium)
        }
        let reason = data(display.reason)
        if !reason.isEmpty {
            let padding = CitoMetrics.relatedGap
            let noteWidth = max(1, innerWidth - 2 * padding)
            let heading = paragraph("Untrusted note from the requester", size: CitoMetrics.supportingBodyText,
                                    weight: .semibold, x: padding, width: noteWidth, y: padding)
            let body = paragraph(reason, x: padding, width: noteWidth, y: heading.frame.maxY + CitoMetrics.inlineGap)
            let note = NoteBox(frame: NSRect(x: inset, y: y, width: innerWidth, height: body.frame.maxY + padding),
                               radius: 6, color: CitoPalette.surfaceBackground, border: CitoPalette.controlOutline)
            note.identifier = NSUserInterfaceItemIdentifier("approval_untrusted_note")
            note.addSubview(heading)
            note.addSubview(body)
            addSubview(note)
            y = note.frame.maxY + CitoMetrics.relatedGap
        }
        for (id, label) in [("approval_countdown", countdown), ("approval_status", status)] {
            label.identifier = NSUserInterfaceItemIdentifier(id)
            label.frame = NSRect(x: inset, y: y, width: innerWidth, height: 19)
            label.lineBreakMode = .byTruncatingTail
            addSubview(label)
            y += label.frame.height + CitoMetrics.inlineGap
        }

        if approval.settlement.decision_status == .pending {
            let choices: [(ApprovalDecision, String)] = [(.deny, "Deny"), (.approve, "Approve Once"), (.trust, "Approve and Trust")]
            let font = NSFont.systemFont(ofSize: CitoMetrics.rowText, weight: .medium)
            let widths = choices.map { MenuControl.intrinsicWidth($0.1, font: font, paddingX: 9) }
            let gap = CitoMetrics.relatedGap
            let stacked = widths.reduce(0, +) + gap * CGFloat(choices.count - 1) > innerWidth
            var x = inset
            for ((decision, title), desired) in zip(choices, widths) {
                let control = MenuControl(title, frame: NSRect(x: x, y: y, width: stacked ? innerWidth : desired, height: 26),
                                          radius: 6, paddingX: 9)
                control.identifier = NSUserInterfaceItemIdentifier("approval_\(decision.rawValue)")
                control.outlineColor = CitoPalette.controlOutline
                control.pressed = { [weak self] in self?.submit(decision) }
                buttons.append(control)
                addSubview(control)
                if stacked { y += control.frame.height + CitoMetrics.inlineGap }
                else { x += control.frame.width + gap }
            }
            if !stacked { y += 26 }
        }
        frame.size.height = y + inset
        update(settlement: approval.settlement, decisionInFlight: decisionInFlight)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }
    deinit { timer?.invalidate() }

    private final class NoteBox: SurfaceView { override var isFlipped: Bool { true } }

    /// Update an already mounted card instead of replacing it on ticks or receipts.
    func update(settlement: SettlementStatus, decisionInFlight: Bool) {
        guard settlement.approval_id == approval.settlement.approval_id else { return }
        if case .settled = phase, settlement.decision_status == .pending { return }
        phase = settlement.decision_status == .pending ? (decisionInFlight ? .submitting : .offered) : .settled(settlement)
        synchronizeClock()
    }

    private func submit(_ decision: ApprovalDecision) {
        // Recheck wall time at the click, not just at the last label tick.
        refreshCountdown()
        guard phase == .offered, !locallyExpired, decide(approval, decision) else { return }
        if phase == .offered { phase = .submitting }
        synchronizeClock()
    }

    private var isClockVisible: Bool {
        window?.isVisible == true && window?.occlusionState.contains(.visible) == true &&
            !isHiddenOrHasHiddenAncestor && !visibleRect.isEmpty
    }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        if let window {
            NotificationCenter.default.removeObserver(self, name: NSWindow.didChangeOcclusionStateNotification, object: window)
        }
        if let clip { NotificationCenter.default.removeObserver(self, name: NSView.boundsDidChangeNotification, object: clip) }
        clip = nil
        stopClock()
        super.viewWillMove(toWindow: newWindow)
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if let window {
            let center = NotificationCenter.default
            center.addObserver(self, selector: #selector(visibilityChanged(_:)),
                               name: NSWindow.didChangeOcclusionStateNotification, object: window)
            if let clip = enclosingScrollView?.contentView {
                self.clip = clip
                clip.postsBoundsChangedNotifications = true
                center.addObserver(self, selector: #selector(visibilityChanged(_:)),
                                   name: NSView.boundsDidChangeNotification, object: clip)
            }
        }
        synchronizeClock()
    }

    override func viewDidHide() { super.viewDidHide(); stopClock() }
    override func viewDidUnhide() { super.viewDidUnhide(); synchronizeClock() }
    @objc private func visibilityChanged(_ notification: Notification) {
        if !isClockVisible { stopClock() }
        else if timer == nil { synchronizeClock() }
    }

    private func synchronizeClock() {
        refreshCountdown()
        guard isClockVisible, !locallyExpired else { stopClock(); return }
        if case .settled = phase { stopClock(); return }
        guard timer == nil else { return }
        let timer = Timer(timeInterval: 1, repeats: true) { [weak self] _ in
            guard let self else { return }
            guard self.isClockVisible else { self.stopClock(); return }
            self.refreshCountdown()
        }
        self.timer = timer
        RunLoop.main.add(timer, forMode: .common)
        RunLoop.main.add(timer, forMode: .eventTracking)
    }

    private func stopClock() { timer?.invalidate(); timer = nil }

    /// A tick changes text/style in place. Only expiry retires controls; neither
    /// countdown updates nor receipts alter the card's frames or the key loop.
    func refreshCountdown() {
        let remaining = approval.settlement.expiresAt.timeIntervalSince(now())
        if remaining <= 0 { locallyExpired = true; stopClock() }
        let canDecide = phase == .offered && !locallyExpired
        let retiringFocus = buttons.contains { $0.isEnabled && $0 === window?.focusedView }
        for button in buttons where button.isEnabled != canDecide { button.isEnabled = canDecide }
        if !canDecide, retiringFocus, let window, !window.focusIfAvailable(focusReturnView) {
            window.makeFirstResponder(nil)
        }

        var urgent = false
        switch phase {
        case .settled(let status):
            setLabel(countdown, "Decision: \(decisionLabel(status.decision_status))")
            let execution: String
            switch status.execution_status {
            case .committed: execution = "Change applied"
            case .superseded: execution = "Target or permission changed before execution"
            case .notExecuted: execution = "Not executed"
            }
            setLabel(self.status, status.grant_status == .granted ? "\(execution) · Trust granted" : execution)
        case .offered, .submitting:
            if locallyExpired {
                urgent = true
                setLabel(countdown, "Time to decide has ended")
            } else {
                urgent = remaining < 60
                let seconds = Int64(ceil(remaining))
                let minutes = seconds / 60
                let clock = "\(minutes):\(String(format: "%02d", Int(seconds % 60)))"
                setLabel(countdown, urgent ? "Expiring soon · \(clock)" : "Time remaining · \(clock)")
            }
            setLabel(status, phase == .submitting ? "Waiting for decision confirmation…" : "")
            if locallyExpired, !announcedExpiry, isClockVisible, let window {
                announcedExpiry = true
                NSAccessibility.post(element: window, notification: .announcementRequested,
                    userInfo: [.announcement: phase == .submitting
                        ? "Time to decide has ended. Waiting for decision confirmation."
                        : "Time to decide has ended.", .priority: NSAccessibilityPriorityLevel.medium.rawValue])
            }
        }
        countdown.textColor = urgent ? CitoPalette.approvalUrgencyText : CitoPalette.secondaryText
    }

    private func setLabel(_ label: NSTextField, _ text: String) {
        guard label.stringValue != text else { return }
        label.stringValue = text
        label.toolTip = text
        label.setAccessibilityLabel(text)
    }

    private func decisionLabel(_ decision: SettlementStatus.Decision) -> String {
        switch decision {
        case .notRequired: return "Not required"
        case .pending: return "Pending"
        case .approved: return "Approved"
        case .denied: return "Denied"
        case .expired: return "Expired"
        }
    }
}
