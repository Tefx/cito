import AppKit

extension ManagementPolicy {
    var settingsTitle: String {
        switch self {
        case .off: return "Off"
        case .ask: return "Ask"
        case .allow: return "Allow"
        }
    }
}

extension Companion {
    struct HubManagementPresentation: Equatable {
        let authority: ChannelAuthority?
        let policy: ManagementPolicy?
        let grants: [SessionGrant]?
        let unavailable: String?
        let policyPending: Bool
        let grantsPending: Bool
    }

    func hubManagementPresentation(_ hub: Hub) -> HubManagementPresentation {
        let live = managementHub(hub.name)
        let authority = hub.action_authority
        let state = hubManagement[hub.name].flatMap { $0.authority == authority ? $0 : nil }
        let unavailable: String?
        if hubSignInPending(hub.name) || hub.readiness != .connected {
            unavailable = "Connect as a human to manage agents."
        } else if live?.action_authority != authority || authority?.instance == nil {
            unavailable = "Wait for the Hub connection to refresh."
        } else if live?.can_manage_trust == true && hub.can_manage_trust == true {
            // The Hub admission bit is independent of this Mac's device-control capability.
            unavailable = nil
        } else if hub.is_builtin != true && hub.supports_remote_management != true {
            unavailable = "Upgrade Hub to manage agents."
        } else {
            unavailable = "Human authority is required."
        }
        return .init(authority: unavailable == nil ? authority : nil, policy: hub.management_policy ?? state?.policy,
                     grants: state?.grants, unavailable: unavailable,
                     policyPending: authority.map { isManagementPending(.managementPolicy, authority: $0) } == true,
                     grantsPending: authority.map { isManagementPending(.sessionGrants, authority: $0) } == true)
    }

    func currentSettingsManagement(_ authority: ChannelAuthority) -> HubManagementPresentation? {
        guard let hub = resolvedSettingsHubs.first(where: { $0.name == authority.hub }), hub.action_authority == authority else { return nil }
        let management = hubManagementPresentation(hub)
        return management.authority == authority ? management : nil
    }

    func confirmHubGrantRevocation(_ authority: ChannelAuthority, grants: [SessionGrant], from invoker: MenuControl) {
        guard let hub = authority.hub, let window = settingsPanel else { return }
        let snapshot = grants.sorted { $0.grant_id < $1.grant_id }
        guard !snapshot.isEmpty else { return }
        let isCurrent = { [weak self, weak window] in
            guard let self, let window, settingsPanel === window, settingsVisible, activeSettingsTab == .hubs,
                  settingsRoot?.hubMenu == hub, let current = currentSettingsManagement(authority),
                  !current.grantsPending, !current.policyPending else { return false }
            return current.grants?.sorted { $0.grant_id < $1.grant_id } == snapshot
        }
        let stale: () -> Void = { [weak self] in self?.showStaleGrantSnapshot(hub) }
        let alert = makeConfirmationAlert(title: "Revoke Trusted Managers for \(hub)?",
            detail: "Revoke the \(snapshot.count) active trusted manager grants shown for this Hub account. This does not change Agent Management policy.",
            confirm: "Revoke All", destructive: true)
        presentConfirmationSheet(alert, over: window, from: invoker,
            binding: .init(isCurrent: isCurrent, showStaleNotice: stale)) { [weak self] confirmed in
            guard confirmed, let self else { return }
            // Check the Hub's inventory again. Another human can change it
            // without sending a grant receipt to this Settings window.
            continueHubGrantRevocation(authority, remaining: snapshot[...], revoke: nil)
            rebuildSettingsPanel(tabs: [.hubs])
        }
    }

    private func showStaleGrantSnapshot(_ hub: String, revoked: Int = 0, remaining: Int? = nil,
                                        owner: DiagnosticOwner? = nil, error: String? = nil) {
        let reason = error ?? "The Hub connection or Trusted Manager list changed. Review the current grants before revoking."
        let progress = remaining.map { "Revoked \(revoked). \($0) remaining at last confirmation. " } ?? ""
        if let owner {
            // Replace this RPC's diagnostic, which takes precedence over standalone banners.
            updateActionBanner(progress + reason, owner: owner)
        } else {
            guard settingsVisible, activeSettingsTab == .hubs, settingsRoot?.hubMenu == hub else { return }
            showStandaloneBanner(progress + reason, surface: .settings, op: ManagementOperation.sessionGrants.rawValue, hub: hub)
        }
        rebuildSettingsPanel(tabs: [.hubs])
    }

    private func continueHubGrantRevocation(_ authority: ChannelAuthority, remaining: ArraySlice<SessionGrant>,
                                            revoke grantID: String?) {
        guard let hub = authority.hub, currentSettingsManagement(authority) != nil,
              let request = requestSessionGrants(authority: authority, revokeGrantID: grantID) else {
            if let hub = authority.hub { showStaleGrantSnapshot(hub, revoked: remaining.startIndex, remaining: remaining.count) }
            return
        }
        let owner = pendingControls[request]?.bannerOwner
        let center = NotificationCenter.default
        var observer: NSObjectProtocol?
        observer = center.addObserver(forName: Self.managementDidChange, object: self, queue: nil) { [weak self] _ in
            guard let self, !awaitsReceipt(request) else { return }
            if let observer { center.removeObserver(observer) }
            observer = nil
            guard let state = hubManagement[hub], state.authority == authority,
                  let receipt = state.latestReceipt, receipt.requestID == request else {
                showStaleGrantSnapshot(hub, revoked: remaining.startIndex, remaining: remaining.count)
                return
            }
            // The slice starts at the first unconfirmed grant, including the
            // in-flight ID. A lost reply must not advance the confirmed prefix.
            guard receipt.ok, receipt.error == nil, !receipt.outcomeUnknown, let grants = state.grants else {
                showStaleGrantSnapshot(hub, revoked: remaining.startIndex, remaining: remaining.count, owner: owner,
                    error: receipt.error ?? "Revocation could not be confirmed. Refresh before retrying.")
                return
            }
            let actual = grants.sorted { $0.grant_id < $1.grant_id }
            let cleared = grantID != nil && !actual.contains { $0.grant_id == grantID }
            let pending = cleared ? remaining.dropFirst() : remaining
            guard (grantID == nil || cleared), actual.elementsEqual(pending) else {
                showStaleGrantSnapshot(hub, revoked: pending.startIndex, remaining: actual.count, owner: owner)
                return
            }
            if let next = pending.first {
                continueHubGrantRevocation(authority, remaining: pending, revoke: next.grant_id)
            }
        }
    }

    struct HubFormState: Equatable {
        struct ResolvedDraft: Equatable {
            let url: String
            // A rejected preview differs from one that has not arrived yet.
            let endpoint: String?
        }
        struct Join: Equatable {
            let source: String
            var config: HubInviteConfig
            var changes: [String: String] = [:]

            // Keep the submitted selector distinct from the daemon's matched profile.
            // In particular, displaying a saved name must not turn a URL into a named join.
            func edits(in form: HubFormState) -> [String: String] {
                let draft = form.draft
                var edits = changes
                func update(_ key: String, _ value: String, _ shown: String?) {
                    if !value.utf8.elementsEqual((shown ?? "").utf8) { edits[key] = value.trimmedWhitespace }
                }
                update("url", form.effectiveURL, config.url)
                update("name", draft.name, config.name)
                if draft.authMode.rawValue != config.auth_mode {
                    edits["authMode"] = draft.authMode == .auto ? "" : draft.authMode.rawValue
                }
                if draft.authMode == .oidc {
                    update("issuer", draft.issuer, config.issuer)
                    update("clientId", draft.clientId, config.clientId)
                    update("redirectPort", draft.redirectPort, config.redirect_port?.text)
                } else {
                    update("user", draft.user, config.user)
                }
                if draft.authMode == .token && !form.token.trimmedWhitespace.isEmpty {
                    edits["token"] = form.token.trimmedWhitespace
                } else { edits.removeValue(forKey: "token") }
                return edits
            }

            func reviewed(_ edits: [String: String]) -> Bool {
                config.review?.revision.isEmpty == false && edits == changes
            }

            func intent(_ edits: [String: String], tokenURL: String) -> [String: Any] {
                var fields: [String: Any] = [:]
                for (key, value) in edits {
                    if value.isEmpty { fields[key] = NSNull() }
                    else if key == "redirectPort" { fields[key] = Int(value) }
                    else { fields[key] = value }
                }
                var intent: [String: Any] = ["invite": source, "changes": fields]
                if edits["token"] != nil { intent["token_url"] = tokenURL }
                return intent
            }
        }
        struct Draft: Equatable {
            fileprivate enum Context: Equatable {
                case add, join(Join), edit(HubFormProfile, ChannelAuthority?)
            }

            fileprivate var context: Context = .add
            fileprivate var review = Review()
            var proposedName: String?
            var pendingSave: PendingHubSave?
            var generation = 0
            var name = ""
            fileprivate var url = ""
            var urlEdited = false
            var resolvedDraft: ResolvedDraft?
            var authMode: HubFormAuthMode = .auto
            var trustSelection: TrustSelection = .inheritOrDefault
            fileprivate var tokenBinding: TokenBinding = .none
            fileprivate var token = ""
            var user = ""
            var issuer = ""
            var clientId = ""
            var redirectPort = ""
            var oidcManualExpanded = false
        }

        fileprivate struct Review: Equatable {
            var parseRequest = ""
            var error: HubInlineError?
        }

        private enum State: Equatable {
            case closed
            case clipboard(source: String, review: Review)
            case active(Draft)
        }
        private var state: State = .closed
        private static let emptyDraft = Draft()

        // Closed and clipboard review have no editable form fields.
        var draft: Draft {
            get { if case .active(let draft) = state { return draft }; return Self.emptyDraft }
            set { if case .active = state { state = .active(newValue) } }
        }
        private var review: Review {
            get {
                if case .clipboard(_, let review) = state { return review }
                return draft.review
            }
            set {
                if case .clipboard(let source, _) = state { state = .clipboard(source: source, review: newValue) }
                else { draft.review = newValue }
            }
        }
        var join: Join? { if case .join(let join) = draft.context { return join }; return nil }
        var isOpen: Bool { if case .active = state { return true }; return clipboardSource != nil }
        var isEditing: Bool { initialHub != nil }
        var originalName: String { initialHub?.name ?? "" }
        private(set) var overriddenURL: String?
        var initialHub: HubFormProfile? { if case .edit(let hub, _) = draft.context { return hub }; return nil }
        var managementAuthority: ChannelAuthority? {
            if case .edit(_, let authority) = draft.context { return authority }
            return nil
        }
        var hasConnectionEdits: Bool {
            guard let initial = initialHub else { return false }
            return draft.name != initial.name || !url.utf8.elementsEqual(initial.url.utf8) || draft.authMode != initial.auth ||
                !token.isEmpty || draft.user != initial.user || draft.issuer != initial.issuer ||
                draft.clientId != initial.clientId || draft.redirectPort != initial.redirectPort
        }
        var error: HubInlineError? {
            get { review.error }
            set { review.error = newValue }
        }
        var parseRequest: String {
            get { review.parseRequest }
            set { review.parseRequest = newValue }
        }
        var clipboardSource: String? { if case .clipboard(let source, _) = state { return source }; return nil }
        var reviewingInvite: Bool { !parseRequest.isEmpty && (clipboardSource != nil || isInviteDraft || join != nil) }
        var isInviteDraft: Bool {
            let draft = effectiveURL
            return draft.hasPrefix("cito setup ") || draft.hasPrefix("{")
        }
        // Only a shape check for unfinished edits. Rust owns URL admission and identity.
        static func hasRemoteHost(_ text: String) -> Bool {
            guard !text.contains(where: \.isWhitespace), !text.contains("\\"),
                  let url = URL(string: text), let scheme = url.scheme?.lowercased(),
                  ["http", "https"].contains(scheme), url.host?.isEmpty == false,
                  url.user == nil, url.password == nil, url.query == nil, url.fragment == nil else { return false }
            return url.port.map { (1...65535).contains($0) } ?? true
        }
        var url: String {
            get { draft.url }
            set {
                guard case .active(var draft) = state, !draft.url.utf8.elementsEqual(newValue.utf8) else { return }
                draft.url = newValue
                draft.proposedName = nil
                draft.review.parseRequest = ""
                state = .active(draft)
            }
        }
        var urlChanged: Bool { !isEditing || draft.urlEdited }
        // Normalize authored input, not saved bytes that identify a mount.
        var effectiveURL: String { urlChanged ? url.trimmedWhitespace : url }
        enum TrustSelection: Equatable {
            case inheritOrDefault
            case explicit(HubTrust, boundURL: String, boundEndpoint: String?)
        }

        func knownEndpoint(knownHubs: [Hub]) -> String? {
            let url = effectiveURL
            if let initial = initialHub, initial.url.utf8.elementsEqual(url.utf8), let endpoint = initial.endpoint { return endpoint }
            if let resolved = draft.resolvedDraft, resolved.url.utf8.elementsEqual(url.utf8) { return resolved.endpoint }
            if let config = join?.config, config.url?.utf8.elementsEqual(url.utf8) == true { return config.endpoint }
            return knownHubs.lazy.map(\.formProfile).first { $0.url.utf8.elementsEqual(url.utf8) && $0.endpoint != nil }?.endpoint
        }
        enum TokenSource {
            case saved, invite, replacement

            var instructions: String {
                switch self {
                case .saved: return "Leave blank to keep the saved token, or enter a replacement."
                case .invite: return "Leave blank to use the invite token, or enter a replacement."
                case .replacement: return "Enter a token for this Hub. Tokens from other URLs won’t be reused."
                }
            }
        }

        func tokenSource(knownHubs: [Hub]) -> TokenSource {
            let endpoint = knownEndpoint(knownHubs: knownHubs)
            if let join, let review = join.config.review, let endpoint, endpoint == join.config.endpoint {
                if review.has_invite_token && join.changes["token"] == nil && !review.revision.isEmpty { return .invite }
                if review.has_saved_token && join.reviewed(join.edits(in: self)) { return .saved }
            }
            if let initial = initialHub, initial.matches(url: effectiveURL, endpoint: endpoint),
               knownHubs.contains(where: { hub in
                   let saved = hub.formProfile
                   return saved.name == initial.name && hub.has_saved_token == true && initial.matches(url: saved.url, endpoint: saved.endpoint)
               }) {
                return .saved
            }
            return .replacement
        }

        func inheritedTrust(endpoint: String?) -> HubTrust {
            if let join, join.config.review != nil, let endpoint, endpoint == join.config.endpoint {
                return HubTrust(projected: join.config.trust)
            }
            guard let initial = initialHub, initial.matches(url: effectiveURL, endpoint: endpoint) else { return .untrusted }
            return initial.trust
        }
        func displayedTrust(knownHubs: [Hub]) -> HubTrust {
            if case let .explicit(trust, _, _) = draft.trustSelection { return trust }
            return inheritedTrust(endpoint: knownEndpoint(knownHubs: knownHubs))
        }
        // A field/form commit can discard a choice only when both destinations are known.
        // While typing, a preview may bind the choice but must not discard it at an intermediate URL.
        mutating func resolveTrust(endpoint: String?, commit: Bool) {
            guard let endpoint, case let .explicit(trust, boundURL, boundEndpoint) = draft.trustSelection else { return }
            if let boundEndpoint {
                if commit && endpoint != boundEndpoint { draft.trustSelection = .inheritOrDefault }
            } else if boundURL.utf8.elementsEqual(effectiveURL.utf8) {
                draft.trustSelection = .explicit(trust, boundURL: boundURL, boundEndpoint: endpoint)
            }
        }
        enum TokenBinding: Equatable {
            case none
            case unbound
            case bound(url: String, endpoint: String?)
        }
        var tokenBinding: TokenBinding { draft.tokenBinding }

        // Syncing mounted controls must not rebind an unchanged secret to a new URL.
        var token: String {
            get { draft.token }
            set {
                guard case .active(var draft) = state, !draft.token.utf8.elementsEqual(newValue.utf8) else { return }
                draft.token = newValue
                if newValue.isEmpty { draft.tokenBinding = .none }
                else if effectiveURL.isEmpty { draft.tokenBinding = .unbound }
                else { draft.tokenBinding = .bound(url: effectiveURL, endpoint: knownEndpoint(knownHubs: [])) }
                if case .join(var join) = draft.context, join.changes.removeValue(forKey: "token") != nil {
                    join.config.review?.revision = ""
                    draft.context = .join(join)
                }
                state = .active(draft)
            }
        }

        // A hint can resolve only its own spelling. Do not select a destination
        // for a token-first draft on an intermediate keystroke.
        mutating func resolveToken(endpoint: String?, commit: Bool) {
            switch tokenBinding {
            case .unbound where commit && (endpoint != nil || Self.hasRemoteHost(effectiveURL)):
                draft.tokenBinding = .bound(url: effectiveURL, endpoint: endpoint)
            case let .bound(url, nil) where url.utf8.elementsEqual(effectiveURL.utf8):
                draft.tokenBinding = .bound(url: url, endpoint: endpoint)
            default: break
            }
        }
        static let fieldKeys: [String: WritableKeyPath<Self, String>] = [
            "settings_hub_name": \.draft.name, "settings_hub_url": \.url, "settings_hub_token": \.token,
            "settings_hub_user": \.draft.user, "settings_hub_issuer": \.draft.issuer,
            "settings_hub_client_id": \.draft.clientId, "settings_hub_redirect_port": \.draft.redirectPort,
        ]

        var hasUnsavedDraft: Bool {
            guard case .active(let draft) = state else { return false }
            switch draft.context {
            case .join: return true
            case .add:
                return draft.pendingSave != nil || !draft.name.isEmpty || !url.isEmpty || draft.authMode != .auto ||
                    draft.trustSelection != .inheritOrDefault || !token.isEmpty || !draft.user.isEmpty || hasOIDCDraft
            case .edit:
                return draft.pendingSave != nil || hasConnectionEdits || draft.trustSelection != .inheritOrDefault
            }
        }

        var hasOIDCDraft: Bool { !draft.issuer.isEmpty || !draft.clientId.isEmpty || !draft.redirectPort.isEmpty }
        var oidcExpanded: Bool {
            if draft.oidcManualExpanded { return true }
            if let initial = initialHub {
                return draft.issuer != initial.issuer || draft.clientId != initial.clientId || draft.redirectPort != initial.redirectPort
            }
            return hasOIDCDraft
        }

        mutating func invalidateJoinReview() {
            guard var join else { return }
            join.config.review?.revision = ""
            setJoin(join)
        }

        mutating func failSave(_ message: String, owner: DiagnosticOwner? = nil) {
            draft.pendingSave = nil
            invalidateJoinReview()
            error = .init(message, owner: owner)
            if isOpen && draft.authMode == .oidc { draft.oidcManualExpanded = true }
        }

        init() {}
        init(adding: Bool) { if adding { state = .active(Draft()) } }
        init(clipboardSource: String) { state = .clipboard(source: clipboardSource, review: Review()) }
        init(editing hub: Hub) {
            let initial = hub.formProfile
            if !hub.url.utf8.elementsEqual(initial.url.utf8) { overriddenURL = hub.url }
            var draft = Draft(context: .edit(initial, hub.action_authority))
            draft.name = initial.name
            draft.url = initial.url
            draft.authMode = initial.auth
            draft.user = initial.user
            draft.issuer = initial.issuer
            draft.clientId = initial.clientId
            draft.redirectPort = initial.redirectPort
            state = .active(draft)
        }

        mutating func setJoin(_ join: Join) {
            var draft = self.draft
            draft.context = .join(join)
            state = .active(draft)
        }

        mutating func setEditProfile(_ profile: HubFormProfile) {
            draft.context = .edit(profile, managementAuthority)
        }
    }
}
