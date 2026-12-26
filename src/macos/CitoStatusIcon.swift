import AppKit

struct StatusItemPresentation: Equatable {
    enum VisualState: CaseIterable { case idle, active, warning }

    let visualState: VisualState
    let unreadCount: Int?
    let badgeText: String?
    var dockBadgeLabel: String? { badgeText }
    let tooltip: String
    let accessibilityLabel: String

    init(needsAttention: Bool = false, connectedHubCount: Int = 0, connecting: Bool = false,
         personalInboxActive: Bool = false, paused: Bool = false, listeningAgentCount: Int = 0,
         onlineCount: Int = 0, unreadCount: Int? = nil, pendingApprovals: Int = 0, detachedHubs: [String] = []) {
        let unread = unreadCount.map { max(0, $0) }
        self.unreadCount = unread
        badgeText = unread.flatMap { $0 == 0 ? nil : $0 >= 100 ? "99+" : String($0) }
        visualState = needsAttention || paused || pendingApprovals > 0 || !detachedHubs.isEmpty ? .warning :
            (listeningAgentCount > 0 || (unread ?? 0) > 0 ? .active : .idle)
        let readiness = connectedHubCount > 0 ? "Connected to \(connectedHubCount) \(connectedHubCount == 1 ? "Hub" : "Hubs")" :
            (connecting || needsAttention ? nil : "No Hubs connected")
        let details = ["Cito", readiness, connecting ? "Connecting to Hubs" : nil,
                       needsAttention ? "Hub connection needs attention" : nil,
                       pendingApprovals > 0 ? "\(pendingApprovals) \(pendingApprovals == 1 ? "approval" : "approvals") pending" : nil,
                       detachedHubs.isEmpty ? nil : "This Mac detached from \(detachedHubs.joined(separator: ", "))",
                       paused ? (personalInboxActive ? "Inbox paused on some Hubs" : "Inbox paused") : nil,
                       personalInboxActive ? "Personal inbox active" : nil,
                       listeningAgentCount > 0 ? "\(listeningAgentCount) \(listeningAgentCount == 1 ? "agent" : "agents") listening" : nil,
                       "\(max(0, onlineCount)) online across Hubs", unread.map { "\($0) unread" } ?? "Unread count unavailable"].compactMap { $0 }
        tooltip = details.joined(separator: " · ")
        accessibilityLabel = details.joined(separator: ", ")
    }
}

@MainActor
enum CitoStatusIcon {
    private static let images = Dictionary(uniqueKeysWithValues: StatusItemPresentation.VisualState.allCases.map { ($0, draw($0)) })

    static func image(_ state: StatusItemPresentation.VisualState) -> NSImage {
        images[state] ?? draw(state)
    }

    private static func draw(_ state: StatusItemPresentation.VisualState) -> NSImage {
        let image = NSImage(size: NSSize(width: 20, height: 20), flipped: false) { _ in
            guard let context = NSGraphicsContext.current?.cgContext else { return false }
            // AppIcon's concentric C, relay dot, and thinner right wave, fitted
            // to the template canvas with the wave's crest on a 1× pixel center.
            let center = NSPoint(x: 8.5, y: 10)
            if state == .warning { context.beginTransparencyLayer(auxiliaryInfo: nil) }
            let arc = NSBezierPath()
            arc.appendArc(withCenter: center, radius: 6.5, startAngle: 45, endAngle: 315, clockwise: false)
            arc.lineWidth = 2.5
            arc.lineCapStyle = .round
            NSColor.black.setStroke()
            arc.stroke()

            let relayInk = NSColor.black.withAlphaComponent(state == .idle ? 0.40 : 1)
            relayInk.setFill()
            NSBezierPath(ovalIn: NSRect(x: 7, y: 8.5, width: 3, height: 3)).fill()
            let wave = NSBezierPath()
            wave.appendArc(withCenter: center, radius: 10, startAngle: -28, endAngle: 28, clockwise: false)
            wave.lineWidth = 1.4
            wave.lineCapStyle = .round
            relayInk.setStroke()
            wave.stroke()

            if state == .warning {
                let badge = NSRect(x: 15.15, y: 1.25, width: 3.5, height: 3.5)
                context.setBlendMode(.destinationOut)
                NSColor.black.setFill()
                NSBezierPath(ovalIn: badge.insetBy(dx: -1.25, dy: -1.25)).fill()
                context.setBlendMode(.normal)
                NSBezierPath(ovalIn: badge).fill()
                context.endTransparencyLayer()
            }
            return true
        }
        image.isTemplate = true
        return image
    }

    static func apply(_ presentation: StatusItemPresentation, to item: NSStatusItem, dockTile: NSDockTile,
                      previous: StatusItemPresentation? = nil) {
        if previous == nil || previous?.dockBadgeLabel != presentation.dockBadgeLabel { dockTile.badgeLabel = presentation.dockBadgeLabel }
        guard let button = item.button else { return }
        if previous?.visualState != presentation.visualState { button.image = image(presentation.visualState) }
        if previous == nil || previous?.badgeText != presentation.badgeText {
            button.attributedTitle = NSAttributedString(string: presentation.badgeText.map { " \($0)" } ?? "",
                attributes: [.font: NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .semibold)])
            // AppKit may reset the image position when the title becomes empty.
            button.imagePosition = presentation.badgeText == nil ? .imageOnly : .imageLeading
        }
        if previous?.tooltip != presentation.tooltip { button.toolTip = presentation.tooltip }
        if previous?.accessibilityLabel != presentation.accessibilityLabel { button.setAccessibilityLabel(presentation.accessibilityLabel) }
    }
}
