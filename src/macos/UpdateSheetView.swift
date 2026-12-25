import SwiftUI

@MainActor
struct UpdateSheetView: View {
    // AppShellWindowTests requires the 460 × 370 pt AppKit shell. Keep the form
    // and action bar together at their fitted heights within that shell.
    static let contentSize = CGSize(width: 460, height: 370)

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
            ViewThatFits(in: .vertical) {
                updateForm.fixedSize(horizontal: false, vertical: true)
                updateForm
            }
            Divider()
            actionBar.padding(CitoTokens.Spacing.medium)
        }
        .frame(width: Self.contentSize.width, height: Self.contentSize.height)
        .background(Color(nsColor: .windowBackgroundColor))
        .onChange(of: app.candidate) { if $0 != majorReview { majorReview = nil } }
        .onChange(of: app.update?.restart_request) { _ in if app.restartIsOffered { close() } }
        .onChange(of: app.confirmation?.id) { _ in
            // The shell owns restart approval and its 600-second deadline.
            if app.restartIsOffered { close() }
        }
    }

    private var updateForm: some View {
        Form {
            Section {
                Group {
                    if let update = app.update {
                        LabeledContent("Installed") { version(update.current_version) }
                        if let latest = update.latest_version, !latest.isEmpty { LabeledContent("Latest Release") { version(latest) } }
                        Text(ownershipDetail).foregroundStyle(NativeSurfaceTokens.secondary)
                        updateStatus(update)
                    } else {
                        Text("Waiting for update information…").foregroundStyle(NativeSurfaceTokens.secondary)
                        if let diagnostic { SettingsDiagnosticBanner(diagnostic: diagnostic) }
                    }
                    if offersManualDownload {
                        HStack(spacing: CitoTokens.Spacing.medium) {
                            releaseNotes
                            Link("Download Manually", destination: Self.releases.appendingPathComponent("latest/download/Cito-macos-arm64.dmg"))
                        }
                    } else { releaseNotes }
                }.padding(.vertical, recovery == nil ? CitoTokens.Spacing.small : 0)
            }
            if let review = majorReview, review == app.candidate {
                Section("Major Update") {
                    Text("\(review.versionLabel) may include breaking changes. Review the release notes before continuing.").monospacedDigit()
                }
            } else if app.candidate?.homebrew == true {
                Section("Upgrade with Homebrew") {
                    CitoCopyableValue(value: "brew upgrade --cask cito", key: .init(endpoint: .url(.init(wrappedValue: Self.releases.absoluteString)), action: .field("upgradeCommand")),
                                      feedback: app.copyFeedback)
                }
            }
        }.formStyle(.grouped)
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
                Button("Continue with Major Update") { install(review, confirmedMajor: true) }
                    .buttonStyle(.borderedProminent).disabled(!canAct)
            } else {
                Button("Done", action: close).keyboardShortcut(.cancelAction)
                    .accessibilityHint("Close the Software Update sheet")
                if let candidate = installCandidate {
                    Button(installTitle(candidate)) {
                        if candidate.major { majorReview = candidate }
                        else { install(candidate, confirmedMajor: false) }
                    }.buttonStyle(.borderedProminent).disabled(!canAct)
                }
            }
        })
    }

    func installTitle(_ candidate: UpdateCandidate) -> String {
        if recovery != nil { return "Retry Install" }
        if candidate.major { return "Review Major Update…" }
        return "Download and Install \(candidate.versionLabel)…"
    }

    private func version(_ number: String) -> some View {
        Text("v\(number)").monospacedDigit().foregroundStyle(NativeSurfaceTokens.secondary)
    }

    private var ownershipDetail: String {
        switch store.updateOwnership {
        case .homebrewManaged: "This installation is managed by Homebrew. Install updates using Homebrew."
        case .standaloneManaged: "Cito can download and install updates for this installation."
        case .unmanaged: "Automatic installation is unavailable for this copy of Cito."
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
            if update.state == .current { Text("Cito is up to date.") }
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
