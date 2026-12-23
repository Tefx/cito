import AppKit

/// Shared commands; the surface still owns visit, selection and draft lifetime.
enum SessionActionBuilder {
    enum Invocation { case pointer, keyboard }

    struct Target: Equatable {
        struct ID: Hashable {
            let hub: String
            @OpaqueString var listenerID: String
            @OpaqueString var scopedID: String
            let host: OpaqueString?
        }

        let id: ID
        let authority: ChannelAuthority?
        let binding: LocalBinding?
        let copyAddress: OpaqueString
        let visibility: SessionVisibility?
        let scopeGeneration: String?
        let listenMode: String?
        let canMessage: Bool, canRename: Bool, canSetVisibility: Bool, canPin: Bool, canStop: Bool

        init(menu row: FleetEntry, authority: ChannelAuthority?) {
            self.init(hub: row.hub, listenerID: row.listener_id, scopedID: row.scoped_id, hostID: row.host_id,
                      authority: authority, binding: row.local_binding, copyAddress: row.display_address,
                      scope: row.scope, scopeGeneration: row.scope_generation, listenMode: row.listen_mode, canMessage: row.can_message,
                      canRename: row.can_rename, canSetVisibility: row.can_set_scope, canPin: row.can_pin, canStop: row.can_stop)
        }

        init?(directory row: RemotePeer, authority: ChannelAuthority?) {
            guard let hub = row.hub else { return nil }
            self.init(hub: hub, listenerID: row.listener_id, scopedID: row.scoped_id, hostID: row.host_id,
                      authority: authority, binding: row.local_binding, copyAddress: row.directoryCopyAddress,
                      scope: row.scope, scopeGeneration: row.scope_generation, listenMode: row.listen_mode, canMessage: row.can_message == true,
                      canRename: row.can_rename == true, canSetVisibility: row.can_set_scope == true,
                      canPin: row.can_pin == true, canStop: row.can_stop == true)
        }

        private init(hub: String, listenerID: String, scopedID: String, hostID: String?, authority: ChannelAuthority?,
                     binding: LocalBinding?, copyAddress: String, scope: String?, scopeGeneration: String?, listenMode: String?,
                     canMessage: Bool, canRename: Bool, canSetVisibility: Bool, canPin: Bool, canStop: Bool) {
            id = .init(hub: hub, listenerID: listenerID, scopedID: scopedID,
                       host: hostID.flatMap { $0.isEmpty ? nil : .init(wrappedValue: $0) })
            self.authority = authority
            self.binding = binding
            self.copyAddress = .init(wrappedValue: copyAddress)
            visibility = scope.flatMap(SessionVisibility.init(rawValue:))
            self.scopeGeneration = scopeGeneration
            self.listenMode = listenMode
            self.canMessage = canMessage
            self.canRename = canRename
            self.canSetVisibility = canSetVisibility
            self.canPin = canPin
            self.canStop = canStop
        }
    }

    enum Action: Equatable {
        case message, copyAddress(OpaqueString), rename, visibility(SessionVisibility)
        case attachment(ControlCommand.AttachmentAction)

        var id: String {
            switch self {
            case .message: return "message"
            case .copyAddress: return "copy"
            case .rename: return "rename"
            case .visibility(let scope): return scope.rawValue
            case .attachment(.unpin): return "pin"
            case .attachment(let action): return action.rawValue
            }
        }

        var title: String {
            switch self {
            case .message: return "Message"
            case .copyAddress: return "Copy Address"
            case .rename: return "Rename…"
            case .visibility(let scope): return scope.title
            case .attachment(.pin): return "Pin"
            case .attachment(.unpin): return "Unpin"
            case .attachment(.stop): return "Stop"
            }
        }

        func controlCommand(for target: Target) -> ControlCommand? {
            switch self {
            case .visibility(let scope): return .node(listenerID: target.id.listenerID, action: .setVisibility(scope))
            case .attachment(let action):
                guard let host = target.id.host else { return nil }
                return .attachment(listenerID: target.id.listenerID, hostID: host.wrappedValue, action: action)
            case .message, .copyAddress, .rename: return nil
            }
        }
    }

    struct Item: Equatable {
        let action: Action
        var checked = false
    }

    static func target(for invocation: Invocation, clicked: Target?, selected: Target?) -> Target? {
        // A group/empty-space click must never use a previously selected session.
        switch invocation {
        case .pointer: return clicked
        case .keyboard: return selected
        }
    }

    static func items(for target: Target) -> [Item] {
        var result = [Item]()
        if target.canMessage { result.append(.init(action: .message)) }
        if !target.copyAddress.wrappedValue.isEmpty { result.append(.init(action: .copyAddress(target.copyAddress))) }
        if target.canRename { result.append(.init(action: .rename)) }
        if target.canPin, target.id.host != nil, let mode = target.listenMode {
            if mode == "manual" { result.append(.init(action: .attachment(.unpin))) }
            if mode == "auto" { result.append(.init(action: .attachment(.pin))) }
        }
        if target.canSetVisibility, let visibility = target.visibility {
            result += SessionVisibility.allCases.map { .init(action: .visibility($0), checked: $0 == visibility) }
        }
        if target.canStop, target.id.host != nil { result.append(.init(action: .attachment(.stop))) }
        return result
    }

    static func menu(for target: Target, current: @escaping (Target.ID) -> Target?,
                     isEnabled: @escaping (Action) -> Bool = { _ in true },
                     perform: @escaping (Action, Target) -> Void) -> NSMenu? {
        let commands = items(for: target)
        guard !commands.isEmpty else { return nil }
        let menu = NSMenu()
        menu.autoenablesItems = false
        for item in commands where !isVisibility(item.action) {
            add(item, to: menu)
        }
        if commands.contains(where: { isVisibility($0.action) }) {
            let visibility = NSMenuItem(title: SessionVisibility.label, action: nil, keyEquivalent: "")
            let submenu = NSMenu()
            for item in commands where isVisibility(item.action) { add(item, to: submenu) }
            visibility.submenu = submenu
            // Keep the same order as the descriptors, with Stop last.
            let stop = menu.items.firstIndex { $0.identifier?.rawValue == ControlCommand.AttachmentAction.stop.rawValue }
            menu.insertItem(visibility, at: stop ?? menu.items.count)
        }
        return menu

        func add(_ item: Item, to menu: NSMenu) {
            menu.addCommand(item.action.title, id: item.action.id, enabled: isEnabled(item.action),
                            state: item.checked ? .on : .off) {
                guard isEnabled(item.action), let updated = current(target.id), updated.id == target.id,
                      updated.authority == target.authority, updated.binding == target.binding,
                      items(for: updated).contains(item) else { return }
                if case .visibility = item.action {
                    guard updated.visibility == target.visibility, updated.scopeGeneration == target.scopeGeneration,
                          !item.checked else { return }
                }
                perform(item.action, target)
            }
        }
    }

    private static func isVisibility(_ action: Action) -> Bool {
        if case .visibility = action { return true }
        return false
    }
}
