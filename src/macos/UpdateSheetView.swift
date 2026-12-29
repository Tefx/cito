import SwiftUI

@MainActor
struct UpdateSheetView: View {
    static let width: CGFloat = 460

    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    let close: () -> Void
    @State private var majorReview: UpdateCandidate?
    private static let releases = URL(string: "https://github.com/Tefx/cito/releases")!

    private var diagnostic: SettingsStore.Diagnostic? {
        let owner = store.diagnosticOwner
        guard owner.sheet == .updates else { return nil }
        return store.sheetDiagnostic(for: owner)
    }

    private var recovery: AppStore.UpdateFailure? { store.updateRecovery }
    var checkTitle: String { recovery == .check ? "Check Again" : "Check for Updates" }
    var installCandidate: UpdateCandidate? {
        guard let candidate = app.candidate, !candidate.homebrew, recovery != .check else { return nil }
        return candidate
    }
    var offersManualDownload: Bool { recovery != nil && installCandidate != nil }
    private var isUpToDate: Bool { app.update?.state == .current && app.update?.progress == .idle && recovery == nil && !store.updateCommandPending }
    var failureTitle: String {
        switch recovery {
        case .check: "Update check failed."
        case .install: "Installation failed."
        case .unspecified, nil: "Update failed."
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            Label("Software Update", systemImage: "arrow.down.circle")
                .font(CitoTokens.title).accessibilityAddTraits(.isHeader)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(CitoTokens.Spacing.medium)
            Divider()
            updateForm
            Divider()
            actionBar.padding(CitoTokens.Spacing.medium)
        }
        .frame(width: Self.width)
        .fixedSize(horizontal: false, vertical: true)
        .background {
            GeometryReader { geometry in UpdateSheetWindowFit(size: geometry.size) }
        }
        .settingsSheetChrome()
        .onChange(of: app.candidate) { if $0 != majorReview { majorReview = nil } }
        .onChange(of: app.update?.restart_request) { _ in if app.restartIsOffered { close() } }
        .onChange(of: app.confirmation?.id) { _ in
            // The shell owns restart approval and its 600-second deadline.
            if app.restartIsOffered { close() }
        }
    }

    private var updateForm: some View {
        SettingsSheetContent {
            CitoCard {
                if let update = app.update {
                    LabeledContent("Installed") { version(update.current_version) }
                    if let latest = update.latest_version, !latest.isEmpty { LabeledContent("Latest Release") { version(latest) } }
                    Text(ownershipDetail).foregroundStyle(CitoTokens.foreground(.muted))
                    updateStatus(update)
                } else {
                    Text("Waiting for update information…").foregroundStyle(CitoTokens.foreground(.muted))
                    if let diagnostic { SettingsDiagnosticBanner(diagnostic: diagnostic) }
                }
                if offersManualDownload {
                    HStack(spacing: CitoTokens.Spacing.medium) {
                        releaseNotes
                        Link("Download Manually", destination: Self.releases.appendingPathComponent("latest/download/Cito-macos-arm64.dmg"))
                    }
                } else if app.update != nil && (store.updateOwnership == .unmanaged || (isUpToDate && store.updateOwnership != .homebrewManaged)) {
                    Link("GitHub Releases", destination: Self.releases)
                } else { releaseNotes }
            }
            if let review = majorReview, review == app.candidate {
                CitoSection(title: "Major Update") {
                    Text("\(review.versionLabel) may include breaking changes. Review the release notes before continuing.").monospacedDigit()
                }
            } else if app.candidate?.homebrew == true {
                CitoSection(title: "Upgrade with Homebrew") {
                    CitoCopyableValue(value: "brew upgrade --cask cito", key: .init(endpoint: .url(.init(wrappedValue: Self.releases.absoluteString)), action: .field("upgradeCommand")),
                                      feedback: app.copyFeedback)
                }
            }
        }
    }

    private var releaseNotes: some View {
        Link("Release Notes", destination: validatedReleaseURL(app.update?.release_url, releases: Self.releases))
    }

    private var actionBar: some View {
        CitoActionBar(leading: {
            if majorReview == nil {
                Button(checkTitle, action: store.checkForUpdates).disabled(!canAct)
            }
        }, trailing: {
            if let review = majorReview, review == app.candidate {
                Button("Back") { majorReview = nil }.keyboardShortcut(.cancelAction)
                Button("Install & Relaunch") { install(review, confirmedMajor: true) }
                    .buttonStyle(CitoPrimaryActionStyle()).disabled(!canAct)
            } else {
                Button(app.candidate == nil ? "Close" : "Later", action: close).keyboardShortcut(.cancelAction)
                    .accessibilityHint("Close the Software Update sheet")
                if let candidate = installCandidate {
                    Button(installTitle(candidate)) {
                        if candidate.major { majorReview = candidate }
                        else { install(candidate, confirmedMajor: false) }
                    }.buttonStyle(CitoPrimaryActionStyle()).disabled(!canAct)
                }
            }
        })
    }

    func installTitle(_ candidate: UpdateCandidate) -> String {
        if candidate.major { return "Review Major Update…" }
        return recovery == .install || recovery == .unspecified ? "Retry Install" : "Install & Relaunch"
    }

    private func version(_ number: String) -> some View {
        Text("v\(number)").font(CitoTokens.tabular(CitoTokens.body)).foregroundStyle(CitoTokens.foreground(.muted))
    }

    var ownershipDetail: String {
        switch store.updateOwnership {
        case .homebrewManaged: "This installation is managed by Homebrew. Install updates using Homebrew."
        case .standaloneManaged: "Cito can download and install updates for this installation."
        case .unmanaged:
            switch app.update?.unmanagedReason {
            case "unsigned_or_dev_build":
                "This development or test copy isn’t signed for automatic updates. Install an official release or use Homebrew to update automatically."
            case "outside_applications":
                "Move Cito.app to Applications to enable automatic updates."
            default:
                "This copy cannot install updates automatically. Download the latest release from GitHub Releases."
            }
        }
    }

    private var canAct: Bool {
        guard !app.draftEditFenceActive, !store.updateCommandPending else { return false }
        switch app.update?.progress {
        case .checking, .installing, .verifying, .staged: return false
        default: return true
        }
    }

    @ViewBuilder private func updateStatus(_ update: UpdateState) -> some View {
        switch update.progress {
        case .checking: ProgressView("Checking for updates…")
        case .installing: ProgressView("Downloading and installing…")
        case .verifying: ProgressView("Verifying the update…")
        case .staged:
            TimelineView(.periodic(from: .now, by: 1)) { _ in
                if app.restartIsOffered {
                    Text("Update staged. Waiting for restart approval. The request expires after 10 minutes.")
                } else if app.capturedRestartDrafts != nil {
                    Text("Restart confirmed. Editing is paused while Cito restarts.")
                } else {
                    Text("Update staged. Restart approval is no longer pending.")
                }
            }
        case .failed:
            if diagnostic == nil && (update.error?.isEmpty ?? true) {
                CitoBanner(tone: .danger, message: failureTitle)
            }
        case .idle:
            if isUpToDate {
                Text("Cito is up to date.")
                if store.updateOwnership != .unmanaged {
                    Text(store.updateOwnership == .homebrewManaged
                         ? "To update manually, run brew upgrade --cask cito in Terminal."
                         : "To update manually, download the latest release from GitHub Releases.")
                        .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                }
            }
        }
        if let diagnostic { SettingsDiagnosticBanner(diagnostic: diagnostic) }
        if diagnostic == nil, let error = update.error, !error.isEmpty { CitoBanner(tone: .danger, message: error) }
    }

    private func install(_ candidate: UpdateCandidate, confirmedMajor: Bool) {
        guard canAct, app.candidate == candidate else { return }
        majorReview = nil
        store.install(candidate, confirmedMajor: confirmedMajor)
    }
}

// The update sheet is hosted by AppKit with automatic SwiftUI sizing disabled.
// Fit only the attached sheet, never a Settings window or gallery host.
private struct UpdateSheetWindowFit: NSViewRepresentable {
    let size: CGSize

    func makeNSView(context: Context) -> NSView { NSView() }

    func updateNSView(_ view: NSView, context: Context) {
        let size = CGSize(width: ceil(size.width), height: ceil(size.height))
        Task { @MainActor [weak view] in
            guard size.width > 0, size.height > 0, let window = view?.window, window.sheetParent != nil,
                  window.contentView?.frame.size != size else { return }
            window.setContentSize(size)
        }
    }
}
