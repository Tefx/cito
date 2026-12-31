"""purpose: Supply the WindowServer gallery with a synthetic daemon over stdio.
usage: Imported by capture_screenshots.py; validate with its --validate-fixture.
effects: No network, credential, or state-directory access; receipts are in memory.
requires: Python 3.9+ and the companion's IncomingFrame / WireModels contract.
"""

import json
from pathlib import Path

OPS = (
    "state", "directory", "settings", "hub_invite", "pair_code", "channel_test_result",
    "composer_result", "activity_message", "activity_message_body", "reopen_ui", "error", "export_hub_invite",
)
FIXED_TIME_MS = 1_780_000_000_000
URGENT_MS = 55_000
HARNESSES = [dict(id="pi", display_name="Pi", sf_symbol="terminal", tint="blue", tier="stable", order=10),
             dict(id="codex", display_name="Codex", sf_symbol="terminal", tint="purple", tier="stable", order=20)]
AUTHORITY = dict(hub="personal", endpoint="local://", auth_mode="none", epoch=1,
                 instance="gallery-slot", principal_id="alice")
HUBS = [
    dict(name="personal", url="local://", endpoint="local://", auth_mode="none", status="connected",
         enabled=True, is_builtin=True, is_default=True, user="alice", principal_id="alice",
         authority_epoch=1, action_authority=AUTHORITY, can_manage_trust=True, management_policy="ask",
         human_state_status="current", human_ack_on_delivery=False, auto_listen=True,
         human_listener_id="human-alice", available_count=2, needs_reload_count=1,
         fleet_active_count=3, fleet_offline_count=1),
    dict(name="work", url="https://work.example.com", endpoint="https://work.example.com", auth_mode="oidc",
         status="auth_required", enabled=True, is_default=False, can_login=True,
         capabilities={"auth_reason": "oidc_sign_in"}),
]


def session(ident, title, host, hostname, repo, branch, harness="pi", online=True):
    local = host == "this-mac"
    availability = "ACTIVE" if online else "OFFLINE"
    authority = dict(local_binding=dict(listener_id=ident, generation=1, status=availability, revision=f"gallery-{ident}"),
                     attachments=[dict(channel_id=f"{host}:{harness}", location="device", host_id=host,
                                       display_name=hostname, availability=availability, is_local=True,
                                       listen_mode="manual")]) if local else dict(attachments=[])
    return dict(hub="personal", listener_id=ident, session_id=ident,
                scoped_id=f"personal:{ident}", display_address=f"{harness}:alice#{ident}",
                display_title=title, title=title, user="alice", about="Release verification",
                host_id=host, host_name=hostname, repo=repo, branch=branch,
                cwd=f"/Users/alice/{repo}", harness=harness, custom_title=True,
                listen_mode="manual", scope="workspace", availability=availability,
                is_local=local, is_self_principal=True, can_message=online,
                can_pin=online, can_rename=online, can_stop=online, can_set_scope=False, **authority)


FLEET = [
    session("a31f9e", "Release Review", "this-mac", "This Mac", "acme/service", "release"),
    session("b72c6d", "Release Review", "device-west", "Review-Laptop-West-Conference-Room", "acme/client", "review", "codex"),
    session("c84a32", "設計、実装、品質保証、運用監視、障害対応とリリースの検証：長いセッション名でも操作を見失わないことを確認する",
            "device-lab", "Studio", "acme/tools", "main"),
    session("d59e27", "Deployment follow-up", "device-offline", "Work Laptop", "acme/service", "main", online=False),
]
PEERS = [dict(row, copy_address=f'{row["hub"]}/{row["display_address"]}')
         for row in FLEET if row["can_message"]]
CANDIDATES = [
    dict(hub="personal", harness="pi", harness_label="Pi", title="Review deployment notes",
         session_id="ready-1", cwd="/Users/alice/service", repo="acme/service", branch="docs",
         ready_to_listen=True, needs_reload=False, endpoint_pid=12345, hub_ready=True, endpoint_ready=True),
    dict(hub="personal", harness="codex", harness_label="Codex", title="Prepare rollback checklist",
         session_id="reload-2", cwd="/Users/alice/client", repo="acme/client", branch="main",
         ready_to_listen=False, needs_reload=True, reload_command="codex resume reload-2", hub_ready=True),
]
RICH_BODY = """# Release verification

Please review the **v111** candidate before we proceed.

- Confirm the rollback test.
- Review the [release checklist](https://docs.example.com/release).

```sh
printf '%s\\n' 'rollback ready'
```
"""
MESSAGES = [
    dict(hub="personal", signal_id="signal:v111", seq=111, listener_id=FLEET[0]["listener_id"],
         from_user="alice", from_host_name=FLEET[0]["host_name"], from_harness="pi",
         from_scoped_id=FLEET[0]["scoped_id"], from_display_address=FLEET[0]["display_address"],
         display_from_title=FLEET[0]["title"], target_harness="human", target_title="You",
         message=RICH_BODY, held_reason="authority_mismatch", unread=True, can_reply=True,
         row_generation="gallery-row-111", created_at="2026-05-28T12:00:00Z"),
    dict(hub="personal", signal_id="signal:follow-up", seq=110, listener_id=FLEET[1]["listener_id"],
         from_user="alice", from_host_name=FLEET[1]["host_name"], from_harness="codex",
         from_scoped_id=FLEET[1]["scoped_id"], from_display_address=FLEET[1]["display_address"],
         display_from_title=FLEET[1]["title"], target_harness="human", target_title="You",
         message="The review is ready. Which test should we run first?", unread=True, can_reply=True,
         row_generation="gallery-row-110", created_at="2026-05-28T11:55:00Z"),
]
OUTBOUND_VIEWS = {"sent": "sent", "follow-up": "sent", "unavailable": "sent", "details": "sent", "all": "all",
                  "empty-for-me": "me", "empty-unread": "unread", "empty-sent": "sent", "empty-all": "all",
                  "empty-filtered": "sent", "clear-sent": "sent", "clear-for-me": "me", "clear-all": "all",
                  "hub-offline": "sent"}
LONG_ACTIVITY_HUB = "Release Engineering West Conference Room"


def outbound_global_unread(shot):
    return 0 if shot in {"outbound-empty-for-me", "outbound-empty-unread", "outbound-empty-all",
                         "outbound-clear-for-me", "outbound-clear-all"} else len(MESSAGES)


def outbound_activity(shot):
    if shot.startswith("outbound-empty-"):
        return []
    messages = []
    recipients = [("Release Review", "release-engineering", "reviewer", "a31f12345678dcba"),
                  ("Release Review", "release-engineering", "builder", "a31f34567890dcba"),
                  ("Prepare the rollback checklist for the next maintenance window", "alice", "reviewer", "f56d123456789abc"),
                  ("Client compatibility", "bob", "reviewer", "d93a123456789abc"),
                  ("Deployment readiness", "alice", "reviewer", "e82a123456789abc")]
    for index in range(28):
        title, owner, app, node = recipients[index % len(recipients)]
        current = dict(hub="personal", signal_id=f"sent-{index}", seq=270 - index, listener_id=f"c_{node}",
                       for_me=False, outbound=True, sent_by_me=True, unread=False, can_reply=False, can_follow_up=True,
                       from_user="alice", from_harness="human", from_host_name="Studio Desk", from_title="You",
                       target_harness=app, target_title=title, target_display_address=f"{owner}/{app}#{node[:4]}",
                       target_scoped_id=f"personal:{owner}-{node}", created_at="2026-05-28T12:00:00Z",
                       message="Please confirm the rollback test before the release. If it fails, add the result to the checklist.",
                       delivery_hint=("live_stream", "push_queued", "inbox_only")[index % 3])
        messages.append(current)
    if shot == "outbound-unavailable":
        messages[0].update(can_follow_up=False, follow_up_unavailable_reason="recipient_unavailable")
    elif shot == "outbound-clear-for-me":
        return [dict(MESSAGES[1], for_me=True, unread=False)]
    elif shot in {"outbound-all", "outbound-clear-all"}:
        messages.insert(0, dict(messages[0], signal_id="agent-release", seq=290, sent_by_me=False, can_follow_up=False,
                                from_harness="builder", from_title="Build Verification", from_user="bob",
                                message="The compatibility matrix is ready. Review the supported deployment targets before merging."))
        messages.insert(2, dict(messages[1], signal_id="cli-release", seq=289, sent_by_me=False, can_follow_up=False,
                                from_harness=None, from_title="", from_user="", message="Published the release checklist."))
        messages[4:4] = [dict(row, for_me=True, unread=shot == "outbound-all", from_title=row["display_from_title"]) for row in MESSAGES]
    return messages


UPDATE = dict(install_ownership="standalone_managed", current_version="0.37.0", latest_version="0.38.0",
              release_url="https://releases.example.com/cito", state="available", major_jump=False, progress="idle")
INVITE_URL = "https://studio.example.com"
REVIEWED_INVITE = json.dumps({"url": INVITE_URL, "token": "sample-invite", "authMode": "oidc"})
UPDATE_FAILURES = {"d13": "check_for_updates", "d14": "install_update"}
DEVICE_NAMING = {"a13", "a14", "a15", "a16", "a17", "b12", "b13"}
LONG_DEVICE_NAME = "Release Review Laptop — West Conference Room"
RENAMED_DEVICES = {"this-mac": "Studio Desk", "device-west": "Review Laptop", "device-empty": "Spare Laptop"}
OPTION_MENU = {"a09", "a10"}
OPTION_DIRECTORY = {"b08", "b09", "b10", "b11"}
OPTION_INBOX = {"c06", "c07", "c08", "c09", "c10"}
OPTION_HEALTHY = OPTION_MENU | OPTION_DIRECTORY | OPTION_INBOX | {"a11", "a12", "a18", "c11", "d17", "d18", "d19", "d20", "d22", "d23", "d24", "d25", "d26", "d27"}
HEALTHY_SCENARIOS = OPTION_HEALTHY | DEVICE_NAMING
REQUESTER_ID = "0194c1c7-cf28-7e51-9f39-b8acfe407303"
UNRESOLVED_ID = "cf203450-dad1-47b8-8c5a-bc0551801d47"


def gallery_apps():
    plugins = Path(__file__).resolve().parents[1] / "plugins"
    for name in ("antigravity", "claude"):
        manifest = json.loads((plugins / name / "plugin.json").read_text())
        yield dict(id=manifest["id"], display_name=manifest["displayName"], sf_symbol=manifest["sfSymbol"],
                   tint=manifest["tint"], tier=manifest["tier"], order=manifest["order"], surfaces=manifest["surfaces"],
                   icon_path=str(plugins / name / "icon.png") if (plugins / name / "icon.png").is_file() else None)

OPTION_FLEET = [*FLEET, *(session(f"review-{i}", title, host, name, repo, branch, harness)
    for i, (title, (host, name, repo, branch, harness)) in enumerate(zip(
        ("Rollback checklist", "Client compatibility", "Release notes review", "Package validation", "Deployment readiness"),
        [(row["host_id"], row["host_name"], row["repo"], row["branch"], row["harness"])
         for row in (FLEET[1], FLEET[2], FLEET[2], FLEET[2], FLEET[2])]), 1))]

READ_HISTORY = dict(MESSAGES[1], signal_id="signal:previous", seq=109, unread=False,
                    acknowledged_at_ms=FIXED_TIME_MS, message="Previous release review complete.")
del READ_HISTORY["row_generation"]
OPTION_MESSAGES = [*MESSAGES, *(dict(READ_HISTORY, signal_id=f"signal:history-{i}", seq=109 - i,
    message=f"Release review {i + 1}: the verification checklist is complete.") for i in range(95))]


ONBOARDING_MENU = {"menu-oidc-visibility", "menu-empty-auto-expanded"}
ONBOARDING_APPS = "settings-apps-first-run"
ONBOARDING_HUB = "settings-hub-manage-oidc"
ONBOARDING_INBOX = "inbox-auth-and-reply-guard"
ONBOARDING = ONBOARDING_MENU | {ONBOARDING_APPS, ONBOARDING_HUB, ONBOARDING_INBOX}
TEAM_REPLY = dict(MESSAGES[1], hub="work", signal_id="signal:callback-review", seq=112, listener_id="human-alice",
                  from_user="bob", from_harness="human", from_host_name="", from_scoped_id="work:human-bob",
                  from_display_address="@bob", display_from_title="", from_is_self_principal=False,
                  message="## OIDC staging callback\n\nCould you confirm the callback URL for the staging sign-in smoke test?\n\nWe’re reviewing the settings for **acme/service** before inviting the rest of the team.")


def hubs_for(shot):
    if shot in ONBOARDING:
        built_in, team = hubs_for("d18")
        if shot == ONBOARDING_APPS:
            return [built_in]
        team = dict(team, is_default=shot != ONBOARDING_INBOX, auto_listen=False, profile_generation="gallery-work",
                    default_session_scope="self", supports_scoped_reply_grant=True, human_state_status="current",
                    capabilities={"supports_scoped_reply_grant": True})
        if shot == "menu-empty-auto-expanded":
            team["human_scope"] = "workspace"
        hubs = [dict(built_in, is_default=not team["is_default"]), team]
        if shot == ONBOARDING_INBOX:
            hubs.append(dict(HUBS[1], name="review", url="https://review.example.com", endpoint="https://review.example.com"))
        return hubs
    if shot == "outbound-hub-offline":
        return [dict(HUBS[0], status="offline"), *HUBS[1:]]
    if shot == "a07":
        return HUBS[:1]
    if shot == "d10":
        return [dict(HUBS[0], human_paused=True, human_control_revision=3), *hubs_for("d02")[1:]]
    if shot == "d15":
        return [dict(HUBS[0], can_manage_trust=False, active_grant_count=0)]
    if shot in {"d16", "d22", "d23"}:
        return HUBS[:1]
    if shot not in {"d02", "d06", "d07", *HEALTHY_SCENARIOS}:
        return HUBS
    authority = dict(AUTHORITY, hub="work", endpoint="https://work.example.com", auth_mode="oidc")
    personal = HUBS[0]
    work = dict(HUBS[1], status="connected", action_authority=authority, capabilities={},
                user="alice", principal_id="alice", authority_epoch=1, can_login=False)
    if shot in HEALTHY_SCENARIOS:
        personal = dict(personal, human_paused=False, human_scope="self", human_can_set_scope=True,
                        human_control_revision=3, this_mac_human=dict(state="attached", can_attach=False, can_detach=True,
                            binding=dict(listener_id="human-alice", generation=1, status="active", revision="gallery-inbox")))
        work.update(management_policy="ask", can_manage_trust=True, active_grant_count=2,
                    mcp_enabled=True, mcp_url="https://work.example.com/mcp")
        if shot == "d18":
            # Visibility is only editable for the OIDC-scoped Shared Inbox.
            work.update(human_paused=False, human_scope="self", human_can_set_scope=True,
                        human_control_revision=3, human_listener_id="human-alice", human_ack_on_delivery=False,
                        this_mac_human=personal["this_mac_human"])
    return [personal, work]


def settings_update(shot):
    return dict(UPDATE, progress="failed") if shot == "d12" else UPDATE


def host_name(shot):
    if shot == "d15":
        return dict(effective="Managed Studio", os_default="This Mac", environment="Managed Studio")
    if shot == "d27":
        return dict(effective="Studio Desk", os_default="This Mac", configured="Studio Desk")
    return dict(effective="This Mac", os_default="This Mac")


def settings(hub, shot):
    running = shot == "d07"
    host = dict(enabled=running, running=running, port=4291, endpoint_url="", token="", invite_command="", auth_mode="none")
    if running:
        host.update(endpoint_url="http://127.0.0.1:4291", mcp_url="http://127.0.0.1:4291/mcp",
                    lan_url="http://192.0.2.20:4291", lan_mcp_url="http://192.0.2.20:4291/mcp",
                    invite_command="cito join http://127.0.0.1:4291")
    destination = dict(id="telegram", display_name="Telegram", sf_symbol="paperplane", tint="blue", enabled=True,
                       configured=True, status="connected", detail="Connected as @alice", display_label="@alice",
                       hub_provided=True, pairing_supported=True, has_hub_service=True, hub_ready=True,
                       can_edit_personal=True, can_configure_hub=True, can_pair=True, can_test=True, can_unpair=True,
                       service_label="@delivery_bot", supports_outbound_only=True, service_identity="gallery-gateway",
                       setup_guide=["Open the service settings."], setup_guide_url="https://docs.example.com/pairing",
                       pairing_instruction="Enter your code within 10 minutes.",
                       channel_authority=AUTHORITY, channel_binding_revision="gallery-binding",
                       fields=[dict(key="destination", scope="user", type="text", label="Chat ID", placeholder="Chat ID",
                                    value="1234", configured=True, required=True)])
    reusable = dict(destination, id="delivery", display_name="Delivery Relay", configured=False, enabled=False,
                    status="not_configured", hub_provided=False, has_hub_service=False, can_configure_hub=False,
                    display_label=None, service_label=None, reusable_binding=dict(source_hub="work", display_label="@review",
                    values={"destination": "review"}, source_authority=hubs_for("d02")[1]["action_authority"]))
    channels = [destination, reusable]
    if shot == "d10":
        destination.update(service_change_label="Replace Credentials", inbox_paused=True)
        reusable.update(hub_ready=False)
        channels.append(dict(reusable, id="alerts", display_name="Alerts Relay", hub_ready=True,
                             inbound_mode="outbound_only", can_pair=False, can_edit_personal=False,
                             pairing_supported=False, fields=[], reusable_binding=None))
    elif shot == "d18":
        destination.update(can_clear_hub=True, channel_authority=hubs_for(shot)[1]["action_authority"])
        channels = [destination]
    elif shot == "d22":
        destination.update(configured=False, enabled=False, status="not_configured", display_label=None,
                           can_test=False, can_unpair=False, can_configure_hub=False, has_hub_service=False, hub_provided=False,
                           pairing_action_label="Pair Account…")
        channels = [destination]
    elif shot in {"d16", "d23"}:
        reusable.update(hub_ready=False)
        destination.update(can_test=False, service_change_label="Replace Credentials", service_save_label="Save Gateway Token", inbound_mode="primary",
                           inbound_mode_env="outbound_only", fields=[*destination["fields"],
                               dict(key="bot_token", scope="hub", type="secret", label="Bot Token", placeholder="Bot Token",
                                    configured=True, required=True)])
    channel_hub = "work" if shot == "d18" else "personal"
    if shot == ONBOARDING_APPS:
        apps = [dict(app, installed=True, configured=False, status="not_configured", detail="", paths=[])
                for app in sorted([*HARNESSES, *gallery_apps()], key=lambda app: app["order"])]
    else:
        apps = [dict(id="pi", display_name="Pi", tier="stable", configured=True, status="ready", detail="Connected", paths=[]),
              dict(id="codex", display_name="Codex", tier="stable", configured=True,
                   status="repair_needed", detail="Repair the integration to resume listening.", paths=[]),
              *([dict(id="optional", display_name="Optional Agent", tier="experimental", installed=False,
                       configured=False, status="not_configured", detail="Not detected; Set Up to pre-configure",
                       paths=[])] if shot in {"d17", "d24"} else []),
              *([dict(app, installed=True, configured=True, status="ready", detail="Connected", paths=[])
                 for app in gallery_apps()] if shot == "d24" else [])]
    return dict(
        apps=apps, settings_hub=hub, hubs=hubs_for(shot), launch_at_login=False, global_shortcut="default", update=settings_update(shot),
        host_name=host_name(shot), host_hub=host,
        channels=channels if hub == channel_hub else [],
        channel_inventory_status="current" if hub == channel_hub else "unfetched",
    )


def state(now_ms, *, shot=None):
    approval = dict(
        hub="personal", hub_authority=AUTHORITY, requester_title="Release reviewer",
        requester_listener_id=FLEET[1]["listener_id"], requester_host_id=FLEET[1]["host_id"],
        command=dict(kind="node", action="stop", listener_id=FLEET[0]["listener_id"], device="this-mac"),
        target=dict(kind="attachment", listener_id=FLEET[0]["listener_id"], host_id="this-mac", revision=7),
        consequence="Stop the Release Review listener on this Mac.",
        reason="Please stop this session after confirming the rollback checklist.\nThis note was supplied by the requester.",
        settlement=dict(approval_id="approval-v111", decision_status="pending", execution_status="not_executed",
                        grant_status="unchanged", control_revision=7, expires_at_ms=now_ms + URGENT_MS),
    )
    approvals = [approval]
    dense = shot in {"a04", "a06"}
    if dense:
        approvals.append(dict(approval, requester_title="Follow-up reviewer",
                              settlement=dict(approval["settlement"], approval_id="approval-follow-up")))
    fleet = [*FLEET, *(session(f"review-{i}", f"Review session {i}", "device-west", FLEET[1]["host_name"],
                             "acme/client", "review") for i in range(1, 13))] if dense else FLEET
    available = [dict(row, reload_command="/reload") if row["needs_reload"] else row for row in CANDIDATES]
    harnesses = HARNESSES
    if shot == "a18":
        manifest = json.loads((Path(__file__).resolve().parents[1] / "plugins/pi/plugin.json").read_text())
        reload = dict(CANDIDATES[0], session_id="reload-1", title="Review release notes", ready_to_listen=False, needs_reload=True)
        restart = dict(CANDIDATES[1], reload_command=None)
        available = [CANDIDATES[0], reload, restart]
        harnesses = [dict(HARNESSES[0], reload_command=manifest["reloadCommand"]), HARNESSES[1]]
    if dense:
        available.extend(dict(available[0], title=f"Candidate {i:02}", session_id=f"ready-{i}") for i in range(3, 13))
    hubs = hubs_for(shot)
    if shot in ONBOARDING:
        manifest = json.loads((Path(__file__).resolve().parents[1] / "plugins/pi/plugin.json").read_text())
        harnesses = [dict(HARNESSES[0], reload_command=manifest["reloadCommand"], surfaces=manifest["surfaces"]),
                     dict(HARNESSES[1], surfaces="codex CLI · Codex.app"), *gallery_apps()]
        if shot == "menu-oidc-visibility":
            records = [FLEET[0], session("settings-review", "Settings layout review", "this-mac", "This Mac", "acme/client", "main", "claude"),
                       session("docs-review", "Team Hub setup guide", "this-mac", "This Mac", "acme/docs", "main", "codex"),
                       *[row for row in OPTION_FLEET if row["host_id"] == "device-lab"][:2]]
            fleet = [dict(row, hub="work", scoped_id=f'work:{row["listener_id"]}', can_set_scope=True,
                          scope="workspace" if index == 1 else "self") for index, row in enumerate(records)]
            available = [dict(CANDIDATES[0], hub="work")]
        elif shot == "menu-empty-auto-expanded":
            fleet = []
            available = [dict(CANDIDATES[0], hub="work", session_id="waiting-1", title="Review sign-in callbacks",
                              needs_reload=True, ready_to_listen=False, endpoint_pid=None),
                         dict(CANDIDATES[0], hub="work", harness="claude", harness_label="Claude Code", session_id="ready-2"),
                         dict(CANDIDATES[1], hub="work", needs_reload=False, ready_to_listen=True, endpoint_pid=12346)]
        else:
            fleet, available = [], []
        return dict(op="state", status="ready", hubs=hubs, listeners=[], fleet=fleet, available=available, harnesses=harnesses,
                    activity_supports_sent=True, composer_reconcile_only=True, unread_count=2 if shot == ONBOARDING_INBOX else 0,
                    pending_approvals=[], host_name=host_name(shot), global_shortcut="default",
                    update=dict(UPDATE, current_version="0.39.0", state="current", latest_version=None))
    outbound_gallery = bool(shot and shot.startswith("outbound-"))
    if outbound_gallery:
        hubs = [*hubs, dict(HUBS[1], name=LONG_ACTIVITY_HUB, url="https://id.example.com", endpoint="https://id.example.com")]
        return dict(op="state", status="ready", hubs=hubs, listeners=[], activity_supports_sent=True,
                    composer_reconcile_only=True, unread_count=outbound_global_unread(shot), harnesses=[
                        dict(id="builder", display_name="Builder", sf_symbol="hammer.fill", tint="purple", tier="stable",
                             order=10, kind="agent-harness"),
                        dict(id="reviewer", display_name="Reviewer", sf_symbol="checkmark.seal", tint="green", tier="stable",
                             order=20, kind="agent-harness")])
    if dense:
        hubs = [dict(hubs[0], fleet_active_count=len(fleet) - 1), *hubs[1:]]
    if shot == "b11":
        fleet, available = [], []
        hubs = [dict(hub, fleet_active_count=0, fleet_offline_count=0, available_count=0, needs_reload_count=0) for hub in hubs]
    if shot in OPTION_MENU:
        fleet = []
        for row in OPTION_FLEET:
            device = row["host_id"]
            if row["is_local"]:
                fleet.append(row)
                continue
            auto = device == "device-west"
            control = dict(host_id=device, desired_auto_listen=auto, reported_auto_listen=auto,
                           desired_revision=1, stop_all_revision=0, applied_revision=1, attempted_revision=1,
                           supports_remote_management=True, supports_policy_cas=True)
            fleet.append(dict(row, device_control=control, device_can_manage=True))
        hubs = [dict(hubs[0], fleet_active_count=8), *hubs[1:]]
    if shot == "a11":
        fleet = [*fleet, dict(session("inbox", "Inbox", "device-empty", "Spare Laptop", "", "", "human"),
                             device_control=dict(host_id="device-empty", supports_remote_management=True,
                                                 supports_policy_cas=True, desired_revision=0, stop_all_revision=0,
                                                 applied_revision=0, attempted_revision=0, reported_auto_listen=False),
                             device_can_manage=True)]
    devices = []
    if shot in DEVICE_NAMING and shot != "a17":
        names = {**RENAMED_DEVICES, "device-west": LONG_DEVICE_NAME} if shot == "b13" else RENAMED_DEVICES
        fleet = [*fleet, session("inbox", "Inbox", "device-empty", "Spare Laptop", "", "", "human")]
        fleet = [dict(row, host_name=names.get(row["host_id"], row["host_name"])) for row in fleet]
        devices = [dict(hub="personal", host_id=host, host_name=name, is_local=host == "this-mac",
                        availability="ACTIVE", supports_device_rename=True, custom_host_name=name if host != "device-empty" else None,
                        reported_host_name=reported, reported_display_host_name=reported)
                   for (host, name), reported in zip(names.items(), ("This Mac", "West Laptop", "Spare Laptop"))]
    if shot == "a12":
        fleet = [dict(FLEET[0], title="", about="", repo="", cwd="", branch="", custom_title=False,
                      use_app_title=True, display_address="alice/pi#a31f"), *FLEET[1:]]
        del fleet[0]["display_title"]
    if shot in {"a12", "c08"}:
        approval.update(requester_title=REQUESTER_ID, command=dict(approval["command"], listener_id=UNRESOLVED_ID),
                        target=dict(approval["target"], listener_id=UNRESOLVED_ID),
                        consequence=f"Stop {UNRESOLVED_ID} on this-mac until explicitly listened to again.")
    recent = [dict(approval, settlement=dict(approval["settlement"], decision_status="approved",
                                             execution_status="superseded" if shot == "c09" else "committed"))] if shot in {"c09", "c10"} else []
    return dict(op="state", status="ready" if shot in HEALTHY_SCENARIOS else "degraded", hubs=hubs, listeners=[], fleet=fleet,
                devices=devices, available=available, harnesses=[*harnesses, *gallery_apps()] if shot == "d24" else harnesses,
                directory_online_count=0 if shot == "b11" else len(PEERS),
                directory_revision=dict(order=[h["name"] for h in hubs], by_hub={h["name"]: "gallery-1" for h in hubs}),
                composer_reconcile_only=True, approvals_observed_authorities=[AUTHORITY],
                pending_approvals=approvals if shot in {None, "a04", "a06", "a07", "a10", "a12", "c01", "c06", "c08"} else [],
                recent_approvals=recent, unread_count=len(MESSAGES), activity_hub="",
                update=settings_update(shot) if shot in {"d04", "d12", "d21", *UPDATE_FAILURES} else dict(UPDATE, latest_version=None, state="current"),
                host_name=host_name(shot), global_shortcut="disabled" if shot == "a12" else "default")


def directory(request, *, include_history=False, retained_ids=(), shot=None):
    hub = request.get("hub", "")
    query = request.get("query", "")
    harness = request.get("harness", "")
    selector = dict(query=query, scope=request.get("scope", "all"), harness=harness,
                    harness_mode=request.get("harness_mode", ""))
    if request.get("mode") == "activity":
        filter_name = request.get("filter", "me")
        outbound_gallery = bool(shot and shot.startswith("outbound-"))
        if outbound_gallery:
            messages = outbound_activity(shot)
        else:
            messages = OPTION_MESSAGES if shot in OPTION_INBOX else [*MESSAGES, READ_HISTORY] if include_history else MESSAGES
        if shot == "c11":
            messages = [*OPTION_MESSAGES, dict(MESSAGES[0], hub="work", signal_id="signal:work")]
        if shot == ONBOARDING_INBOX:
            messages = [TEAM_REPLY, dict(MESSAGES[1], message="Token refresh tests passed. Confirm which deployment target to use."),
                        dict(READ_HISTORY, message="Finished the Settings layout review in Dark and Light mode."),
                        *OPTION_MESSAGES[3:23]]
        scoped = [row for row in messages if hub in ("", row["hub"])]
        rows = [row for row in scoped if (filter_name != "unread" or row["unread"])
                and (filter_name != "sent" or row.get("sent_by_me"))
                and (filter_name != "me" or row.get("for_me", True))
                and query.strip().casefold() in row["message"].casefold()]
        unread = sum(row["unread"] for row in rows)
        offset = request.get("activity_offset", 0)
        end = offset + 80
        page = dict(activity=rows[offset:end], activity_total=len(rows), activity_has_any=bool(scoped),
                    unread_count=sum(row["unread"] for row in messages),
                    activity_unread_count=unread, activity_hub=hub,
                    activity_filter=filter_name, activity_query=query, activity_snapshot="gallery-page",
                    activity_offset=offset, activity_next_offset=end if end < len(rows) else None)
        # Match Activity projection presence/count semantics. Tokens are opaque
        # fixture stand-ins; the gallery never sends them to a real daemon.
        current = [row for row in rows if row["signal_id"] not in retained_ids]
        eligible = sum(row["unread"] for row in current)
        skipped = unread - eligible
        accounts = [dict(hub="personal", user="alice", principal_id="alice")]
        bulk = dict(version=1, mark_read_snapshot=None, clear_history_snapshot=None)
        if eligible:
            bulk.update(mark_read_accounts=accounts, mark_read_snapshot="gallery-read-cas", mark_read_count=eligible)
        if skipped:
            bulk["skipped_unread_count"] = skipped
        if rows and len(current) == len(rows):
            bulk.update(clear_history_accounts=accounts, clear_history_snapshot="gallery-clear-cas")
        page["activity_bulk"] = bulk
        if outbound_gallery:
            page.update(activity_supports_sent=True, unread_count=outbound_global_unread(shot))
        elif shot == ONBOARDING_INBOX:
            page.update(activity_supports_sent=True)
        return dict(op="directory", **selector, **page)
    inventory = ([dict(row, copy_address=f'{row["hub"]}/{row["display_address"]}') for row in OPTION_FLEET if row["can_message"]]
                 if shot in OPTION_DIRECTORY else PEERS)
    if shot in {"b12", "b13"}:
        names = {**RENAMED_DEVICES, "device-west": LONG_DEVICE_NAME} if shot == "b13" else RENAMED_DEVICES
        inventory = [dict(row, host_name=names.get(row["host_id"], row["host_name"])) for row in inventory]
    peers = [row for row in inventory if hub in ("", row["hub"]) and harness in ("", "all", row["harness"])
             and query.casefold() in " ".join(row[k] for k in ("title", "session_id", "repo", "branch")).casefold()]
    candidates = [row for row in CANDIDATES if hub in ("", row["hub"]) and harness in ("", "all", row["harness"])
                  and query.casefold() in row["title"].casefold()]
    if shot == "b11":
        peers, candidates = [], []
    scoped = [h["name"] for h in HUBS if hub in ("", h["name"])]
    blocked = "work" in scoped and shot not in OPTION_DIRECTORY | DEVICE_NAMING
    return dict(op="directory", **selector, peers=peers, local_candidates=candidates,
                local_candidate_total=len(candidates), matched_count=len(peers), online_count=len(peers), shown_count=len(peers),
                effective_scope=dict(constraint="resolved", all_hubs=not hub, hubs=scoped, searched_hubs=scoped),
                **({"directory_membership": dict(exact=[hub], folded=[])} if hub else {}),
                query_outcome=dict(status=("auth_required" if hub else "partial") if blocked else "ok"),
                hub_outcomes=[dict(hub=name, status="auth_required" if blocked and name == "work" else "ok") for name in scoped],
                warnings=["Work Hub requires sign-in."] if blocked else [],
                warning_kinds={"work": "auth_required"} if blocked else {})


def response(request, now_ms, *, shot=None):
    """Correlate reads; refuse all mutations. Nothing is forwarded outside the fixture."""
    op = request["op"]
    if op in {"open_menu", "refresh_available"}:
        return state(now_ms, shot=shot)
    if op in {"close_menu", "close_directory", "close_settings", "reopen_ack", "quit", "record_directory_reference"}:
        return None
    receipt = {"request_id": request["request_id"], "source_op": op, "ok": True} if "request_id" in request else {}
    if op in {"open_directory", "query_directory"}:
        page = directory(request, include_history=shot == "c04", shot=shot)
        if shot == "b06" and "peers" in page:
            page["peers"] += [dict(PEERS[0], harness="human", scoped_id="personal:human-alice", session_id="human-alice",
                                   display_title="My Human Inbox", title="My Human Inbox", can_message=False,
                                   copy_address="personal/@alice", display_address="@alice")]
            for count in ("matched_count", "shown_count", "online_count"):
                page[count] += 1
        if shot == "c05" and page.get("activity"):
            page["activity"][0] = dict(page["activity"][0], target_display_address="personal:human-alice",
                                       target_scoped_id="personal:human-alice")
        return dict(page, **receipt)
    if op == "open_settings":
        hub = request.get("hub") or "personal"
        return dict(op="settings", hub=hub, settings=dict(settings(hub, shot), launch_at_login=shot in {"d02", "d18", ONBOARDING_APPS}), **receipt)
    if op == "paste_hub_invite" and request.get("parse_only"):
        raw = request.get("invite", "")
        url = json.loads(raw).get("url") if raw.startswith("{") else raw
        if url == INVITE_URL:
            config = dict(url=url, resolved_name="studio")
            if shot in {"d11", "d25", "d26"}:
                config.update(name="studio", endpoint=url, auth_mode="token" if shot == "d11" else "oidc", review=dict(
                    revision="gallery-invite", enabled=True, rejoin=False, has_saved_token=False, has_invite_token=True))
            return dict(op="hub_invite", config=config, **receipt)
    if shot == "a16" and op == "set_device_host_name":
        return dict(receipt, op="error", operation=op, ok=False, committed=False, error_code="UNSUPPORTED",
                    receipt_authority=AUTHORITY, target=dict(hub="personal", host_id="device-west"))
    if op == UPDATE_FAILURES.get(shot):
        error = ("Could not check for updates." if op == "check_for_updates" else "Could not download the update.")
        return dict(receipt, op="error", ok=False, error=error, update=dict(UPDATE, progress="failed"))
    if op in {"read_activity_message", "copy_activity_message"}:
        row = next((row for row in MESSAGES if row["hub"] == request.get("hub")
                    and row["signal_id"] == request.get("signal_id") and row["seq"] == request.get("seq")), None)
        if row:
            return dict(op="activity_message_body" if op == "read_activity_message" else "activity_message",
                        message=row["message"], hub=row["hub"], signal_id=row["signal_id"], seq=row["seq"], **receipt)
    return dict(receipt, op="composer_result" if op == "send_signal" else "error", ok=False,
                error="The gallery fixture does not execute changes.")


def ndjson(frame):
    return json.dumps(frame, ensure_ascii=False, allow_nan=False, separators=(",", ":")) + "\n"


def validation_frames():
    """IncomingFrame samples; unsolicited event samples aren't sent in a gallery run."""
    now = FIXED_TIME_MS
    request = dict(request_id="gallery-validation", hub="personal")
    message = dict(hub="personal", signal_id=MESSAGES[0]["signal_id"], seq=MESSAGES[0]["seq"])
    return [
        state(now),
        response(dict(request, op="open_directory", hub="", query="Release Review"), now),
        response(dict(request, op="open_settings"), now),
        dict(op="hub_invite", config=dict(name="work", url="https://work.example.com", auth_mode="oidc")),
        dict(op="pair_code", code="GALLERY", instruction="Example only", expires_at_ms=now + URGENT_MS),
        dict(op="channel_test_result", detail="Example result"),
        response(dict(request, op="send_signal"), now),
        response(dict(request, **message, op="copy_activity_message"), now),
        response(dict(request, **message, op="read_activity_message"), now),
        dict(op="reopen_ui", reopen_id="gallery-reopen"),
        response(dict(request, op="clear_activity_history_protected"), now),
        dict(op="export_hub_invite", hub="work", auth_mode="oidc", includes_token=False,
             invite="cito setup --hub work --url https://work.example.com --auth oidc", notice="Hub invite copied."),
    ]


def require(condition, message):
    if not condition:
        raise ValueError(message)


def validate():
    menu = state(FIXED_TIME_MS, shot="menu-oidc-visibility")
    empty = state(FIXED_TIME_MS, shot="menu-empty-auto-expanded")
    require({row["scope"] for row in menu["fleet"]} == {"self", "workspace"} and not empty["fleet"] and
            len(empty["available"]) == 3, "Missing mixed visibility or zero-listener discovery")
    first_run = settings("personal", ONBOARDING_APPS)
    require(len(first_run["apps"]) == 4 and not any(app["configured"] for app in first_run["apps"]) and
            first_run["hubs"][0]["auto_listen"], "Missing one-ready-step first-run Settings state")
    hub = next(hub for hub in hubs_for(ONBOARDING_HUB) if hub["name"] == "work")
    require(hub["human_can_set_scope"] and hub["human_scope"] == hub["default_session_scope"] == "self",
            "Missing independent OIDC visibility controls")
    inbox = directory(dict(mode="activity"), shot=ONBOARDING_INBOX)
    require(inbox["activity"][0] == TEAM_REPLY and inbox["activity_unread_count"] == 2 and
            any(hub["status"] == "auth_required" and hub["name"] != TEAM_REPLY["hub"] for hub in hubs_for(ONBOARDING_INBOX)),
            "Auth recovery must not block the reply on the connected Hub")
    for name, view in OUTBOUND_VIEWS.items():
        shot = f"outbound-{name}"
        request = dict(mode="activity", filter=view, query="no match" if name == "empty-filtered" else "")
        page = directory(request, shot=shot)
        require(state(FIXED_TIME_MS, shot=shot)["activity_supports_sent"] and page["activity_supports_sent"],
                "Sent capability must be projected on state and Activity frames")
        require(bool(page["activity"]) != name.startswith("empty-"), "Outbound fixture state mismatch")
        if view == "sent":
            require(page["activity_unread_count"] == 0 and page["activity_bulk"]["mark_read_snapshot"] is None
                    and all(row["sent_by_me"] for row in page["activity"]), "Sent must be authored by the viewer and never ACK")
    now = FIXED_TIME_MS
    frames = validation_frames()
    require(tuple(frame["op"] for frame in frames) == OPS, "Incoming frame operation coverage drift")
    for frame in frames:
        line = ndjson(frame)
        require(line.count("\n") == 1 and json.loads(line) == frame, f'Invalid NDJSON: {frame["op"]}')
    snapshot, search = frames[:2]
    require(len(snapshot["hubs"]) >= 2 and snapshot["hubs"][1]["capabilities"]["auth_reason"] == "oidc_sign_in",
            "Missing signed-out Hub")
    fleet = snapshot["fleet"]
    require(len({row["host_id"] for row in fleet}) == 4 and any(row["host_name"] == "Work Laptop" and
            row["availability"] == "OFFLINE" for row in fleet), "Missing four-device fleet and offline row")
    require(any(row["host_name"] == "Review-Laptop-West-Conference-Room" for row in fleet) and
            any(sum("\u3400" <= c <= "\u9fff" for c in row["title"]) >= 15 for row in fleet), "Missing long labels")
    duplicates = search["peers"]
    require(len(duplicates) == 2 and len({r["session_id"] for r in duplicates}) == 2 and
            len({(r["repo"], r["branch"]) for r in duplicates}) == 2, "Duplicate titles are not distinguishable")
    approval = snapshot["pending_approvals"][0]
    require(0 < approval["settlement"]["expires_at_ms"] - FIXED_TIME_MS < 60_000 and approval["reason"],
            "Missing urgent approval and untrusted note")
    activity = response(dict(op="open_directory", mode="activity", filter="unread", request_id="activity"), FIXED_TIME_MS)
    require(activity["request_id"] == "activity" and activity["activity_bulk"]["clear_history_snapshot"] and
            activity["activity"][0]["held_reason"] and all(piece in frames[8]["message"] for piece in
            ("# Release", "- Confirm", "```sh", "](https://", "v111")), "Missing held Markdown activity and bulk CAS")
    history = response(dict(op="open_directory", mode="activity"), FIXED_TIME_MS, shot="c04")
    require(history["activity_total"] == 3 and history["activity_unread_count"] == 2 and
            history["activity_bulk"]["mark_read_count"] == 2 and "skipped_unread_count" not in history["activity_bulk"] and
            history["activity_bulk"]["clear_history_snapshot"], "Clear must review three records and two acknowledgements")
    for retained in (READ_HISTORY, MESSAGES[1]):
        bulk = directory(dict(mode="activity", filter="all"), include_history=True,
                         retained_ids=(retained["signal_id"],))["activity_bulk"]
        require(bulk["clear_history_snapshot"] is None and "clear_history_accounts" not in bulk and
                bulk.get("skipped_unread_count", 0) == int(retained["unread"]) and
                bulk["mark_read_count"] == 2 - int(retained["unread"]), "Any retained record must prevent protected Clear")
    dense = state(FIXED_TIME_MS, shot="a04")
    require(len(dense["fleet"]) > 12 and len(dense["available"]) == 12 and
            any(row.get("reload_command") == "/reload" for row in dense["available"]), "Missing scroll and reload candidates")
    channels = settings("personal", "d02")["channels"]
    require(channels[0]["configured"] and channels[0]["display_label"] and channels[0]["fields"] and
            channels[1]["reusable_binding"] and not channels[1]["configured"], "Missing paired and reusable destinations")
    require(all(row["status"] == "connected" for row in hubs_for("d06")) and
            not settings("personal", "d06")["host_hub"]["running"] and settings("personal", "d07")["host_hub"]["running"],
            "Missing healthy Hub profiles and both sharing states")
    for shot, raw, mode in (("d11", INVITE_URL, "token"), ("d25", REVIEWED_INVITE, "oidc"), ("d26", REVIEWED_INVITE, "oidc")):
        invite = response(dict(request_id="invite", op="paste_hub_invite", parse_only=True, invite=raw), now, shot=shot)
        config = invite["config"]
        require(invite["request_id"] == "invite" and config["endpoint"] == INVITE_URL and config["auth_mode"] == mode
                and config["review"]["has_invite_token"] and "token" not in config, "Missing matched, masked invite review")
    require(state(now, shot="d12")["update"]["progress"] == "failed", "Missing passive update failure")
    for shot, op in UPDATE_FAILURES.items():
        failure = response(dict(request_id="update", op=op), now, shot=shot)
        require(failure["ok"] is False and failure["source_op"] == op and failure["update"]["progress"] == "failed",
                "Missing correlated update failure")
    read_only = settings("personal", "d15")
    require(read_only["host_name"]["environment"] and not read_only["hubs"][0]["can_manage_trust"], "Missing locked Settings facts")
    service = settings("personal", "d16")["channels"][0]
    require(service["hub_ready"] and service["can_configure_hub"] and service["supports_outbound_only"] and
            service["inbound_mode_env"] == "outbound_only" and service["inbound_mode"] == "primary" and
            any(field["scope"] == "hub" and field["type"] == "secret" and field["configured"] and "value" not in field
                for field in service["fields"]), "Missing ready credentials editor with environment-managed Delivery Mode")
    require(all(frame["ok"] is False for frame in frames if frame["op"] in {"composer_result", "error"}),
            "Gallery must not execute mutations")
    calm, attention = (state(now, shot=key) for key in ("a09", "a10"))
    require(len(calm["fleet"]) == 9 and not calm["pending_approvals"] and len(attention["pending_approvals"]) == 1,
            "Option C must cover the same nine-agent fleet with and without approval attention")
    zero = state(now, shot="a11")["fleet"]
    require([row["harness"] for row in zero if row["host_id"] == "device-empty"] == ["human"],
            "The zero-session device must be visible via its Human attachment only")
    naming = state(now, shot="a15")
    names = {row["host_id"]: row for row in naming["devices"]}
    require(names.keys() == RENAMED_DEVICES.keys() and all(row["supports_device_rename"] for row in names.values()) and
            names["device-west"]["reported_display_host_name"] != names["device-west"]["host_name"] and
            [row["harness"] for row in naming["fleet"] if row["host_id"] == "device-empty"] == ["human"],
            "Missing reported/custom name distinction or zero-session rename target")
    renamed = directory({}, shot="b12")["peers"]
    require({row["host_id"]: row["host_name"] for row in renamed if row["host_id"] in names} ==
            {host: row["host_name"] for host, row in names.items() if host != "device-empty"},
            "Directory must agree with the renamed fleet")
    for key in ("a12", "c08"):
        frame = state(now, shot=key)
        review, = frame["pending_approvals"]
        require(review["requester_title"] == REQUESTER_ID and UNRESOLVED_ID in review["consequence"] and
                review["target"]["listener_id"] == review["command"]["listener_id"] == UNRESOLVED_ID and
                all(row["listener_id"] != UNRESOLVED_ID for row in frame["fleet"]), "Expected an unresolved target and UUID requester")
    fallback = state(now, shot="a12")["fleet"][0]
    require(fallback["use_app_title"] and fallback["display_address"].endswith("#a31f") and
            not any(fallback.get(field) for field in ("title", "display_title", "about", "repo", "cwd")), "Missing app-title fallback")
    require(state(now, shot="c10")["recent_approvals"][0]["settlement"]["execution_status"] == "committed", "Missing Approved readback")
    branded = {app["id"]: app for app in settings("personal", "d24")["apps"]}
    require(Path(branded["antigravity"]["icon_path"]).read_bytes().startswith(b"\x89PNG\r\n\x1a\n") and
            branded["claude"]["display_name"] == "Claude Code" and branded["claude"]["tier"] == "experimental" and
            branded["optional"]["installed"] is False, "Missing branded or neutral app cases")
    recent = state(now, shot="c09")["recent_approvals"]
    require(len(recent) == 1 and recent[0]["settlement"]["execution_status"] == "superseded",
            "Missing Superseded readback")
    apps = settings("personal", "d17")
    require(apps["global_shortcut"] == "default" and any(app.get("installed") is False and not app["configured"]
            for app in apps["apps"]), "Missing shortcut or uninstalled optional Agent App")
    require(hubs_for("d20")[1]["management_policy"] == "ask" and
            settings("personal", "d22")["channels"][0]["pairing_action_label"] == "Pair Account…" and
            settings("personal", "d23")["channels"][0]["service_save_label"] == "Save Gateway Token",
            "Missing the contrast target in its Settings state")
    page = directory(dict(mode="activity"), shot="c06")
    tail = directory(dict(mode="activity", activity_offset=80), shot="c06")
    require(len(page["activity"]) == page["activity_next_offset"] == 80 and
            len(tail["activity"]) + 80 == page["activity_total"] and tail["activity_next_offset"] is None,
            "Option C must include a first page and a distinct final page")
    reload_state = state(now, shot="a18")
    pending = [row for row in reload_state["available"] if row["needs_reload"]]
    commands = {app["id"]: app.get("reload_command") for app in reload_state["harnesses"]}
    require(len(pending) == 2 and sum(bool(row.get("reload_command") or commands[row["harness"]]) for row in pending) == 1,
            "Expected both a manifest-declared reload and restart-only guidance")
    query = dict(mode="activity", query="rollback")
    all_hubs = directory(query, shot="c11")["activity"]
    scoped = directory(dict(query, hub="personal"), shot="c11")["activity"]
    require(any(row["hub"] == "work" for row in all_hubs) and scoped and all(row["hub"] == "personal" for row in scoped),
            "Selecting a Hub must narrow the matching Inbox rows")
    return len(frames)
