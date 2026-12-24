"""purpose: Supply the WindowServer gallery with a synthetic daemon over stdio.
usage: Imported by capture_screenshots.py; validate with its --validate-fixture.
effects: No network, credential, or state-directory access; receipts are in memory.
requires: Python 3.9+ and the companion's IncomingFrame / WireModels contract.
"""

import json

OPS = (
    "state", "directory", "settings", "hub_invite", "pair_code", "channel_test_result",
    "composer_result", "activity_message", "activity_message_body", "reopen_ui", "error",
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
    return dict(hub="personal", listener_id=ident, session_id=ident,
                scoped_id=f"personal:{ident}", display_address=f"{harness}:alice#{ident}",
                display_title=title, title=title, user="alice", about="Release verification",
                host_id=host, host_name=hostname, repo=repo, branch=branch,
                cwd=f"/Users/alice/{repo}", harness=harness, custom_title=True,
                listen_mode="manual", scope="workspace", availability="ACTIVE" if online else "OFFLINE",
                is_local=host == "this-mac", is_self_principal=True, can_message=online,
                can_pin=online, can_rename=online, can_stop=online, can_set_scope=False, attachments=[])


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
UPDATE = dict(install_ownership="standalone_managed", current_version="0.34.1", latest_version="0.35.0",
              release_url="https://releases.example.com/cito", state="available", major_jump=False, progress="idle")
READ_HISTORY = dict(MESSAGES[1], signal_id="signal:previous", seq=109, unread=False,
                    acknowledged_at_ms=FIXED_TIME_MS, message="Previous release review complete.")
del READ_HISTORY["row_generation"]


def settings(hub):
    return dict(
        apps=[dict(id="pi", display_name="Pi", tier="stable", configured=True, status="ready", detail="", paths=[]),
              dict(id="codex", display_name="Codex", tier="stable", configured=True, needs_reload=True,
                   status="configured", detail="Reload to apply the integration.", paths=[])],
        settings_hub=hub, hubs=HUBS, launch_at_login=False, global_shortcut="default", update=UPDATE,
        host_name=dict(effective="This Mac", os_default="This Mac"),
        host_hub=dict(enabled=False, running=False, port=4291, endpoint_url="", token="", invite_command="", auth_mode="none"),
        channels=[dict(id="telegram", display_name="Telegram", sf_symbol="paperplane", tint="blue", enabled=True,
                       configured=True, status="connected", detail="Replies and alerts", display_label="Personal",
                       hub_provided=True, pairing_supported=True, fields=[], has_hub_service=True, hub_ready=True,
                       channel_authority=AUTHORITY, channel_binding_revision="gallery-binding", can_test=True)]
        if hub == "personal" else [],
        channel_inventory_status="current" if hub == "personal" else "unfetched",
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
    if shot == "a04":
        approvals.append(dict(approval, requester_title="Follow-up reviewer",
                              settlement=dict(approval["settlement"], approval_id="approval-follow-up")))
    return dict(op="state", status="degraded", hubs=HUBS, listeners=[], fleet=FLEET,
                available=CANDIDATES, harnesses=HARNESSES, directory_online_count=len(PEERS),
                directory_revision=dict(order=[h["name"] for h in HUBS], by_hub={h["name"]: "gallery-1" for h in HUBS}),
                composer_reconcile_only=True, approvals_observed_authorities=[AUTHORITY],
                pending_approvals=approvals, recent_approvals=[], unread_count=len(MESSAGES), activity_hub="",
                update=UPDATE, host_name=dict(effective="This Mac", os_default="This Mac"), global_shortcut="default")


def directory(request, *, include_history=False, retained_ids=()):
    hub = request.get("hub", "")
    query = request.get("query", "")
    harness = request.get("harness", "")
    selector = dict(query=query, scope=request.get("scope", "all"), harness=harness,
                    harness_mode=request.get("harness_mode", ""))
    if request.get("mode") == "activity":
        filter_name = request.get("filter", "me")
        messages = [*MESSAGES, READ_HISTORY] if include_history else MESSAGES
        scoped = [row for row in messages if hub in ("", row["hub"])]
        rows = [row for row in scoped if (filter_name != "unread" or row["unread"])
                and query.strip().casefold() in row["message"].casefold()]
        unread = sum(row["unread"] for row in rows)
        page = dict(activity=rows, activity_total=len(rows), activity_has_any=bool(scoped),
                    unread_count=sum(row["unread"] for row in scoped),
                    activity_unread_count=unread, activity_hub=hub,
                    activity_filter=filter_name, activity_query=query, activity_snapshot="gallery-page",
                    activity_offset=request.get("activity_offset", 0), activity_next_offset=None)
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
        return dict(op="directory", **selector, **page)
    peers = [row for row in PEERS if hub in ("", row["hub"]) and harness in ("", "all", row["harness"])
             and query.casefold() in " ".join(row[k] for k in ("title", "session_id", "repo", "branch")).casefold()]
    candidates = [row for row in CANDIDATES if hub in ("", row["hub"]) and harness in ("", "all", row["harness"])
                  and query.casefold() in row["title"].casefold()]
    scoped = [h["name"] for h in HUBS if hub in ("", h["name"])]
    blocked = "work" in scoped
    return dict(op="directory", **selector, peers=peers, local_candidates=candidates,
                local_candidate_total=len(candidates), matched_count=len(peers), online_count=len(peers), shown_count=len(peers),
                effective_scope=dict(constraint="resolved", all_hubs=not hub, hubs=scoped, searched_hubs=scoped),
                directory_membership=dict(exact=[h["name"] for h in HUBS], folded=[h["name"] for h in HUBS]),
                query_outcome=dict(status=("auth_required" if hub else "partial") if blocked else "ok"),
                hub_outcomes=[dict(hub=name, status="auth_required" if name == "work" else "ok") for name in scoped],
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
        return dict(directory(request, include_history=shot == "c04"), **receipt)
    if op == "open_settings":
        hub = request.get("hub") or "personal"
        return dict(op="settings", hub=hub, settings=dict(settings(hub), launch_at_login=shot == "d02"), **receipt)
    if op == "paste_hub_invite" and request.get("parse_only") and request.get("invite") == "https://studio.example.com":
        return dict(op="hub_invite", config=dict(url=request["invite"], resolved_name="studio"), **receipt)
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
    """Samples for all 11 IncomingFrame cases; unsolicited event samples aren't sent in a gallery run."""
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
    ]


def require(condition, message):
    if not condition:
        raise ValueError(message)


def validate():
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
    require(frames[6]["ok"] is False and frames[-1]["ok"] is False, "Gallery must not execute mutations")
    return len(frames)
