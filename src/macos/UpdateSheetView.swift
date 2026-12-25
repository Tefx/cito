import SwiftUI

@MainActor
struct UpdateSheetView: View {
    static let contentSize = CGSize(width: 460, height: 370)

    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    let close: () -> Void
    @State private var majorReview: UpdateCandidate?
    private static let releases = URL(string: "https://github.com/Tefx/cito/releases")!

    var body: some View {
        VStack(spacing: 0) {
            Label("Software Update", systemImage: "arrow.down.circle")
                .font(.headline)
                .accessibilityAddTraits(.isHeader)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(14)
            Divider()
            Form {
                Section {
                    if let update = app.update {
                        LabeledContent("Installed", value: "v\(update.current_version)")
                        if let latest = update.latest_version, !latest.isEmpty {
                            LabeledContent("Latest Release", value: "v\(latest)")
                        }
                    }
                    Text(ownershipDetail).foregroundStyle(NativeSurfaceTokens.secondary)
                    if let update = app.update { updateStatus(update) }
                    else { Text("Waiting for update information…").foregroundStyle(NativeSurfaceTokens.secondary) }
                    Link("Release Notes", destination: validatedReleaseURL(app.update?.release_url, releases: Self.releases))
                }
                if let review = majorReview, review == app.candidate {
                    Section("Major Update") {
                        Text("\(review.versionLabel) may include breaking changes. Review the release notes before continuing.")
                        HStack {
                            Button("Cancel") { majorReview = nil }
                            Button("Continue with Major Update") { install(review, confirmedMajor: true) }
                                .disabled(!canAct)
                        }
                    }
                } else {
                    updateActions
                }
            }.formStyle(.grouped)
            Divider()
            HStack {
                Spacer()
                Button("Done", action: close).keyboardShortcut(.cancelAction)
                    .accessibilityHint("Close the Software Update sheet")
            }.padding(12)
        }.frame(width: Self.contentSize.width, height: Self.contentSize.height)
            .background(Color(nsColor: .windowBackgroundColor))
            .onChange(of: app.candidate) { candidate in if candidate != majorReview { majorReview = nil } }
            .onChange(of: app.update?.restart_request) { _ in if app.restartIsOffered { close() } }
            .onChange(of: app.confirmation?.id) { _ in
                // The shell owns restart approval. Release its sheet slot so
                // the reviewed request can reach the user before it expires.
                if app.restartIsOffered { close() }
            }
    }

    private var ownershipDetail: String {
        switch store.updateOwnership {
        case .homebrewManaged: "This installation is managed by Homebrew. Install updates using Homebrew."
        case .standaloneManaged: "Cito can download and install updates for this installation."
        case .unmanaged: "Automatic installation is unavailable for this copy of Cito."
        }
    }

    private var canAct: Bool {
        guard !app.draftEditFenceActive else { return false }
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
        case .failed: Text("Update failed.").fontWeight(.semibold)
        case .idle:
            if update.state == .current { Text("Cito is up to date.") }
        }
        if let error = update.error, !error.isEmpty { Text(error).textSelection(.enabled) }
    }

    @ViewBuilder private var updateActions: some View {
        if store.updateOwnership != .unmanaged || app.update == nil {
            Section {
                Button(app.update?.progress == .failed ? "Check Again" : "Check for Updates", action: store.checkForUpdates)
                    .disabled(!canAct)
                if let candidate = app.candidate {
                    if candidate.homebrew {
                        Text("brew upgrade --cask cito").font(.body.monospaced()).textSelection(.enabled)
                    } else {
                        Button(app.update?.progress == .failed ? "Retry Install" : "Download and Install \(candidate.versionLabel)…") {
                            if candidate.major { majorReview = candidate }
                            else { install(candidate, confirmedMajor: false) }
                        }.disabled(!canAct)
                    }
                }
                if app.update?.progress == .failed, store.updateOwnership == .standaloneManaged {
                    Link("Download Manually", destination: Self.releases.appendingPathComponent("latest/download/Cito-macos-arm64.dmg"))
                }
            }
        }
    }

    private func install(_ candidate: UpdateCandidate, confirmedMajor: Bool) {
        guard canAct, app.candidate == candidate else { return }
        majorReview = nil
        store.install(candidate, confirmedMajor: confirmedMajor)
    }
}
